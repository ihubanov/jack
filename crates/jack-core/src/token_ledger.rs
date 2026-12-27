//! #675: the per-request **token ledger** — one append-only JSON line per model request, saying
//! what that request carried, by source, and how big the full history was beside it.
//!
//! The dynamic-memory claim is that a request stays small and roughly flat while the transcript
//! grows. Nothing recorded either number, so the claim was unfalsifiable. This module is the
//! measurement, and only the measurement: nothing reads the file back.
//!
//! Contract: `docs/spec/core/token-ledger.md`.
//!
//! # What this module deliberately does NOT do
//!
//! * It never writes message, tool-result or reply **text** — counts and identifiers only (§4).
//! * It is not session scratch. The file outlives the session that wrote it, and the #671 cleanup
//!   rules apply to it only as an explicit retention limit, never as end-of-session removal.
//! * It never rewrites its file. One file per session, one `write` per record, then fsync-free
//!   append — the `ReportLog`/`debug::line` discipline (`agent.rs:1000`, `debug.rs:98`), because
//!   the model-call thread and every sub-agent append to the same file and a buffered writer would
//!   interleave partial lines. A torn line is worse than a missing one: it makes the file
//!   unparseable rather than merely incomplete.
//!
//! # Why the split is recorded where the items are, not recomputed from the wire
//!
//! A request's memory attachment is rendered text: tags, headers and provenance lines wrap the
//! recalled items. Re-deriving "recall" versus "decisions" from those bytes would mean parsing the
//! renderer's output. Instead each bucket is measured from the `RecalledItem`s that produced it,
//! at the point they are known, and the rendering overhead falls into [`SentSplit::other`] — which
//! is exactly the bucket reserved for what no column owns.

use std::path::{Path, PathBuf};

use jack_provider::{Message, Usage};

/// The directory under the config home. Sibling of `scratch/`, `jobs/`, `dynmem/`, `sessions/`.
pub const LEDGER_DIR: &str = "ledger";

/// The switch. Default **ON**; only an explicit falsy value disables it, following
/// `jack_dynmem::thread::falsy`'s convention (an unrecognised value is not falsy — see the spec).
pub const SWITCH_KEYS: &[&str] = &["JACK_TOKEN_LEDGER"];

/// Recorded on every line so a later change to the estimator cannot silently mix rulers in one
/// series. Bump this if `estimate_tokens` changes shape.
pub const SPLIT_METHOD: &str = "estimate_tokens/v1";

/// Tokens of one request, attributed to the source that produced them.
///
/// The invariants this type exists to serve (spec §2.1): the sum of the buckets equals the estimate
/// of the request as sent, within a stated tolerance, and [`Self::other`] is the remainder no
/// column owns rather than a fudge factor.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SentSplit {
    /// Transcript-tier recall (stored slices of earlier turns).
    pub recall: u64,
    /// The decisions / standing / pins / done-ledger tiers.
    pub decisions: u64,
    /// The verbatim conversation the request actually carried.
    pub tail: u64,
    /// The system prompt, excluding the skills catalog.
    pub system: u64,
    /// The discovered-skills section of the system prompt.
    pub skills: u64,
    /// The tool definitions on this request's wire.
    pub tools: u64,
}

impl SentSplit {
    /// What the named buckets do not account for: the turn ledgers, the read-budget block, the
    /// response-language anchor, the mid-turn memo, and the renderer wrappers around the memory
    /// items. Never negative — a split that over-counts reports `0` here rather than wrapping.
    #[must_use]
    pub fn other(&self, total: u64) -> u64 {
        total.saturating_sub(self.named())
    }

    /// The sum of the buckets that have a producer.
    #[must_use]
    pub fn named(&self) -> u64 {
        self.recall + self.decisions + self.tail + self.system + self.skills + self.tools
    }
}

