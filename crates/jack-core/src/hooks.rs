//! The lifecycle-hook firing seam (#174, umbrella #256).
//!
//! `jack-hooks` owns the config schema, the event names, the payload shapes and the fail-open
//! command runner. Before this module existed, **nothing outside that crate reached them**: the
//! config was parsed and dumped, and no event ever fired from a running binary. A constant with no
//! caller is not a hook.
//!
//! This module is the call seam. One [`SubagentHookSeam`] fixes the session facts once and builds
//! every payload fired over it — the subagent pair (slice 1), the turn-loop quartet
//! `SessionStart` / `UserPromptSubmit` / `Stop` / `SessionEnd` (slice 2), and the tool pair
//! `PreToolUse` / `PostToolUse` (slice 3, via [`HookTurnObserver`] at the dispatch seam). The type
//! keeps slice 1's name so slice 2's diff leaves slice 1's call sites untouched; the seam is shared
//! either way:
//!
//! - [`HookEmitter`] is where a fired event goes. It is a trait so the acceptance assertion can run
//!   against a recording sink **at the seam** instead of scraping the lead's stream.
//! - [`CommandHookEmitter`] is the real one: it hands the run to a detached thread and returns.
//! - [`SubagentHookSeam`] fixes the session facts once and builds the payloads.
//! - [`HookTurnObserver`] adapts the agent loop's [`TurnObserver`] callbacks onto that seam, so
//!   `PreToolUse` fires before a tool runs and `PostToolUse` after its result comes back.
//!
//! ## Non-blocking, fail-open
//!
//! Emission never gates a turn. The real emitter returns as soon as the thread is spawned, so a
//! slow or hung hook cannot delay the caller; `jack-hooks` already treats a non-zero exit, a skip
//! and a timeout as reported outcomes rather than errors. Slice 1 deliberately does **not** assert
//! timeout behaviour — that semantic is unobserved (umbrella #256, acceptance constraints).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use jack_hooks::{
    HooksConfig, POST_TOOL_USE, PRE_TOOL_USE, SESSION_END, SESSION_START, STOP, SUBAGENT_START,
    SUBAGENT_STOP, USER_PROMPT_SUBMIT,
};
use serde_json::Value;

use crate::agent::TurnObserver;

/// Where a fired lifecycle event goes.
///
/// Implementations must not block the caller: emission happens on the turn's path, and a hook that
/// hangs must never stall a session.
pub trait HookEmitter: Send + Sync {
    /// Fire `event` with `payload`. Fail-open by contract — this returns nothing to handle.
    fn emit(&self, event: &str, payload: &Value);
}

/// The real emitter: run the configured **command** hooks for `event`, off the calling thread.
///
/// `jack-hooks`' [`HooksConfig::emit`] is synchronous (it polls child hooks up to their timeout),
/// so it runs on a detached thread here. The thread owns everything it needs; the caller keeps no
/// handle and never joins it.
#[derive(Clone)]
pub struct CommandHookEmitter {
    config: Arc<HooksConfig>,
    cwd: PathBuf,
}

impl CommandHookEmitter {
    /// Build an emitter over the resolved hooks config, running commands in `cwd`.
    #[must_use]
    pub fn new(config: Arc<HooksConfig>, cwd: PathBuf) -> Self {
        Self { config, cwd }
    }
}

impl HookEmitter for CommandHookEmitter {
    fn emit(&self, event: &str, payload: &Value) {
        // Nothing configured for this event, nothing to spawn.
        if self
            .config
            .0
            .get(event)
            .is_none_or(|matchers| matchers.is_empty())
        {
            return;
        }
        let config = Arc::clone(&self.config);
        let cwd = self.cwd.clone();
        let event = event.to_owned();
        let payload = payload.clone();
        std::thread::spawn(move || {
            // Fail-open: the outcomes are the crate's report, not this seam's error.
            let _ = config.emit(&event, &payload, &cwd);
        });
    }
}

