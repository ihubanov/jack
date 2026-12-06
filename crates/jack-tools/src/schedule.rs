//! The `Schedule` tool (#626) — the model's own durable wakeups.
//!
//! ## The defect this answers
//!
//! A turn that says "I'll check CI again in ten minutes" and then ends has nothing to wake it: the
//! operator must remember, or the lane sits until someone types. `Monitor` covers a *running*
//! process and a background `Bash` covers a *child*, but neither covers "this session should look
//! again later". A schedule is that: a prompt plus a time, stored on disk, fired by the idle tick
//! (`crate::schedule_store` holds the store and the pure due decision; `jack-cli`'s REPL owns the
//! tick).
//!
//! ## Why the model writes a FILE and not an in-memory list
//!
//! A schedule outlives the turn that asked for it by design, so the process that will run it is
//! usually not the one that added it. Only the store survives that.
//!
//! ## Authority
//!
//! A schedule must be removable and inspectable by the model itself, which is why `list` and
//! `remove` are here rather than only in a CLI flag: the model is the thing that decides it no
//! longer needs the wake. Removing an unknown id is an error naming the ids that do exist, so a
//! stale id in a fired prompt cannot silently do nothing.
//!
//! ## Time base
//!
//! Wall clock, in minutes — the granularity an operator thinks in and the one the idle tick
//! (`jack-cli::interactive`, one poll every 500 ms) is coarse against. See the store module for why
//! the base is the wall clock rather than monotonic.

use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

use crate::schedule_store::{self, MAX_MAX_FIRES, MIN_EVERY_MINUTES};
use crate::{Outcome, Tool, ToolContext};

/// The pinned one-line description. Its first line is what the self-map records as the summary.
///
/// It must not contain the standalone words `Read`, `Write` or `Bash` — `--dump-tools` is replayed
/// against fixtures asserting a removed tool's name appears on no line, and the verb here is
/// therefore `Set`, not `Write`.
const DESCRIPTION: &str = "Set a durable wakeup for this session: a prompt fired by the idle tick after N minutes, once or every N minutes. List and remove existing ones by id. The schedule survives the turn and the process, so a turn can end after promising a later look instead of leaving nothing to wake it.";

/// The three actions.
const ACTIONS: [&str; 3] = ["add", "list", "remove"];

/// The `Schedule` tool.
///
/// `config_home` is the test/embed seam, exactly as `ConfigTool::layers` is: `None` resolves the
/// real home from the process environment at call time, `Some` pins one so a test needs no
/// `std::env::set_var` (which races every other test in the same process).
#[derive(Debug, Clone, Default)]
pub struct ScheduleTool {
    config_home: Option<PathBuf>,
    /// #820: who this tool arms rows for. `None` stores an ownerless row (an embedder with no
    /// session); a live lane sets it from its own session id and cwd so its tick can find them.
    owner: Option<schedule_store::Owner>,
}

impl ScheduleTool {
    /// The production form: the config home resolves per call from `JACK_CONFIG_DIR`/`$HOME`, and
    /// rows are armed ownerless unless [`Self::with_owner`] names a session.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A store pinned to `home` — unit tests and an embedder that owns its own home.
    #[must_use]
    pub fn with_config_home(home: impl Into<PathBuf>) -> Self {
        Self {
            config_home: Some(home.into()),
            owner: None,
        }
    }

    /// #820: arm rows for `session` in `cwd`, so only that session's tick fires them.
    #[must_use]
    pub fn with_owner(mut self, session: impl Into<String>, cwd: impl Into<String>) -> Self {
        self.owner = Some(schedule_store::Owner {
            session: session.into(),
            cwd: cwd.into(),
        });
        self
    }