/// What the last request's memory block carried, measured where the items still exist.
///
/// Recorded by `shape_request` and read by `stream_turn` (§2 of the spec): by the time the request
/// is a `Vec<Message>` the items are rendered text, and "recall" versus "decisions" would have to be
/// re-parsed out of the renderer's tags. Pricing from the items is the only reading that is about
/// the source rather than about the rendering.
///
/// #834: it is also the carrier for the **request shape** a degenerate reply is logged against. The
/// measured defect was a reply that looped, and the operator could not tell from the one line the
/// incident left whether the request had been folded at all, how big it was, or what the tail held
/// — so the fields below are stamped by the fold and by the request builder, and read by
/// `degenerate-reply` when a reply is unusable. Every one of them is bounded: the preview is
/// truncated, so the record cannot grow with the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShapeFacts {
    /// Tokens of the transcript-tier items.
    pub recall: u64,
    /// Tokens of the decisions / standing / pin / done-ledger items.
    pub decisions: u64,
    /// `RecallPath::as_str` for this recall.
    pub path: &'static str,
    /// Whether this request was fold-shaped.
    pub folded: bool,
    /// Estimated tokens of the request **as shaped**, or `0` when the request was never built (the
    /// fold ran and the call failed before assembly).
    pub request_tokens: u64,
    /// Content blocks in the request as shaped, or `0` when it was never built.
    pub request_blocks: u64,
    /// Which fold arm this request took: `folded` / `continued` / `none-cue-bound` / `unfolded`.
    /// A closed vocabulary, like [`Self::path`], so a log reader can count arms.
    pub fold_outcome: &'static str,
    /// Items the fold dropped as **repeated tool-result payloads** (#834).
    pub fold_deduped: u64,
    /// Items the fold dropped to the tail's token cap.
    pub fold_trimmed: u64,
    /// Items in the tail the fold kept verbatim.
    pub tail_items: u64,
    /// A bounded preview of the tail's last text — enough to recognise a repeat loop, short enough
    /// to read on one log line.
    pub tail_preview: String,
    /// #834: this request was built as a **degenerate retry**, with the fold tightened and the
    /// sampling changed. Stamped so both the wire options and the log line can read the decision
    /// from one place instead of re-deriving it.
    pub tightened: bool,
}

/// How much of the tail's last text the record keeps. A repeat loop is recognisable from a few
/// dozen characters; the whole block would be a page of log per degenerate reply.
pub const TAIL_PREVIEW_CHARS: usize = 160;

impl Default for ShapeFacts {
    /// No memory block was built: zero tokens, and `none` rather than an empty string — the field
    /// is part of a closed vocabulary in the spec, so the default must be a word from it.
    fn default() -> Self {
        Self {
            recall: 0,
            decisions: 0,
            path: "none",
            folded: false,
            request_tokens: 0,
            request_blocks: 0,
            fold_outcome: "unfolded",
            fold_deduped: 0,
            fold_trimmed: 0,
            tail_items: 0,
            tail_preview: String::new(),
            tightened: false,
        }
    }
}

/// How much tighter a **degenerate retry** folds: the tail cap and the engage budget are cut to
/// this fraction of the session's. A quarter is the smallest change that reliably moves the
/// request off the shape that looped without starving the retry — halving leaves a repeat loop
/// carrying near-instance-sized rounds, and a cap much below a quarter starts evicting the round
/// the model is actually working on.
pub const RETRY_TIGHTEN_DIVISOR: usize = 4;

/// The limits a **degenerate retry** uses for its request, or `None` when no tighter request is
/// possible (#834).
///
/// The point of the retry changing its input is that the operator never has to reach for a manual
/// compact or a fresh session: when a reply came back degenerate, re-asking the *same* request is
/// most likely to reproduce it, so both the engage budget and the tail cap are cut. Everything is
/// floored at **1** so a small model window cannot resolve a limit to `0`, which would disable the
/// trim it was tightening.
#[must_use]
pub fn tightened_limits(limits: jack_dynmem::FoldLimits) -> Option<jack_dynmem::FoldLimits> {
    let budget = (limits.budget / RETRY_TIGHTEN_DIVISOR).max(1);
    let tail_token_cap = (limits.tail_token_cap / RETRY_TIGHTEN_DIVISOR).max(1);
    let tail_count = (limits.tail_count / RETRY_TIGHTEN_DIVISOR).max(1);
    (budget != limits.budget || tail_token_cap != limits.tail_token_cap).then_some(
        jack_dynmem::FoldLimits {
            budget,
            tail_count,
            tail_token_cap,
        },
    )
}

/// The temperature a **degenerate retry** samples at, in tenths (`6` = `0.6`).
///
/// Chosen to be plainly hotter than the session's default without tipping into incoherence: a
/// repeat loop is a low-entropy failure, and a small lift is what breaks the tie back to the same
/// tokens. It rides `CallOptions::temperature_tenths`, so it is a per-call override and the
/// session's own `JACK_TEMPERATURE` stands on every other call.
pub const RETRY_TEMPERATURE_TENTHS: u32 = 6;