/// Resolve the session's hooks config and arm the subagent seam for `session_id` in `cwd`.
///
/// Hook arrays **combine** across the user → project → local layers (the observed aggregation;
/// the exact merge semantics beyond combination are not established, `hooks/hook-events.md` §2.1).
/// A layer that will not parse contributes nothing rather than aborting the session — the same
/// fail-open posture the bus itself takes.
///
/// Each `--plugin-dir` root's `hooks/hooks.json` (the plugin's standard hook location) is merged
/// after the layers, in argument order (#282, spec §2.8: session plugin hooks REGISTER AND FIRE).
/// Their config is parsed by the same struct, so a plugin hook is an ordinary command hook on the
/// bus; how the observed CLI merges a plugin's hooks against a layer's is not established (§4), so
/// Jack's existing cross-layer rule — is used and declared.
///
/// `transcript_path` is the **parent** session's transcript (`<config-home>/projects/<slug>/
/// <session-id>.jsonl`), as observed in both subagent payload fixtures.
#[must_use]
pub fn open_session_seam(
    config_home: &Path,
    cwd: &Path,
    plugin_dirs: &[std::path::PathBuf],
    session_id: &str,
) -> SubagentHookSeam {
    let config = session_hooks(config_home, cwd, plugin_dirs);
    let store = crate::session::SessionStore::new(config_home.to_path_buf(), cwd.to_path_buf());
    let transcript = store.transcript_path(session_id);
    let emitter = CommandHookEmitter::new(Arc::new(config), cwd.to_path_buf());
    SubagentHookSeam::new(
        Arc::new(emitter),
        session_id,
        transcript.to_string_lossy(),
        cwd.to_string_lossy(),
    )
}