    /// The config home for this call: the pinned one, or the real one resolved now.
    ///
    /// Resolved through `jack_config::resolve_config_home`, never re-implemented — the #504
    /// debug-sink and the #544 spill take the same route, so a schedule lands beside them and a
    /// later session that looks there finds it.
    fn home(&self) -> Result<PathBuf, String> {
        if let Some(home) = &self.config_home {
            return Ok(home.clone());
        }
        let config_dir = jack_config::env_first_set(jack_config::CONFIG_DIR_KEYS)
            .filter(|dir| !dir.trim().is_empty());
        let home =
            match std::env::var_os("HOME").map(PathBuf::from) {
                Some(home) => home,
                // The dir wins and `home` is never read, so an unused empty path is not a lie.
                None if config_dir.is_some() => PathBuf::new(),
                None => return Err(
                    "cannot resolve the config home: neither `JACK_CONFIG_DIR` nor `HOME` is set, \
                     so a schedule has nowhere to live"
                        .to_string(),
                ),
            };
        Ok(jack_config::resolve_config_home(
            config_dir.as_deref(),
            &home,
        ))
    }
}

/// A positive integer field, or a message naming the field.
fn positive(input: &Value, field: &str) -> Result<Option<u64>, String> {
    match input.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => match value.as_u64() {
            Some(0) => Err(format!("`{field}` must be at least 1")),
            Some(number) => Ok(Some(number)),
            None => Err(format!("`{field}` must be a whole number of minutes")),
        },
    }
}
#[async_trait]
impl Tool for ScheduleTool {
    fn name(&self) -> &str {
        "Schedule"
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn schema(&self) -> Value {
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "required": ["action"],
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ACTIONS,
                    "description": "`add` a schedule, `list` the stored ones, or `remove` one by id."
                },
                "prompt": {
                    "type": "string",
                    "description": "For `add`: the text the fired turn is given. Write it so it stands alone — the firing turn sees only this."
                },
                "everyMinutes": {
                    "type": "integer",
                    "description": "For `add`: repeat every this many minutes. Give this or `inMinutes`, not both."
                },
                "inMinutes": {
                    "type": "integer",
                    "description": "For `add`: fire ONCE after this many minutes. Give this or `everyMinutes`, not both."
                },
                "maxFires": {
                    "type": "integer",
                    "description": "For `add` with `everyMinutes`: drop the schedule after this many firings. Defaults to 24, raised from below 2, refused above 96. Ignored for `inMinutes`."
                },
                "expiresInMinutes": {
                    "type": "integer",
                    "description": "For `add`: stop renewing after this many minutes — the row is served once more and then dropped. Stretched past the first fire and never past the cap."
                },
                "id": {
                    "type": "string",
                    "description": "For `remove`: the id to remove, as `list` reported it (e.g. 's1')."
                }
            }
        })
    }

    async fn call(&self, input: Value, _ctx: &ToolContext) -> Outcome {
        // The tool is its own guard: no harness code validates input against `Tool::schema`.
        let Some(action) = input.get("action").and_then(Value::as_str) else {
            return Outcome::error(format!(
                "`action` is required and must be one of {}",
                ACTIONS.join(", ")
            ));
        };
        let home = match self.home() {
            Ok(home) => home,
            Err(reason) => return Outcome::error(reason),
        };
        let now = schedule_store::now_ms();
        match action {
            "list" => match schedule_store::load(&home) {
                Ok(store) => Outcome::ok(schedule_store::render(&store, now)),
                Err(reason) => Outcome::error(reason),
            },
            "add" => add(&home, &input, now, self.owner.as_ref()),
            "remove" => {
                let Some(id) = input.get("id").and_then(Value::as_str) else {
                    return Outcome::error("`id` is required for remove — `list` reports the ids");
                };
                match schedule_store::remove(&home, id.trim()) {
                    // #821: an already-absent id is a SUCCESS, and says so in the same shape a
                    // removal does. The operator's done-check asked for "s1 is removed", the proof
                    // was exactly this message, and returning it as an error made the #600 gate
                    // refuse a finished task.
                    Ok(removed) => match removed.schedule {
                        Some(schedule) => Outcome::ok(format!(
                            "removed {} — was: {}",
                            schedule.id,
                            schedule.prompt.trim()
                        )),
                        None if removed.remaining.is_empty() => Outcome::ok(format!(
                            "{} was already absent — the store is empty, so it stays removed",
                            removed.id
                        )),
                        None => Outcome::ok(format!(
                            "{} was already absent — the store holds {}, so it stays removed",
                            removed.id,
                            removed.remaining.join(", ")
                        )),
                    },
                    Err(reason) => Outcome::error(reason),
                }
            }
            other => Outcome::error(format!(
                "unknown action '{other}' — expected one of {}",
                ACTIONS.join(", ")
            )),
        }
    }
}