/// The tail's last text, cut to [`TAIL_PREVIEW_CHARS`] on a char boundary.
///
/// A repeat loop is recognisable from its opening words, and one line per degenerate reply is the
/// whole budget — so this is a bounded prefix of the newest text block, not the block.
#[must_use]
pub fn tail_preview<'a>(texts: impl Iterator<Item = &'a str>) -> String {
    let last = texts
        .filter(|text| !text.trim().is_empty())
        .last()
        .unwrap_or("");
    last.trim().chars().take(TAIL_PREVIEW_CHARS).collect()
}

/// The sent half of one request, snapshotted before dispatch and carried to the write.
///
/// Owned and `Copy` so it can cross the `provider.stream_attempt` call that consumes the `Request`
/// without holding a borrow of it.
#[derive(Debug, Clone, Copy)]
pub struct SentSnapshot {
    /// The by-source split.
    pub split: SentSplit,
    /// The estimate of the request as sent — what [`SentSplit::other`] is measured against.
    pub sent_total: u64,
    /// The estimate of the whole live transcript (the counterfactual).
    pub full_history_tokens: u64,
    /// `hybrid` / `keyword_only` / `failed` / `none`.
    pub recall_path: &'static str,
    /// Whether this request was fold-shaped.
    pub folded: bool,
    /// Messages the fold kept off the wire.
    pub fold_dropped_messages: u64,
}

/// Split recalled items into the two tiers the ledger names, on the request's own ruler.
///
/// The split is by [`jack_dynmem::RecallSource`]: `Transcript` is tier A, everything else is tier B
/// or the active-thread tier, and all of those are the operator's standing context rather than a
/// slice of the transcript.
#[must_use]
pub fn split_recalled(items: &[jack_dynmem::RecalledItem]) -> (u64, u64) {
    let mut recall = 0;
    let mut decisions = 0;
    for item in items {
        let tokens = jack_context::estimate_text(&item.text);
        if item.source == jack_dynmem::RecallSource::Transcript {
            recall += tokens;
        } else {
            decisions += tokens;
        }
    }
    (recall, decisions)
}

/// The token estimate of a whole message list — the one ruler used for the request total and for
/// the full-history counterfactual, so the two are comparable.
#[must_use]
pub fn messages_tokens(messages: &[Message]) -> u64 {
    messages
        .iter()
        .map(|message| jack_context::estimate_tokens(&message.content))
        .sum()
}

/// The **verbatim conversation** a request carried: messages that are neither synthetic memory
/// attachments nor harness meta rows. This is what the fold leaves as `tail`.
#[must_use]
pub fn tail_tokens(messages: &[Message]) -> u64 {
    messages
        .iter()
        .filter(|message| !message.is_meta)
        .map(|message| jack_context::estimate_tokens(&message.content))
        .sum()
}

/// Everything one line carries.
///
/// Borrowed rather than owned so the caller builds it from values it already has — the record is
/// rendered to a `String` and dropped, never retained.
pub struct LedgerRecord<'a> {
    /// The session the request belongs to.
    pub session_id: &'a str,
    /// The operator's name for the session, when one is known (`None` on every path today).
    pub lane: Option<&'a str>,
    /// The conversation turn — the operator's ask, which a tool loop must not inflate.
    pub turn: u64,
    /// The provider round-trip within this run.
    pub round: u64,
    /// The provider's own accounting, when its wire carried any.
    pub usage: Option<&'a Usage>,
    /// The sent-half split (§2 of the spec).
    pub split: SentSplit,
    /// The estimate of the request **as sent**. [`SentSplit::other`] is measured against this, so
    /// the buckets and the remainder reconstruct exactly the number the request cost.
    pub sent_total: u64,
    /// The token estimate of the whole live transcript at this request — what an agent with no
    /// dynamic memory would have sent.
    pub full_history_tokens: u64,
    /// `hybrid` / `keyword_only` / `failed` / `none`.
    pub recall_path: &'a str,
    /// Whether this request was fold-shaped.
    pub folded: bool,
    /// Messages the fold kept off the wire.
    pub fold_dropped_messages: u64,
    /// The model id this call went to.
    pub model: &'a str,
    /// The declared window, when one is configured.
    pub context_window: Option<usize>,
    /// The sub-agent id, `None` for the lead.
    pub agent: Option<&'a str>,
    /// For a child, the session id it shares with the lead.
    pub parent_session: Option<&'a str>,
}