/// The session's hooks config: the user → project → local layers, then each plugin root's
/// `hooks/hooks.json`, in argument order (#282). A layer or plugin file that will not parse
/// contributes nothing — fail-open, as the bus itself is.
fn session_hooks(
    config_home: &Path,
    cwd: &Path,
    plugin_dirs: &[std::path::PathBuf],
) -> HooksConfig {
    let layers = jack_config::SettingsLayers::resolve(cwd, config_home);
    let mut config = HooksConfig::default();
    for path in [&layers.user, &layers.project, &layers.local] {
        if let Ok(Some(root)) = jack_config::read_layer(path) {
            if let Some(hooks) = root.get("hooks") {
                merge_hooks(&mut config, hooks);
            }
        }
    }
    for root in plugin_dirs {
        let parsed = std::fs::read_to_string(root.join("hooks").join("hooks.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok());
        if let Some(hooks) = parsed.as_ref().and_then(|value| value.get("hooks")) {
            merge_hooks(&mut config, hooks);
        }
    }
    config
}

/// Combine one hooks block into the session's config: same-event matcher containers extend, in
/// source order (the observed cross-layer aggregation).
fn merge_hooks(config: &mut HooksConfig, hooks: &Value) {
    if let Ok(layer) = serde_json::from_value::<HooksConfig>(hooks.clone()) {
        for (event, matchers) in layer.0 {
            config.0.entry(event).or_default().extend(matchers);
        }
    }
}

/// The fixed session facts a lifecycle-hook payload carries, plus the sink to fire at.
///
/// One seam serves the whole session: the subagent pair is cloned into a background job's
/// completion path so `SubagentStop` fires where the child actually joins, and the turn-loop
/// quartet fires from the `-p` turn driver.
#[derive(Clone)]
pub struct SubagentHookSeam {
    emitter: Arc<dyn HookEmitter>,
    session_id: String,
    transcript_path: String,
    cwd: String,
}

impl SubagentHookSeam {
    /// Fix the session facts. `transcript_path` is the **parent** session's transcript — the same
    /// value `SessionStart` carries, not the child's own file (observed, `hooks/subagent-start.json`).
    #[must_use]
    pub fn new(
        emitter: Arc<dyn HookEmitter>,
        session_id: impl Into<String>,
        transcript_path: impl Into<String>,
        cwd: impl Into<String>,
    ) -> Self {
        Self {
            emitter,
            session_id: session_id.into(),
            transcript_path: transcript_path.into(),
            cwd: cwd.into(),
        }
    }

    /// Fire `SubagentStart` for a spawn that is about to run.
    pub fn start(&self, agent_id: &str, agent_type: &str) {
        let payload = jack_hooks::subagent_start_payload(
            &self.session_id,
            &self.transcript_path,
            &self.cwd,
            agent_id,
            agent_type,
        );
        self.emitter.emit(SUBAGENT_START, &payload);
    }

    /// Fire `SubagentStop` for a spawn that has joined, carrying the child's final message.
    ///
    /// `permission_mode` is the child's **resolved** mode when the caller knows it; `None` omits
    /// the field rather than inventing a default (umbrella #256).
    pub fn stop(
        &self,
        agent_id: &str,
        agent_type: &str,
        permission_mode: Option<&str>,
        last_assistant_message: &str,
    ) {
        let payload = jack_hooks::subagent_stop_payload(
            &self.session_id,
            &self.transcript_path,
            &self.cwd,
            permission_mode,
            agent_id,
            agent_type,
            last_assistant_message,
        );
        self.emitter.emit(SUBAGENT_STOP, &payload);
    }

    /// Fire `SessionStart` when a session begins.
    ///
    /// `source` is caller-supplied: the observed capture recorded `"startup"` for a fresh
    /// session, and the resume/fork variants are unobserved (umbrella #256).
    pub fn session_start(&self, source: &str) {
        let payload = jack_hooks::session_start_payload(
            &self.session_id,
            &self.transcript_path,
            &self.cwd,
            source,
        );
        self.emitter.emit(SESSION_START, &payload);
    }

    /// Fire `UserPromptSubmit` when a user turn is submitted, carrying the prompt.
    ///
    /// `permission_mode` is the **effective** mode when the caller knows it; `None` omits the
    /// field rather than inventing one.
    pub fn user_prompt_submit(&self, permission_mode: Option<&str>, prompt: &str) {
        let payload = jack_hooks::user_prompt_submit_payload(
            &self.session_id,
            &self.transcript_path,
            &self.cwd,
            permission_mode,
            prompt,
        );
        self.emitter.emit(USER_PROMPT_SUBMIT, &payload);
    }

    /// Fire `PreToolUse` for a tool call that is about to run.
    ///
    /// `tool_input` is the assembled call arguments and `tool_use_id` the provider's call id,
    /// passed through **opaquely** (the same id the [`crate::ToolRunner`] receives). Emitted
    /// before dispatch, so the payload carries no `tool_response`.
    pub fn pre_tool_use(
        &self,
        permission_mode: Option<&str>,
        tool_name: &str,
        tool_input: &Value,
        tool_use_id: &str,
    ) {
        let payload = jack_hooks::pre_tool_use_payload(
            &self.session_id,
            &self.transcript_path,
            &self.cwd,
            permission_mode,
            tool_name,
            tool_input,
            tool_use_id,
        );
        self.emitter.emit(PRE_TOOL_USE, &payload);
    }

    /// Fire `PostToolUse` for a tool call that has finished, carrying the tool's result.
    ///
    /// `tool_response` is the result content the loop hands back to the model; `tool_use_id` is
    /// the same id `PreToolUse` carried.
    pub fn post_tool_use(
        &self,
        permission_mode: Option<&str>,
        tool_name: &str,
        tool_input: &Value,
        tool_response: &Value,
        tool_use_id: &str,
    ) {
        let payload = jack_hooks::post_tool_use_payload(
            &self.session_id,
            &self.transcript_path,
            &self.cwd,
            permission_mode,
            tool_name,
            tool_input,
            tool_response,
            tool_use_id,
        );
        self.emitter.emit(POST_TOOL_USE, &payload);
    }

    /// Fire `Stop` when the session's turn ends, carrying the final assistant message.
    ///
    /// The caller fires this **after** the turn's messages are recorded, so the transcript the
    /// payload points at is complete at the moment the hook observes it.
    pub fn stop_turn(&self, permission_mode: Option<&str>, last_assistant_message: &str) {
        let payload = jack_hooks::stop_payload(
            &self.session_id,
            &self.transcript_path,
            &self.cwd,
            permission_mode,
            last_assistant_message,
        );
        self.emitter.emit(STOP, &payload);
    }

    /// Fire `SessionEnd` when a session ends. The observed reason for a completed `-p` turn is
    /// `"other"`; the other reasons are unobserved (umbrella #256).
    pub fn session_end(&self, reason: &str) {
        let payload = jack_hooks::session_end_payload(
            &self.session_id,
            &self.transcript_path,
            &self.cwd,
            reason,
        );
        self.emitter.emit(SESSION_END, &payload);
    }
}

/// The call identity `tool_call` saw, keyed by call id: `(tool_name, tool_input)`.
type CallIdentity = HashMap<String, (String, Value)>;

/// The tool-event half of the lifecycle bus (#256 slice 3): a [`TurnObserver`] that fires
/// `PreToolUse` / `PostToolUse` at the loop's **dispatch seam**.
///
/// The agent loop already reports each tool call before it runs and each result after it returns
/// (`TurnObserver::tool_call` / `tool_result`); this adapter forwards exactly those two callbacks
/// to the shared [`SubagentHookSeam`], so no second seam is introduced. Emission stays non-blocking
/// and fail-open: the real emitter spawns its hook thread and returns.
///
/// Only the tool events are fired here. The text/thinking callbacks are no-ops because this
/// observer is armed on the `-p` driver, which prints its transcript at the end rather than
/// rendering a live stream; a UI observer is layered separately where one is needed.
pub struct HookTurnObserver {
    seam: SubagentHookSeam,
    /// The **effective** permission mode when the caller knows it; `None` omits the field rather
    /// than inventing one (the `SubagentStop` precedent).
    permission_mode: Option<String>,
    /// The call identity `tool_call` saw, keyed by call id. `tool_result` hands back only the id
    /// and the result, but the observed `PostToolUse` payload **repeats** `tool_name` and
    /// `tool_input` — so the adapter remembers them rather than guessing. The entry is removed
    /// when the result comes back, so a long turn does not accumulate calls.
    calls: Mutex<CallIdentity>,
}

impl HookTurnObserver {
    /// Arm the tool events for one turn over `seam`, with the effective `permission_mode`.
    #[must_use]
    pub fn new(seam: SubagentHookSeam, permission_mode: Option<String>) -> Self {
        Self {
            seam,
            permission_mode,
            calls: Mutex::new(HashMap::new()),
        }
    }
}

impl TurnObserver for HookTurnObserver {
    fn text_delta(&self, _text: &str) {}

    fn text_done(&self) {}

    fn tool_call(&self, call_id: &str, name: &str, input: &Value) {
        self.calls
            .lock()
            .expect("hook call map poisoned")
            .insert(call_id.to_owned(), (name.to_owned(), input.clone()));
        self.seam
            .pre_tool_use(self.permission_mode.as_deref(), name, input, call_id);
    }

    fn tool_result(&self, call_id: &str, content: &Value, _is_error: bool) {
        let Some((name, input)) = self
            .calls
            .lock()
            .expect("hook call map poisoned")
            .remove(call_id)
        else {
            // `tool_result` for a call this observer never saw as `tool_call` — do not invent a
            // name/input pair for a payload whose observed shape requires them.
            return;
        };
        self.seam.post_tool_use(
            self.permission_mode.as_deref(),
            &name,
            &input,
            content,
            call_id,
        );
    }
}

#[cfg(test)]
mod tests {
    //! Slice 3 of umbrella #256: `PreToolUse` / `PostToolUse` fired from a **real agent turn**
    //! through the loop's dispatch seam, witnessed **at the child seam** — the command hook
    //! subprocess reads the payload on stdin and appends it to a file.
    //!
    //! The configured arm is anchored as hard as the slice-2 quartet test: the stub tool runner
    //! blocks until the `PreToolUse` line is on disk, then writes its own marker, and only then
    //! returns — so `PreToolUse` demonstrably preceded the tool, and the `PostToolUse` line can
    //! only appear after it. The control arm runs the **same helper, same turn content, same
    //! dispatch sequence and same log path** with only the hooks config changed (a different event
    //! is named): the tool still runs and no child writes a line. Asserting only that the hook is
    //! "callable" would pass in both arms; these do not.

    use super::*;
    use crate::agent::{Agent, AgentConfig, ToolOutput, ToolRunner};
    use crate::testing::StubProvider;
    use async_trait::async_trait;
    use jack_provider::{ContentBlock, Event, Message, Quirks, Role, StopReason, ToolDefinition};
    use serde_json::json;
    use std::time::{Duration, Instant};

    const SESSION_ID: &str = "66666666-7777-4888-8999-000000000000";
    /// The observed call identity (fixture `hooks/hook-payloads.json`), used verbatim so the
    /// assertion is about passthrough, not about a value this test invented.
    const TOOL_CALL_ID: &str = "chatcmpl-tool-8faf8b3be0bababa";
    const TOOL_INPUT: &str = r#"{"command":"echo hook6","description":"Echo hook6"}"#;
    const TOOL_OUTPUT: &str = "hook6";
    const PERMISSION_MODE: &str = "bypassPermissions";

    struct OrderingRunner {
        hook_log: PathBuf,
        tool_marker: PathBuf,
    }

    #[async_trait]
    impl ToolRunner for OrderingRunner {
        async fn run(&self, _call_id: &str, _tool: &str, _input: &Value) -> ToolOutput {
            // Wait for the PreToolUse child to append its payload. The emitter runs on its own
            // thread, so the ordering is enforced here, not assumed from thread scheduling.
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                let saw_pre = std::fs::read_to_string(&self.hook_log)
                    .map(|text| text.contains("\"hook_event_name\":\"PreToolUse\""))
                    .unwrap_or(false);
                if saw_pre {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            std::fs::write(&self.tool_marker, "the tool ran").expect("write tool marker");
            ToolOutput {
                content: TOOL_OUTPUT.to_owned(),
                blocks: None,
                transcript: None,
                is_error: false,
            }
        }
    }

    fn fixture() -> Value {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../conformance/fixtures/hooks/hook-payloads.json"
        );
        let raw = std::fs::read_to_string(path)
            .expect("the hook-payload observation record must be present on this base");
        serde_json::from_str(&raw).expect("hook-payloads.json must parse")
    }

    /// The fixture's full field set for `event`: the common four plus that event's extra fields.
    fn fixture_fields(fixture: &Value, event: &str) -> Vec<String> {
        let spec = &fixture["events_fired"][event];
        assert!(
            spec.is_object(),
            "fixture must carry an events_fired entry for {event}"
        );
        let mut fields: Vec<String> = fixture["common_fields"]
            .as_array()
            .unwrap()
            .iter()
            .chain(spec["extra_fields"].as_array().unwrap())
            .map(|v| v.as_str().unwrap().to_owned())
            .collect();
        fields.sort();
        fields
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("jack-256-tool-hooks-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A `>> <log>` command body: the payload arrives on stdin and each child appends exactly one
    /// JSON line, so the file is the observation record.
    ///
    /// One `printf` of `"$(cat)"` (not `cat` followed by a separate newline write) so the line is
    /// never observable half-written: the tool runner keys on the payload's own event name, and a
    /// newline lagging behind it could let the next event's line concatenate onto it.
    fn append_payload_command(log: &Path) -> String {
        format!("printf '%s\\n' \"$(cat)\" >> '{}'", log.display())
    }

    fn bash_tool() -> ToolDefinition {
        ToolDefinition {
            name: "Bash".into(),
            description: "Run a shell command".into(),
            input_schema: json!({ "type": "object" }),
        }
    }

    fn one_tool_scripts() -> StubProvider {
        StubProvider::new(Quirks::VANILLA)
            .with_script(vec![
                Event::ToolCallDelta {
                    id: TOOL_CALL_ID.into(),
                    name: Some("Bash".into()),
                    arguments_json: TOOL_INPUT.into(),
                },
                Event::MessageStop {
                    stop_reason: StopReason::ToolUse,
                },
            ])
            .with_script(vec![
                Event::TextDelta {
                    text: "done".into(),
                },
                Event::MessageStop {
                    stop_reason: StopReason::EndTurn,
                },
            ])
    }

    fn user_message() -> Vec<Message> {
        vec![Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: "Use the Bash tool to run exactly: echo hook6. Then reply done.".into(),
            }],
            is_meta: false,
        }]
    }

    fn hooks_config(command: &str, events: &[&str]) -> HooksConfig {
        let mut map = serde_json::Map::new();
        for event in events {
            map.insert(
                (*event).to_owned(),
                json!([
                    { "hooks": [{ "type": "command", "command": command, "timeout": 20 }] }
                ]),
            );
        }
        serde_json::from_value(Value::Object(map)).unwrap()
    }

    fn seam_with(config: HooksConfig, cwd: &Path) -> SubagentHookSeam {
        let emitter = CommandHookEmitter::new(Arc::new(config), cwd.to_path_buf());
        SubagentHookSeam::new(
            Arc::new(emitter),
            SESSION_ID,
            cwd.join("transcript.jsonl").to_string_lossy(),
            cwd.to_string_lossy(),
        )
    }

    /// The outputs of one real one-tool turn: its transcript and the two witness paths.
    struct TurnRun {
        result: crate::RunResult,
        hook_log: PathBuf,
        tool_marker: PathBuf,
    }

    /// Run one real one-tool turn. **Identical in both arms** — same provider script, same
    /// messages, same tool runner (which blocks until a `PreToolUse` line appears), same observer
    /// construction, same `<cwd>/hooks.log` path. **Only** the hooks config differs: the firing
    /// arm names the two tool events, the control arm names another event. A control built from a
    /// different turn shape would prove nothing.
    async fn run_one_tool_turn(tag: &str, configure_tool_hooks: bool) -> TurnRun {
        let cwd = temp_dir(tag);
        let hook_log = cwd.join("hooks.log");
        let tool_marker = cwd.join("tool-ran");
        let command = append_payload_command(&hook_log);
        // THE only difference between the arms.
        let config = if configure_tool_hooks {
            hooks_config(&command, &[PRE_TOOL_USE, POST_TOOL_USE])
        } else {
            // The hook machinery is armed (a command hook is configured) but NOT for the tool
            // events, so a write could only come from an event this observer must not fire.
            hooks_config(&command, &["Stop"])
        };
        let observer = HookTurnObserver::new(seam_with(config, &cwd), Some(PERMISSION_MODE.into()));
        let agent = Agent::new(
            Box::new(one_tool_scripts()),
            AgentConfig {
                model: "stub-model".into(),
                ..Default::default()
            },
        )
        .with_tools(
            vec![bash_tool()],
            Box::new(OrderingRunner {
                hook_log: hook_log.clone(),
                tool_marker: tool_marker.clone(),
            }),
        );
        let result = agent
            .run_with(user_message(), Some(&observer))
            .await
            .expect("stub turn runs");
        TurnRun {
            result,
            hook_log,
            tool_marker,
        }
    }

    /// Whether the turn's transcript carries the tool's result — proof the same turn executed its
    /// tool in both arms, independent of anything the hooks did.
    fn tool_ran(result: &crate::RunResult) -> bool {
        result.messages.iter().any(|message| {
            message.content.iter().any(|block| {
                matches!(
                    block,
                    ContentBlock::ToolResult { content, .. }
                        if content.as_str() == Some(TOOL_OUTPUT)
                )
            })
        })
    }

    #[tokio::test]
    async fn a_real_turn_fires_pre_and_post_tool_use_at_the_child_seam() {
        let fixture = fixture();

        // Firing arm.
        let fired = run_one_tool_turn("turn", true).await;
        assert_eq!(fired.result.outcome, crate::TurnOutcome::EndTurn);
        let cwd = fired.hook_log.parent().expect("hook log has a parent");
        let cwd_str = cwd.to_string_lossy();

        // The PostToolUse child is on a detached thread spawned after the tool returned; wait for
        // its line rather than assuming it has landed.
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut text = String::new();
        while Instant::now() < deadline {
            text = std::fs::read_to_string(&fired.hook_log).unwrap_or_default();
            if text.matches("\"hook_event_name\"").count() >= 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        // Ordering, observed on disk: the runner refused to return until PreToolUse was written,
        // and PostToolUse could not be spawned until the runner returned.
        assert!(
            fired.tool_marker.exists(),
            "the ordering probe never recorded the tool run: {text:?}"
        );

        let records: Vec<Value> = text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).expect("each hook line is one JSON payload"))
            .collect();
        assert_eq!(
            records.len(),
            2,
            "exactly the two tool events fired, no more: {text:?}"
        );
        assert_eq!(records[0]["hook_event_name"], "PreToolUse");
        assert_eq!(records[1]["hook_event_name"], "PostToolUse");

        // Every payload carries exactly the fixture's observed field set.
        for record in &records {
            let event = record["hook_event_name"].as_str().unwrap();
            let mut keys: Vec<String> = record
                .as_object()
                .expect("every payload is a JSON object")
                .keys()
                .cloned()
                .collect();
            keys.sort();
            assert_eq!(
                keys,
                fixture_fields(&fixture, event),
                "{event} must carry exactly the fixture's field set"
            );
            assert_eq!(record["session_id"], SESSION_ID);
            assert_eq!(record["cwd"], cwd_str.as_ref());
            assert_eq!(
                record["permission_mode"], PERMISSION_MODE,
                "{event} carries the effective mode"
            );
        }

        // The observed fields, asserted on what the child actually received — pre before the tool
        // ran, post after, with the tool's own result.
        let pre = &records[0];
        assert_eq!(pre["tool_name"], "Bash");
        assert_eq!(
            pre["tool_input"],
            json!({"command": "echo hook6", "description": "Echo hook6"})
        );
        assert_eq!(pre["tool_use_id"], TOOL_CALL_ID);
        assert!(
            pre.get("tool_response").is_none(),
            "PreToolUse must not carry a tool_response: {pre}"
        );

        let post = &records[1];
        assert_eq!(post["tool_name"], "Bash");
        assert_eq!(
            post["tool_input"],
            json!({"command": "echo hook6", "description": "Echo hook6"})
        );
        assert_eq!(post["tool_use_id"], TOOL_CALL_ID);
        assert_eq!(post["tool_response"], TOOL_OUTPUT);

        // Control arm: the SAME helper, the SAME turn content, the SAME dispatch sequence, the
        // SAME path (`<cwd>/hooks.log`) — only the config differs. `temp_dir` recreates the
        // directory, so its absence cannot be a leftover from the firing run.
        let control = run_one_tool_turn("turn", false).await;
        assert_eq!(control.result.outcome, crate::TurnOutcome::EndTurn);
        assert!(
            control.tool_marker.exists(),
            "the control turn must reach the same post-dispatch point"
        );
        assert!(
            tool_ran(&control.result),
            "the control turn must still execute the tool"
        );
        assert!(
            !control.hook_log.exists(),
            "an unconfigured event must not run a hook: {:?}",
            std::fs::read_to_string(&control.hook_log)
        );
    }

    /// #282 / spec §2.8: a plugin root's `hooks/hooks.json` registers on the session's bus, and a
    /// launch without the root does not gain the hook — the payload is attributable to the root.
    #[test]
    fn plugin_hooks_register_on_the_session_bus() {
        let home = temp_dir("282-home");
        let cwd = temp_dir("282-cwd");
        let plugin = temp_dir("282-plugin");
        std::fs::create_dir_all(plugin.join("hooks")).unwrap();
        std::fs::write(
            plugin.join("hooks").join("hooks.json"),
            r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"echo PLUGIN-FIRED"}]}]}}"#,
        )
        .unwrap();

        let with = session_hooks(&home, &cwd, &[plugin]);
        let commands: Vec<&str> = with
            .for_event(SESSION_START)
            .iter()
            .flat_map(|matcher| matcher.hooks.iter())
            .filter_map(|hook| hook.command.as_deref())
            .collect();
        assert!(
            commands.contains(&"echo PLUGIN-FIRED"),
            "the plugin hook must register: {commands:?}"
        );

        let without = session_hooks(&home, &cwd, &[]);
        assert!(
            !without
                .for_event(SESSION_START)
                .iter()
                .flat_map(|matcher| matcher.hooks.iter())
                .any(|hook| hook.command.as_deref() == Some("echo PLUGIN-FIRED")),
            "without the root the plugin hook must not appear"
        );
    }
}