/// The `add` half: validate, store, and report the id and the fire time.
fn add(home: &Path, input: &Value, now: u64, owner: Option<&schedule_store::Owner>) -> Outcome {
    let Some(prompt) = input
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|prompt| !prompt.is_empty())
    else {
        return Outcome::error("`prompt` is required for add, and must not be blank");
    };
    let every = match positive(input, "everyMinutes") {
        Ok(every) => every,
        Err(reason) => return Outcome::error(reason),
    };
    let after = match positive(input, "inMinutes") {
        Ok(after) => after,
        Err(reason) => return Outcome::error(reason),
    };
    let (minutes, once) = match (every, after) {
        (Some(_), Some(_)) => {
            return Outcome::error(
                "give either `everyMinutes` (repeat) or `inMinutes` (once), not both",
            )
        }
        (Some(every), None) => {
            if every < MIN_EVERY_MINUTES {
                return Outcome::error(format!(
                    "`everyMinutes` must be at least {MIN_EVERY_MINUTES}"
                ));
            }
            (every, false)
        }
        (None, Some(after)) => (after, true),
        (None, None) => {
            return Outcome::error(
                "one of `everyMinutes` (repeat) or `inMinutes` (once) is required for add",
            )
        }
    };
    // The two bounds. A cap on a one-shot is normalised away by the store, so it is accepted (and
    // reported as ignored) rather than refused — the model may not know which form it just wrote.
    let max_fires = match positive(input, "maxFires") {
        Ok(cap) => cap,
        Err(reason) => return Outcome::error(reason),
    };
    let expires = match positive(input, "expiresInMinutes") {
        Ok(minutes) => minutes,
        Err(reason) => return Outcome::error(reason),
    };
    if let Some(cap) = max_fires {
        if cap > MAX_MAX_FIRES {
            return Outcome::error(format!(
                "`maxFires` is clamped to {MAX_MAX_FIRES} — {cap} was asked"
            ));
        }
    }
    // The expiry is CLAMPED by the store, not here: it is stretched to the first fire and clipped
    // to the cap, and the report below names the instant actually STORED rather than the one asked
    // for, so the two can never disagree.
    match schedule_store::add(
        home,
        prompt.to_string(),
        minutes * 60_000,
        once,
        now,
        max_fires,
        expires,
        owner,
    ) {
        Ok(stored) => {
            let mut said = format!(
                "scheduled {} — fires {} in {minutes}m",
                stored.id,
                if once { "once" } else { "every" }
            );
            // A one-shot never recurs, so the store normalises any cap on it away — the report must
            // describe the row actually stored, not the cap that was asked for.
            if let Some(cap) = stored.max_fires {
                said.push_str(&format!(", up to {cap} times"));
            }
            // From the STORED instant, not the minutes asked: the store stretches an expiry to the
            // first fire and clips it to the cap, so the two can differ and the report must not.
            if let Some(at) = stored.expires_at_ms {
                said.push_str(&format!(
                    ", expiring {}m after the first fire",
                    (at.saturating_sub(now)) / 60_000
                ));
            }
            let owner_label = owner.map(schedule_store::Owner::label);
            if let Some(label) = &owner_label {
                said.push_str(&format!(", owned by {label}"));
            }
            Outcome::ok_with_data(
                said,
                json!({
                    "id": stored.id,
                    "prompt": stored.prompt,
                    "next_fire_ms": stored.next_fire_ms,
                    "once": stored.once,
                    "max_fires": stored.max_fires,
                    "expires_at_ms": stored.expires_at_ms,
                    // #820: the arming session, or null for an ownerless row — the field the
                    // cross-session gate reads back.
                    "owner": stored.owner_session,
                }),
            )
        }
        Err(reason) => Outcome::error(reason),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    fn scratch(tag: &str) -> PathBuf {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "jack-schedule-tool-626-{}-{tag}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    fn ctx() -> ToolContext {
        ToolContext {
            workspace_root: PathBuf::from("/tmp"),
            cwd: PathBuf::from("/tmp"),
            call_id: "schedule-test".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
        }
    }

    fn ok_text(out: &Outcome) -> &str {
        match out {
            Outcome::Ok { content, .. } => content,
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    fn err_text(out: &Outcome) -> &str {
        match out {
            Outcome::Error { message } => message,
            other => panic!("expected an error, got {other:?}"),
        }
    }

    fn data_of(out: &Outcome) -> &Value {
        match out {
            Outcome::Ok {
                data: Some(data), ..
            } => data,
            other => panic!("expected Ok with data, got {other:?}"),
        }
    }

    /// The round trip: add, see it in the list, remove it, and prove it is gone — all through the
    /// model-facing call, so the shape a model actually uses is what the test drives.
    #[tokio::test]
    async fn schedule_adds_lists_and_removes() {
        let home = scratch("roundtrip");
        let tool = ScheduleTool::with_config_home(&home);

        let added = tool
            .call(
                json!({"action": "add", "prompt": "look at the pipeline", "everyMinutes": 10}),
                &ctx(),
            )
            .await;
        let text = ok_text(&added);
        assert!(text.contains("s1") && text.contains("every"), "{text}");

        let listed = tool.call(json!({"action": "list"}), &ctx()).await;
        let listing = ok_text(&listed);
        assert!(
            listing.contains("s1") && listing.contains("look at the pipeline"),
            "the list must carry the id and the prompt: {listing}"
        );

        let removed = tool
            .call(json!({"action": "remove", "id": "s1"}), &ctx())
            .await;
        assert!(ok_text(&removed).contains("s1"));
        assert_eq!(
            ok_text(&tool.call(json!({"action": "list"}), &ctx()).await),
            "no schedules"
        );
    }

    /// **#821, the operator's exact sequence**: a removal goal is checked by re-running the removal,
    /// and once the schedule is gone the answer must be a SUCCESS — that answer *is* the proof. It
    /// also covers the empty store, which is the shape the transcript showed ("no schedule 's1' —
    /// the store is empty" arriving as an error and being read as the task failing).
    #[tokio::test]
    async fn removing_an_already_absent_schedule_is_a_success() {
        let home = scratch("absent");
        let tool = ScheduleTool::with_config_home(&home);
        tool.call(
            json!({"action": "add", "prompt": "look at the pipeline", "everyMinutes": 10}),
            &ctx(),
        )
        .await;
        // First removal: the real thing.
        assert!(ok_text(
            &tool
                .call(json!({"action": "remove", "id": "s1"}), &ctx())
                .await
        )
        .contains("s1"));

        // The done-check's re-proof: same call again, now absent, with the store empty.
        let again = tool
            .call(json!({"action": "remove", "id": "s1"}), &ctx())
            .await;
        assert!(
            matches!(again, Outcome::Ok { .. }),
            "an absent id must not be an error: {again:?}"
        );
        let text = ok_text(&again);
        assert!(
            text.contains("s1") && text.contains("already absent"),
            "the message must name the id and that it was already gone: {text}"
        );
        assert!(
            text.contains("empty"),
            "and it must say the store is empty, which is the proof the goal holds: {text}"
        );
    }

    /// The same rule where the store still holds OTHER schedules: the answer names them, so the
    /// model is not told "the store is empty" when it is not.
    #[tokio::test]
    async fn removing_an_absent_schedule_names_what_still_exists() {
        let home = scratch("absent-others");
        let tool = ScheduleTool::with_config_home(&home);
        tool.call(
            json!({"action": "add", "prompt": "keep me", "everyMinutes": 10}),
            &ctx(),
        )
        .await;
        let out = tool
            .call(json!({"action": "remove", "id": "s9"}), &ctx())
            .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
        let text = ok_text(&out);
        assert!(text.contains("s9") && text.contains("s1"), "{text}");
        assert!(!text.contains("empty"), "the store holds s1: {text}");
    }

    /// An empty store lists as words, not a bare `[]` — the model must be able to tell "nothing
    /// scheduled" from "the call failed".
    #[tokio::test]
    async fn schedule_lists_an_empty_store_in_words() {
        let tool = ScheduleTool::with_config_home(scratch("empty"));
        let out = tool.call(json!({"action": "list"}), &ctx()).await;
        assert_eq!(ok_text(&out), "no schedules");
    }

    /// The interval fields are exclusive and each is validated: both, neither, and zero are all
    /// named refusals rather than a silently picked default.
    #[tokio::test]
    async fn schedule_requires_exactly_one_interval() {
        let tool = ScheduleTool::with_config_home(scratch("interval"));
        let both = tool
            .call(
                json!({"action":"add","prompt":"p","everyMinutes":5,"inMinutes":5}),
                &ctx(),
            )
            .await;
        assert!(err_text(&both).contains("not both"), "{}", err_text(&both));

        let neither = tool
            .call(json!({"action":"add","prompt":"p"}), &ctx())
            .await;
        assert!(err_text(&neither).contains("required for add"));

        let zero = tool
            .call(
                json!({"action":"add","prompt":"p","everyMinutes":0}),
                &ctx(),
            )
            .await;
        assert!(
            err_text(&zero).contains("at least 1"),
            "{}",
            err_text(&zero)
        );
    }

    /// A blank prompt would fire an empty turn, so it is refused here rather than at fire time.
    #[tokio::test]
    async fn schedule_refuses_a_blank_prompt() {
        let tool = ScheduleTool::with_config_home(scratch("blank"));
        let out = tool
            .call(json!({"action":"add","prompt":"  ","inMinutes":5}), &ctx())
            .await;
        assert!(err_text(&out).contains("must not be blank"));
    }

    /// An unknown removal NAMES the ids that exist, so a stale id is still an answer rather than a
    /// silent no-op — #821 made it a success, but the naming is what makes it useful.
    #[tokio::test]
    async fn schedule_names_the_unknown_id_and_the_known_ones() {
        let home = scratch("unknown");
        let tool = ScheduleTool::with_config_home(&home);
        tool.call(json!({"action":"add","prompt":"p","inMinutes":5}), &ctx())
            .await;
        let out = tool
            .call(json!({"action":"remove","id":"s7"}), &ctx())
            .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
        let text = ok_text(&out);
        assert!(text.contains("s7") && text.contains("s1"), "{text}");
    }

    /// A cap is reported back and shows in the list against its count — the model can see how much
    /// of the bound a wake has left, so "up to 24 times" is not a promise it has to remember.
    #[tokio::test]
    async fn schedule_reports_the_cap_and_the_list_counts_against_it() {
        let home = scratch("cap");
        let tool = ScheduleTool::with_config_home(&home);
        let added = tool
            .call(
                json!({"action":"add","prompt":"p","everyMinutes":5,"maxFires":4}),
                &ctx(),
            )
            .await;
        assert!(
            ok_text(&added).contains("up to 4 times"),
            "{}",
            ok_text(&added)
        );
        let listed = tool.call(json!({"action":"list"}), &ctx()).await;
        assert!(
            ok_text(&listed).contains("0/4 fired"),
            "{}",
            ok_text(&listed)
        );
    }

    /// A repeat with no cap still gets the default one, and a cap on a one-shot is normalised away
    /// rather than refused — the model may not know which form it just wrote.
    #[tokio::test]
    async fn schedule_defaults_the_cap_and_ignores_it_on_a_one_shot() {
        let home = scratch("capdefault");
        let tool = ScheduleTool::with_config_home(&home);
        let repeat = tool
            .call(
                json!({"action":"add","prompt":"p","everyMinutes":5}),
                &ctx(),
            )
            .await;
        assert!(
            ok_text(&repeat).contains("up to 24 times"),
            "{}",
            ok_text(&repeat)
        );
        let once = tool
            .call(
                json!({"action":"add","prompt":"p","inMinutes":5,"maxFires":3}),
                &ctx(),
            )
            .await;
        assert!(
            !ok_text(&once).contains("times"),
            "a one-shot has no cap to name: {}",
            ok_text(&once)
        );
    }

    /// A cap above the ceiling is a named refusal; a cap below the floor is raised, not refused.
    #[tokio::test]
    async fn schedule_refuses_a_cap_above_the_ceiling_and_raises_one_below_the_floor() {
        let home = scratch("capbounds");
        let tool = ScheduleTool::with_config_home(&home);
        let high = tool
            .call(
                json!({"action":"add","prompt":"p","everyMinutes":5,"maxFires":500}),
                &ctx(),
            )
            .await;
        assert!(err_text(&high).contains("96"), "{}", err_text(&high));
        let low = tool
            .call(
                json!({"action":"add","prompt":"p","everyMinutes":5,"maxFires":1}),
                &ctx(),
            )
            .await;
        assert!(ok_text(&low).contains("up to 2 times"), "{}", ok_text(&low));
    }

    /// The reported expiry is the STORED one, not the one asked for. A window shorter than the
    /// period is stretched by the store to just past the first fire, so echoing the asked minutes
    /// would name a bound the row does not have — the report and the store must agree.
    #[tokio::test]
    async fn schedule_reports_the_stored_expiry_not_the_short_one_asked_for() {
        let home = scratch("expiry-short");
        let tool = ScheduleTool::with_config_home(&home);
        // One minute's expiry on a five-minute period: the first fire is at 5, so the stored bound
        // is stretched past it and the report must say so rather than "1m".
        let now = schedule_store::now_ms();
        let added = tool
            .call(
                json!({"action":"add","prompt":"p","everyMinutes":5,"expiresInMinutes":1}),
                &ctx(),
            )
            .await;
        let said = ok_text(&added);
        let stored = data_of(&added)["expires_at_ms"]
            .as_u64()
            .expect("stored expiry");
        let next = data_of(&added)["next_fire_ms"].as_u64().expect("next fire");
        assert!(
            stored > next,
            "the expiry must clear the first fire: {said}"
        );
        assert!(
            said.contains(&format!("expiring {}m", (stored - now) / 60_000)),
            "the report must name the stored window, not the asked one: {said}"
        );
        assert!(!said.contains("expiring 1m"), "asked value leaked: {said}");
    }

    /// An expiry is reported and shown in the list, so a bounded wake is inspectable rather than
    /// merely armed. (The store's sub-minute floor is graded in `schedule_store`, where a direct
    /// caller can reach it; through the tool, `positive` already refuses a zero.)
    #[tokio::test]
    async fn schedule_reports_the_expiry_and_lists_it() {
        let home = scratch("expiry");
        let tool = ScheduleTool::with_config_home(&home);
        let added = tool
            .call(
                json!({"action":"add","prompt":"p","everyMinutes":5,"expiresInMinutes":30}),
                &ctx(),
            )
            .await;
        assert!(
            ok_text(&added).contains("expiring 30m"),
            "{}",
            ok_text(&added)
        );
        let listed = tool.call(json!({"action":"list"}), &ctx()).await;
        assert!(
            ok_text(&listed).contains("expires in"),
            "{}",
            ok_text(&listed)
        );
    }

    /// #820: a tool armed with an owner stamps it on the row, so the session that added it is the
    /// only one that can fire it, and the listing says which project it belongs to.
    #[tokio::test]
    async fn schedule_arms_the_row_for_the_owning_session() {
        let home = scratch("owner");
        let tool = ScheduleTool::with_config_home(&home).with_owner("3T-download", "/work/fdef");
        let added = tool
            .call(
                json!({"action":"add","prompt":"p","everyMinutes":5}),
                &ctx(),
            )
            .await;
        assert_eq!(data_of(&added)["owner"], "3T-download");
        let listed = tool.call(json!({"action":"list"}), &ctx()).await;
        assert!(
            ok_text(&listed).contains(", owner fdef"),
            "{}",
            ok_text(&listed)
        );
    }

    /// A tool with no owner is the embedder/test case: the row stays ownerless and says so.
    #[tokio::test]
    async fn schedule_without_an_owner_stores_an_ownerless_row() {
        let home = scratch("noowner");
        let tool = ScheduleTool::with_config_home(&home);
        let added = tool
            .call(
                json!({"action":"add","prompt":"p","everyMinutes":5}),
                &ctx(),
            )
            .await;
        assert!(data_of(&added)["owner"].is_null(), "{added:?}");
        let listed = tool.call(json!({"action":"list"}), &ctx()).await;
        assert!(
            ok_text(&listed).contains("ownerless"),
            "{}",
            ok_text(&listed)
        );
    }
}