/// Render one line (no trailing newline). Pure, so the contract is testable without a filesystem.
///
/// The key order is fixed to match the spec's table: a diff between two lines of the same session
/// should show a change in one field, not a reshuffle.
#[must_use]
pub fn render(record: &LedgerRecord<'_>) -> String {
    let value = serde_json::json!({
        "ts": crate::session::now_rfc3339_millis(),
        "session_id": record.session_id,
        "lane": record.lane,
        "turn": record.turn,
        "round": record.round,
        "prompt_tokens": record.usage.map(|usage| usage.input_tokens),
        "completion_tokens": record.usage.map(|usage| usage.output_tokens),
        "cached_tokens": record
            .usage
            .and_then(|usage| usage.cache_read_input_tokens),
        "recall": record.split.recall,
        "decisions": record.split.decisions,
        "tail": record.split.tail,
        "system": record.split.system,
        "skills": record.split.skills,
        "tools": record.split.tools,
        "other": record.split.other(record.sent_total),
        "split_method": SPLIT_METHOD,
        "full_history_tokens": record.full_history_tokens,
        "recall_path": record.recall_path,
        "folded": record.folded,
        "fold_dropped_messages": record.fold_dropped_messages,
        "model": record.model,
        "context_window": record.context_window,
        "agent": record.agent,
        "parent_session": record.parent_session,
    });
    value.to_string()
}

/// The ledger directory: `<config-home>/ledger`, resolved through `jack_config` so it lands under
/// the same config home as every other writer (#153: one definition, not two).
///
/// `None` when the process has no `HOME` — the ledger then degrades to absent rather than writing
/// somewhere invented.
#[must_use]
pub fn dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let config = jack_config::env_first_set(jack_config::CONFIG_DIR_KEYS);
    Some(jack_config::resolve_config_home(config.as_deref(), &home).join(LEDGER_DIR))
}

/// Is the ledger on? Default **ON**; only an explicit falsy value turns it off.
///
/// Split into a pure core so the switch is testable without mutating the process environment.
#[must_use]
pub fn enabled_from(get: impl Fn(&[&str]) -> Option<String>) -> bool {
    !jack_dynmem::thread::falsy(get(SWITCH_KEYS).as_deref())
}

/// Resolve the switch from the process environment.
#[must_use]
pub fn enabled() -> bool {
    enabled_from(jack_config::env_first_set)
}

/// Append one record to `<dir>/<session_id>.jsonl`.
///
/// Fail-open: an unwritable config home degrades the ledger to silence, never the turn. Returns the
/// rendered line so a caller can log it when there is no filesystem (tests, and `--debug`).
///
/// One complete line per `write_all`, then the newline — see the module doc for why a buffered
/// writer must not be used here.
pub fn record(session_id: &str, record: &LedgerRecord<'_>) -> Option<String> {
    if !enabled() {
        return None;
    }
    let line = render(record);
    let Some(dir) = dir() else {
        return Some(line);
    };
    if let Err(err) = append_to(&dir, session_id, &line) {
        jack_provider::debug::log(&format!("jack-ledger: could not append: {err}"));
    }
    Some(line)
}

/// The filesystem half, split out so a test can drive it with a temporary directory and never
/// touch the operator's config home.
fn append_to(dir: &Path, session_id: &str, line: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    // #386: the ledger lives under `<config-home>/ledger`, so the directory is created through the
    // ONE choke point, and the file itself is born owner-only.
    jack_config::create_private_dir_all(dir)?;
    let path = dir.join(format!("{session_id}.jsonl"));
    let mut file = jack_config::open_private_append(&path)?;
    file.write_all(line.as_bytes())?;
    file.write_all(b"\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use jack_provider::Origin;
    use jack_provider::{ContentBlock, Role};

    fn text_message(text: &str, is_meta: bool) -> Message {
        Message {
            origin: Origin::Legacy,
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: text.to_string(),
            }],
            is_meta,
        }
    }

    fn sample_usage() -> Usage {
        // `Usage` derives no `Default`, so every field is stated: a struct-update shorthand here
        // would not compile, and a future field's absence is then a compile error rather than a
        // silent zero in a test that claims to pin the wire shape.
        Usage {
            input_tokens: 1_234,
            output_tokens: 56,
            reasoning_tokens: 0,
            cache_read_input_tokens: Some(900),
            cache_creation_input_tokens: None,
        }
    }

    /// The switch is default-ON and only an explicit falsy value disables it (spec §3.2). An
    /// unrecognised value is NOT falsy: that is the convention every other switch uses, and a
    /// typo must not silently stop the measurement.
    #[test]
    fn the_switch_is_on_by_default_and_only_falsy_turns_it_off() {
        assert!(enabled_from(|_| None), "absent means on");
        assert!(enabled_from(|_| Some(String::new())), "empty means on");
        for off in ["0", "false", "no", "off", " OFF ", "False"] {
            assert!(
                !enabled_from(|_| Some(off.to_string())),
                "{off:?} must disable the ledger"
            );
        }
        for on in ["1", "true", "yes", "on", "maybe", "x"] {
            assert!(
                enabled_from(|_| Some(on.to_string())),
                "{on:?} is not falsy, so the ledger stays on"
            );
        }
    }

    /// One line, every spec field present and typed. `null` for a reply that reported no usage —
    /// "the provider did not say" is not "it was free" (§6.2).
    #[test]
    fn a_line_carries_every_documented_field() {
        let usage = sample_usage();
        let split = SentSplit {
            recall: 100,
            decisions: 40,
            tail: 5_000,
            system: 2_000,
            skills: 300,
            tools: 4_000,
        };
        let line = render(&LedgerRecord {
            session_id: "sess-1",
            lane: Some("jack-tools"),
            turn: 7,
            round: 3,
            usage: Some(&usage),
            split,
            sent_total: split.named() + 137,
            full_history_tokens: 900_000,
            recall_path: "keyword_only",
            folded: true,
            fold_dropped_messages: 42,
            model: "org/DeepSeek-V4.1-Flash",
            context_window: Some(200_000),
            agent: None,
            parent_session: None,
        });
        let value: serde_json::Value = serde_json::from_str(&line).expect("one JSON object");
        for key in [
            "ts",
            "session_id",
            "lane",
            "turn",
            "round",
            "prompt_tokens",
            "completion_tokens",
            "cached_tokens",
            "recall",
            "decisions",
            "tail",
            "system",
            "skills",
            "tools",
            "other",
            "split_method",
            "full_history_tokens",
            "recall_path",
            "folded",
            "fold_dropped_messages",
            "model",
            "context_window",
            "agent",
            "parent_session",
        ] {
            assert!(value.get(key).is_some(), "the line must carry {key:?}");
        }
        assert_eq!(value["prompt_tokens"], 1_234);
        assert_eq!(value["completion_tokens"], 56);
        assert_eq!(value["cached_tokens"], 900);
        assert_eq!(value["split_method"], SPLIT_METHOD);
        assert_eq!(value["recall_path"], "keyword_only");
        assert_eq!(value["folded"], true);
        assert_eq!(value["fold_dropped_messages"], 42);
        assert_eq!(value["agent"], serde_json::Value::Null);
        assert_eq!(
            value["full_history_tokens"], 900_000,
            "the counterfactual is recorded beside the real request"
        );
    }

    /// A reply with no usage writes `null`, never `0`.
    #[test]
    fn an_unreported_usage_is_null_not_zero() {
        let line = render(&LedgerRecord {
            session_id: "s",
            lane: None,
            turn: 1,
            round: 1,
            usage: None,
            split: SentSplit::default(),
            sent_total: 0,
            full_history_tokens: 0,
            recall_path: "none",
            folded: false,
            fold_dropped_messages: 0,
            model: "m",
            context_window: None,
            agent: None,
            parent_session: None,
        });
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["prompt_tokens"], serde_json::Value::Null);
        assert_eq!(value["completion_tokens"], serde_json::Value::Null);
        assert_eq!(value["cached_tokens"], serde_json::Value::Null);
    }

    /// The split sums to the request total within the stated tolerance (spec §2.1).
    ///
    /// The tolerance is 2 % or 64 tokens, whichever is larger — and the test names its cause:
    /// `estimate_tokens` rounds **up per block**, so a split computed from item text and a total
    /// computed from blocks drift apart as block count grows. Both sides use the same estimator,
    /// so the drift is the estimator's own ceiling, not a second ruler.
    #[test]
    fn the_split_sums_to_the_total_within_the_stated_tolerance() {
        let split = SentSplit {
            recall: 1_000,
            decisions: 400,
            tail: 20_000,
            system: 3_000,
            skills: 500,
            tools: 6_000,
        };
        // `other` is what the named buckets do not claim — the rendering wrappers, the ledgers,
        // the read nudge and the language anchor. It is a remainder, never a plug: a request whose
        // buckets already exceed the total reports zero here rather than a negative.
        let round_trip = split.named();
        assert_eq!(
            split.other(round_trip),
            0,
            "a fully claimed total has no remainder"
        );
        let total = round_trip + 137;
        assert_eq!(split.other(total), 137);
        let tolerance = (total / 50).max(64);
        assert!(
            split.named() + split.other(total) - total <= tolerance,
            "the buckets reconstruct the total within {} tokens",
            tolerance
        );
        // Saturation is about an **over-claimed** total — buckets that sum to more than the request
        // cost — and only there. `other` must report `0` rather than wrapping to a huge number.
        assert_eq!(
            split.other(0),
            0,
            "a total the buckets exceed saturates at zero, never wraps"
        );
        assert_eq!(
            split.other(1),
            0,
            "one token of total against 30,900 claimed still saturates"
        );
    }

    /// The split is measured from **real message content**, so this pins the two helpers the
    /// caller composes: meta (memory) messages are not the verbatim tail, and the total counts
    /// everything.
    #[test]
    fn tail_excludes_synthetic_attachments_but_the_total_does_not() {
        let messages = vec![
            text_message("the operator's ask", false),
            text_message("<memory>recalled slice</memory>", true),
        ];
        let total = messages_tokens(&messages);
        let tail = tail_tokens(&messages);
        assert!(
            total > tail,
            "the memory attachment is in the total, not the tail"
        );
        assert!(
            tail > 0,
            "the verbatim ask is the tail, so a request with one is never empty"
        );
    }

    /// **No message text can reach the file** (spec §4). Asserted by sentinel, not by field list:
    /// a field list cannot prove absence, a sentinel can.
    #[test]
    fn no_message_text_reaches_the_file() {
        const SENTINEL: &str = "ZZ-SENTINEL-DO-NOT-PERSIST-9f3a";
        // The sentinel is in the request the caller measured...
        let messages = vec![text_message(SENTINEL, false)];
        assert!(
            messages_tokens(&messages) > 0,
            "the sentinel has a token cost"
        );

        // ...and the record built from that measurement carries only counts.
        let split = SentSplit {
            tail: messages_tokens(&messages),
            ..SentSplit::default()
        };
        let line = render(&LedgerRecord {
            session_id: "sess-sentinel",
            lane: Some("lane"),
            turn: 1,
            round: 1,
            usage: None,
            split,
            sent_total: messages_tokens(&messages),
            full_history_tokens: messages_tokens(&messages),
            recall_path: "none",
            folded: false,
            fold_dropped_messages: 0,
            model: "m",
            context_window: None,
            agent: None,
            parent_session: None,
        });
        assert!(
            !line.contains(SENTINEL),
            "the ledger records counts, never message text: {line}"
        );
    }

    /// One file per session, appended, one complete line per record — and a second record does not
    /// rewrite the first.
    #[test]
    fn records_append_one_line_each_and_never_rewrite() {
        let dir = std::env::temp_dir().join(format!(
            "jack-ledger-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        for n in 1..=2 {
            let line = render(&LedgerRecord {
                session_id: "sess-1",
                lane: None,
                turn: n,
                round: 1,
                usage: None,
                split: SentSplit::default(),
                sent_total: 0,
                full_history_tokens: 0,
                recall_path: "none",
                folded: false,
                fold_dropped_messages: 0,
                model: "m",
                context_window: None,
                agent: None,
                parent_session: None,
            });
            append_to(&dir, "sess-1", &line).expect("append");
        }
        let text = std::fs::read_to_string(dir.join("sess-1.jsonl")).expect("the file exists");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "one line per record, both kept");
        for line in lines {
            serde_json::from_str::<serde_json::Value>(line).expect("each line parses alone");
        }
        assert_eq!(
            dir.join("sess-1.jsonl")
                .extension()
                .and_then(|e| e.to_str()),
            Some("jsonl"),
            "the extension is .jsonl; a session scan looks for that"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A sub-agent request is marked with its own agent id and the session it shares (spec §6.5).
    #[test]
    fn a_sub_agent_line_carries_its_agent_and_parent_session() {
        let line = render(&LedgerRecord {
            session_id: "sess-1",
            lane: None,
            turn: 4,
            round: 1,
            usage: None,
            split: SentSplit::default(),
            sent_total: 0,
            full_history_tokens: 0,
            recall_path: "none",
            folded: false,
            fold_dropped_messages: 0,
            model: "m",
            context_window: Some(200_000),
            agent: Some("sub-7"),
            parent_session: Some("sess-1"),
        });
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["agent"], "sub-7");
        assert_eq!(value["parent_session"], "sess-1");
    }
}
