//! The headless renderer: the `Ui` used by `jack -p` and by tests.
//!
//! It is the reason the core is never blocked on the terminal UI (§6.3). It renders
//! [`UiEvent`]s to stdout and never waits for a human: input comes from a scripted
//! queue, and permission is answered from policy.
//!
//! Two output formats:
//! - [`OutputFormat::Text`] — human-readable one-liners.
//! - [`OutputFormat::StreamJson`] — the `--output-format stream-json` vocabulary
//!   (`system/init` → `assistant` → `result`), pinned by `docs/spec/tui/stream-json.md` (#20) and
//!   serialized by [`crate::stream_json`]. This is the non-interactive machine output that
//!   `jack -p --output-format stream-json` emits.

use crate::stream_json::{self, AssistantEvent, ResultEvent, SessionInit};
use crate::{
    Checkpoint, DialogQuestion, InputEvent, PermissionDecision, PermissionRequest, QuestionOutcome,
    RewindChoice, Ui, UiEvent,
};
use async_trait::async_trait;
use std::io::{self, Write};
use std::sync::Mutex;

/// How a [`HeadlessUi`] serializes events to stdout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputFormat {
    /// Human-readable text: assistant deltas stream verbatim, other events as one-liners.
    #[default]
    Text,
    /// One JSON object per line in the `stream-json` vocabulary
    /// (`docs/spec/tui/stream-json.md` §2–§4): a `system`/`init` preamble, one `assistant`
    /// message per turn, and a terminal `result`.
    StreamJson,
}

/// Default policy for [`HeadlessUi`] when a permission request arrives and there is no
/// live human to ask.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HeadlessPermission {
    /// Answer every request with `Deny`. The safe default for a non-interactive run.
    #[default]
    DenyAll,
    /// Answer every request with `Allow`. Callers opt into this only after their own
    /// policy layer has already cleared the call.
    AllowAll,
}

/// A non-interactive [`Ui`]: renders to stdout, pulls input from a scripted queue,
/// answers permission from a fixed policy.
///
/// Cloning is not provided; `core` holds it as `Arc<HeadlessUi>`. Internal state is
/// behind a `Mutex`, so the `&self` methods are safe to call concurrently.
pub struct HeadlessUi {
    format: OutputFormat,
    permission: HeadlessPermission,
    /// Scripted inputs, consumed front-to-back. When empty, [`Ui::next_input`] returns
    /// [`InputEvent::Quit`] — i.e. "no more prompts", which ends a `-p` run cleanly.
    inputs: Mutex<Vec<InputEvent>>,
    /// A sink for the rendered bytes; defaults to stdout, overridable for tests.
    out: Mutex<Box<dyn Write + Send>>,
    /// `stream-json` session preamble, emitted as the first line. `None` for the text format
    /// or when the caller does not supply one.
    init: Option<SessionInit>,
    /// Whether the `system/init` line has been written yet.
    init_written: Mutex<bool>,
    /// Accumulates [`UiEvent::AssistantTextDelta`] text until the message completes.
    assistant_buf: Mutex<String>,
    /// Call id → tool name, recorded from `ToolCallRequested` so the text sink can dispatch the
    /// result by kind (T-23), the same way the ratatui transcript does.
    tool_names: Mutex<std::collections::HashMap<String, String>>,
    /// Monotonic source for per-event ids (`uuid`, message `id`).
    seq: Mutex<u64>,
}

impl HeadlessUi {
    /// A headless renderer writing to stdout in the given format, denying all
    /// permission requests, with no scripted input.
    pub fn new(format: OutputFormat) -> Self {
        Self {
            format,
            permission: HeadlessPermission::DenyAll,
            inputs: Mutex::new(Vec::new()),
            out: Mutex::new(Box::new(io::stdout())),
            init: None,
            init_written: Mutex::new(false),
            assistant_buf: Mutex::new(String::new()),
            tool_names: Mutex::new(std::collections::HashMap::new()),
            seq: Mutex::new(0),
        }
    }

    /// A headless renderer in the `stream-json` format, with the `system`/`init`
    /// preamble supplied by the caller (the `-p` path knows cwd/model/tools/session id).
    ///
    /// The `system`/`init` line is written lazily, immediately before the first emitted event,
    /// so a run with no events still produces no output.
    pub fn stream_json(init: SessionInit) -> Self {
        Self {
            init: Some(init),
            ..Self::new(OutputFormat::StreamJson)
        }
    }

    /// Set the fallback permission policy (builder style).
    pub fn with_permission(mut self, permission: HeadlessPermission) -> Self {
        self.permission = permission;
        self
    }

    /// Queue input events to be returned by successive [`Ui::next_input`] calls
    /// (builder style). Used to drive replay/scripted sessions in tests.
    pub fn with_inputs(mut self, inputs: Vec<InputEvent>) -> Self {
        self.inputs = Mutex::new(inputs);
        self
    }

    /// Redirect rendered output to an arbitrary sink (builder style). Intended for
    /// tests, which assert on the captured bytes.
    pub fn with_sink<W: Write + Send + 'static>(mut self, sink: W) -> Self {
        self.out = Mutex::new(Box::new(sink));
        self
    }

    fn model(&self) -> String {
        self.init
            .as_ref()
            .map(|i| i.model.clone())
            .unwrap_or_default()
    }

    fn session_id(&self) -> String {
        self.init
            .as_ref()
            .map(|i| i.session_id.clone())
            .unwrap_or_default()
    }

    /// The next per-event id. Deterministic (a counter), so tests are stable.
    fn next_id(&self) -> String {
        let mut n = self.seq.lock().unwrap();
        *n += 1;
        format!("jack-{:08x}", *n)
    }

    /// Write one already-serialized JSON line plus a trailing newline, and flush.
    fn write_line(&self, line: &str) {
        let mut out = self.out.lock().unwrap();
        let _ = out.write_all(line.as_bytes());
        let _ = out.write_all(b"\n");
        let _ = out.flush();
    }

    /// Render one [`UiEvent`] to the `stream-json` vocabulary.
    fn emit_stream_json(&self, event: &UiEvent) {
        // The `system`/`init` preamble precedes every other frame, once.
        if let Some(init) = &self.init {
            let mut written = self.init_written.lock().unwrap();
            if !*written {
                *written = true;
                drop(written);
                if let Ok(line) = stream_json::system_init(init) {
                    self.write_line(&line);
                }
            }
        }

        match event {
            UiEvent::AssistantTextDelta { text, .. } => {
                self.assistant_buf.lock().unwrap().push_str(text);
            }
            UiEvent::AssistantTextDone { .. } => {
                let text = std::mem::take(&mut *self.assistant_buf.lock().unwrap());
                let ev =
                    AssistantEvent::text(text, self.model(), self.session_id(), self.next_id());
                if let Ok(line) = serde_json::to_string(&ev) {
                    self.write_line(&line);
                }
            }
            UiEvent::RunResult {
                session_id,
                result,
                stop_reason,
                num_turns,
                duration_ms,
                duration_api_ms,
                usage,
            } => {
                let ev = ResultEvent::from_run(
                    session_id.clone(),
                    result.clone(),
                    stop_reason.clone(),
                    *num_turns,
                    *duration_ms,
                    usage.clone(),
                    self.next_id(),
                )
                .with_duration_api_ms(*duration_api_ms);
                if let Ok(line) = serde_json::to_string(&ev) {
                    self.write_line(&line);
                }
            }
            // Tool-lifecycle frames are folded into the assistant/result frames for now rather
            // than invented. Per-turn
            // `TurnStarted`/`TurnFinished` are superseded by the run-level `RunResult` here, and
            // `UserTurn` (a TUI-transcript attribution aid, #145) has no stream-json frame, and
            // #799's `PeerTurn` is the same kind of aid — a `-p` run has no peer inbox to wake.
            // T-24: thinking is display-only and the stream-json vocabulary has no reasoning
            // frame, so a `-p` run never invents one (no observed frame in that vocabulary
            // carries it).
            UiEvent::ThinkingDelta { .. }
            | UiEvent::ThinkingDone { .. }
            | UiEvent::UsageUpdated { .. }
            | UiEvent::TurnStarted { .. }
            | UiEvent::UserTurn { .. }
            | UiEvent::QueuedPending { .. }
            | UiEvent::QueuedNotice { .. }
            | UiEvent::QueuedDelivered { .. }
            | UiEvent::QueuedDropped { .. }
            | UiEvent::MetaTurn { .. }
            | UiEvent::PeerTurn { .. }
            | UiEvent::TurnFinished { .. }
            | UiEvent::ToolCallRequested { .. }
            | UiEvent::ToolCallStarted { .. }
            | UiEvent::ToolCallFinished { .. }
            | UiEvent::ToolOutputDelta { .. }
            | UiEvent::AgentStarted { .. }
            | UiEvent::AgentToolCall { .. }
            | UiEvent::AgentToolFinished { .. }
            | UiEvent::AgentTextDelta { .. }
            | UiEvent::AgentThinkingDelta { .. }
            | UiEvent::AgentToolOutput { .. }
            | UiEvent::AgentRoundFinished { .. }
            | UiEvent::AgentFinished { .. }
            // #433: no per-agent tree in the stream-json vocabulary; the child's outcome is still
            // `AgentFinished`.
            | UiEvent::AgentSettled { .. }
            | UiEvent::Notice { .. }
            // #757: a block notice is the same dimmed-row presentation as `Notice`, differing
            // only in how many rows it takes. The stream-json vocabulary has no frame for either,
            // so a `-p` run invents none.
            | UiEvent::NoticeBlock { .. }
            // #736: a report is a takeover pane's own output; the stream-json vocabulary has no
            // frame for it, so a `-p` run invents none.
            | UiEvent::Report { .. }
            // #515 gap 1: a discard is a retraction of rows already painted, and stream-json has
            // no un-send; the replacement reply arrives as ordinary text deltas, which IS the
            // frame a consumer acts on.
            | UiEvent::AssistantDiscarded { .. }
            // #433: `TurnSettled` is the interactive working-row seam; the stream-json
            // vocabulary has no per-turn settle frame, so a `-p` run invents none.
            | UiEvent::TurnSettled { .. }
            // #471: the monitor count is a live-row figure; the stream-json vocabulary has no
            // frame for it, so a `-p` run invents none.
            | UiEvent::MonitorsChanged { .. }
            // #819: the session's armed-schedule count is a live-row figure too, and a `-p` run
            // has no bar to draw it on.
            | UiEvent::SchedulesChanged { .. }
            // #295 gap 2: the background-task count is a live-row figure too; the stream-json
            // vocabulary has no frame for it, so a `-p` run invents none.
            | UiEvent::BackgroundTasksChanged { .. }
            // #295 gap 5: equally a live-header figure with no stream-json frame.
            | UiEvent::HistoryFolded { .. }
            // #798: the hold marker is a live-row figure, and a `-p` run has no row -- its hold news
            // arrives as the turn receipt -- so no frame.
            | UiEvent::MemoryHold { .. }
            | UiEvent::Error { .. } => {}
        }
    }

    fn render_text(&self, event: &UiEvent) -> io::Result<()> {
        let mut out = self.out.lock().unwrap();
        match event {
            UiEvent::AssistantTextDelta { text, .. } => {
                out.write_all(text.as_bytes())?;
            }
            UiEvent::AssistantTextDone { .. } => {
                out.write_all(b"\n")?;
            }
            UiEvent::ToolCallRequested {
                call_id,
                name,
                input,
                ..
            } => {
                // T-23: remember the kind so the result dispatches the same way the interactive
                // transcript does; the header carries the kind's salient argument.
                self.tool_names
                    .lock()
                    .unwrap()
                    .insert(call_id.clone(), name.clone());
                let header = crate::tool_render::call_header(name, input);
                writeln!(out, "\n[tool] {header}")?;
            }
            UiEvent::ToolCallFinished {
                call_id, outcome, ..
            } => {
                let tool = self.tool_names.lock().unwrap().remove(call_id);
                let summary = crate::tool_render::headless_summary(tool.as_deref(), outcome);
                writeln!(out, "[tool result] {summary}")?;
            }
            UiEvent::Notice { message, .. } => {
                // #841: a report carrying a body folds to ONE summary line, the same row the
                // interactive pane draws; its bytes stay in the job log the row names. A one-line
                // notice has nothing to fold and is written as-is.
                let shown = crate::notice::fold_summary(message).unwrap_or_else(|| message.clone());
                writeln!(out, "[note] {shown}")?;
            }
            // #413: the queued acknowledgement is an ordinary notice to a plain-text sink — the
            // same `[note]` row it drew while this travelled as `UiEvent::Notice`, so a `-p`
            // transcript stays byte-identical. Only the interactive pane binds and rewrites it.
            UiEvent::QueuedNotice { message, .. } => {
                writeln!(out, "[note] {message}")?;
            }
            // #757: one `[note]` row per source line, the same shape the interactive pane draws.
            // The plain sink has no theme, so it uses the `[note]` prefix the default theme uses.
            UiEvent::NoticeBlock { message } => {
                for line in message.lines() {
                    writeln!(out, "[note] {line}")?;
                }
            }
            // #736: the plain-text sink writes a report as-is, one line each -- the same posture
            // the interactive pane takes, so a piped `/takeover` and an on-screen one agree.
            UiEvent::Report { text } => {
                write!(out, "{text}")?;
                if !text.ends_with('\n') {
                    writeln!(out)?;
                }
            }
            UiEvent::Error { message } => {
                writeln!(out, "[error] {message}")?;
            }
            UiEvent::TurnFinished { stop_reason, .. } => {
                writeln!(out, "[turn ended: {stop_reason:?}]")?;
            }
            // T-24: thinking is a renderer-side reasoning block; the plain-text sink renders only
            // the answer, so a `-p` transcript stays byte-identical whether or not the model
            // reasoned first.
            UiEvent::ThinkingDelta { .. }
            | UiEvent::ThinkingDone { .. }
            | UiEvent::UsageUpdated { .. } => {}
            // #433: the plain-text sink has no live row to clear; the turn's terminal line is
            // written from `TurnFinished`, which still follows.
            UiEvent::TurnSettled { .. } => {}
            UiEvent::TurnStarted { .. }
            | UiEvent::UserTurn { .. }
            | UiEvent::QueuedPending { .. }
            | UiEvent::QueuedDelivered { .. }
            | UiEvent::QueuedDropped { .. }
            | UiEvent::MetaTurn { .. }
            | UiEvent::PeerTurn { .. }
            | UiEvent::ToolCallStarted { .. }
            | UiEvent::ToolOutputDelta { .. }
            | UiEvent::AgentStarted { .. }
            | UiEvent::AgentToolCall { .. }
            | UiEvent::AgentToolFinished { .. }
            | UiEvent::AgentTextDelta { .. }
            | UiEvent::AgentThinkingDelta { .. }
            | UiEvent::AgentToolOutput { .. }
            | UiEvent::AgentRoundFinished { .. }
            | UiEvent::AgentFinished { .. }
            // #433: no live row and no per-agent tree in either headless sink; the child's
            // outcome still arrives as `AgentFinished`.
            | UiEvent::AgentSettled { .. }
            // #471: no live row in the plain-text sink, so there is no count to draw.
            | UiEvent::MonitorsChanged { .. }
            // #819: the session's armed-schedule count is a live-row figure too, and a `-p` run
            // has no bar to draw it on.
            | UiEvent::SchedulesChanged { .. }
            // #295 gap 2: no live row in the plain-text sink, so there is no count to draw.
            | UiEvent::BackgroundTasksChanged { .. }
            // #295 gap 5: no header in the plain-text sink either.
            | UiEvent::HistoryFolded { .. }
            // #515 gap 1: the plain-text sink writes a delta straight to stdout, so a draft it
            // already printed cannot be retracted here; the `[note]` the guard emits beside this
            // names the discard, and the redone answer follows it. Only a live pane has rows.
            | UiEvent::AssistantDiscarded { .. }
            // #798: the hold marker is state on the live row's own surface, and the plain-text sink
            // has no row to attach it to.
            | UiEvent::MemoryHold { .. }
            | UiEvent::RunResult { .. } => {}
        }
        out.flush()
    }
}

#[async_trait]
impl Ui for HeadlessUi {
    async fn emit(&self, event: UiEvent) {
        // Rendering is best-effort at this layer: if stdout is gone, we do not tear
        // down the turn. A renderer that needs to react to a broken sink can override.
        match self.format {
            OutputFormat::StreamJson => self.emit_stream_json(&event),
            OutputFormat::Text => {
                let _ = self.render_text(&event);
            }
        }
    }

    async fn next_input(&self) -> InputEvent {
        let mut q = self.inputs.lock().unwrap();
        if q.is_empty() {
            InputEvent::Quit
        } else {
            q.remove(0)
        }
    }

    async fn request_permission(&self, request: PermissionRequest) -> PermissionDecision {
        match self.permission {
            HeadlessPermission::AllowAll => PermissionDecision::AllowAlways,
            HeadlessPermission::DenyAll => PermissionDecision::Deny {
                feedback: Some(format!(
                    "headless run cannot ask for permission to use `{}`",
                    request.tool
                )),
            },
        }
    }

    async fn request_rewind(&self, _checkpoints: &[Checkpoint]) -> RewindChoice {
        // No human and no key capture: never rewind. Cancelling restores nothing, which is the
        // fail-safe — a headless run must not silently pick a checkpoint and discard work.
        RewindChoice::Cancel
    }

    async fn request_question(&self, _questions: Vec<DialogQuestion>) -> QuestionOutcome {
        // A headless run has nobody to ask, so it never invents an answer: declining is the
        // fail-safe, and `AskUserQuestion` refuses in exactly the same place (#431).
        QuestionOutcome::Declined
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{StopReason, ToolOutcome};
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    /// A `Write` sink that records everything, so tests can inspect rendered bytes.
    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);
    impl Write for Capture {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn capture(ui: HeadlessUi) -> (Arc<Mutex<Vec<u8>>>, HeadlessUi) {
        let cap = Capture::default();
        (cap.0.clone(), ui.with_sink(cap))
    }

    fn keyset(v: &serde_json::Value) -> std::collections::BTreeSet<String> {
        v.as_object().unwrap().keys().cloned().collect()
    }

    /// #32 acceptance: the emitted shape matches the **pinned fixture** key-for-key,
    /// line-by-line — modulo the documented M1 cost gap (`modelUsage` omitted, §4.3).
    #[tokio::test]
    async fn stream_json_matches_pinned_fixture_shape() {
        // Read the fixture at RUNTIME, not `include_str!`: the publish export prunes
        // `conformance/` (the recordings carry the observed vendor wire tokens), so a
        // compile-time embed made the exported tree's test binaries unbuildable (#242, #304).
        // SKIP — reported, never a vacuous pass.
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("conformance/fixtures/tui/stream-json.jsonl");
        let Ok(fixture) = std::fs::read_to_string(&path) else {
            eprintln!(
                "SKIP (#304): {} is absent (a publish-export tree prunes conformance/), so this \
                 fixture-pinned test cannot run; it did NOT pass vacuously",
                path.display()
            );
            return;
        };
        let want: Vec<serde_json::Value> = fixture
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).expect("fixture line is JSON"))
            .collect();

        let (buf, ui) = capture(HeadlessUi::stream_json(SessionInit::new("/w", "sid", "m")));
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "hi".into(),
        })
        .await;
        ui.emit(UiEvent::AssistantTextDone { turn: 1 }).await;
        ui.emit(UiEvent::RunResult {
            session_id: "sid".into(),
            result: "hi".into(),
            stop_reason: StopReason::EndTurn,
            num_turns: 1,
            duration_ms: 1,
            // #680: no model call, so no wire time was measured.
            duration_api_ms: 0,
            usage: crate::RunUsage {
                input_tokens: 1,
                output_tokens: 1,
                calls: 1,
                unreported_calls: 0,
                // #661: this stub's wire states no cache breakdown.
                cache_read_input_tokens: None,
                cache_creation_input_tokens: None,
            },
        })
        .await;
        let got: Vec<serde_json::Value> = String::from_utf8(buf.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).expect("emitted line is JSON"))
            .collect();

        assert_eq!(got.len(), want.len(), "line count (init+assistant+result)");
        for (i, (g, w)) in got.iter().zip(&want).enumerate() {
            assert_eq!(g["type"], w["type"], "type of line {i}");
            assert_eq!(g.get("subtype"), w.get("subtype"), "subtype of line {i}");
            let mut expected = keyset(w);
            if w["type"] == "result" {
                expected.remove("modelUsage"); // documented M1 omission
            }
            if i == 0 {
                // #153 class 5 — a declared, intentional divergence: Jack emits `jack_code_version`
                // where the pinned capture carries a vendored `*_code_version` key. Swap the KEY in
                // the EXPECTED set; the capture itself is NOT edited (docs/spec/tui/stream-json.md
                // §4.1 pins Jack's spelling). Every other init key must still match key-for-key.
                let vendored = expected
                    .iter()
                    .find(|k| k.ends_with("_code_version"))
                    .cloned();
                assert!(
                    vendored.is_some(),
                    "the pinned capture is expected to carry a `*_code_version` key"
                );
                expected.remove(&vendored.unwrap());
                expected.insert("jack_code_version".to_string());
            }
            assert_eq!(keyset(g), expected, "top-level keys of line {i}");
        }
        // The assistant message's nested shape must match too.
        assert_eq!(
            keyset(&got[1]["message"]),
            keyset(&want[1]["message"]),
            "assistant.message keys"
        );
        assert_eq!(
            keyset(&got[1]["message"]["content"][0]),
            keyset(&want[1]["message"]["content"][0]),
            "content block keys"
        );
        assert_eq!(
            keyset(&got[1]["message"]["usage"]),
            keyset(&want[1]["message"]["usage"]),
            "assistant usage keys"
        );
    }

    #[tokio::test]
    // Acceptance (#18): the headless impl drives one full turn with no terminal attached —
    // no TTY, no interactive input, output captured to a buffer.
    async fn headless_drives_one_turn_with_no_terminal() {
        let (buf, ui) = capture(HeadlessUi::new(OutputFormat::Text));

        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "hello ".into(),
        })
        .await;
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "world".into(),
        })
        .await;
        ui.emit(UiEvent::AssistantTextDone { turn: 1 }).await;
        ui.emit(UiEvent::ToolCallFinished {
            call_id: "c1".into(),
            outcome: ToolOutcome::Ok {
                content: "42".into(),
                data: None,
            },
        })
        .await;
        ui.emit(UiEvent::TurnFinished {
            turn: 1,
            stop_reason: StopReason::EndTurn,
            detail: None,
        })
        .await;

        let text = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        assert!(text.contains("hello world\n"), "got: {text:?}");
        assert!(text.contains("[tool result] 42"), "got: {text:?}");
    }

    /// T-23, headless half: the text sink dispatches a finished call by kind through the same pure
    /// dispatcher the transcript uses — a `Grep` reports its match summary, a `Bash` keeps its raw
    /// output — so the per-kind rendering is exercised with no terminal attached.
    #[tokio::test]
    async fn headless_text_dispatches_tool_results_by_kind() {
        let (buf, ui) = capture(HeadlessUi::new(OutputFormat::Text));
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "g".into(),
            name: "Grep".into(),
            input: json!({"pattern": "TODO", "path": "src"}),
        })
        .await;
        ui.emit(UiEvent::ToolCallFinished {
            call_id: "g".into(),
            outcome: ToolOutcome::Ok {
                content: "Found 2 files".into(),
                data: Some(json!({
                    "mode": "files_with_matches",
                    "numFiles": 2,
                    "filenames": ["a.rs", "b.rs"]
                })),
            },
        })
        .await;
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "b".into(),
            name: "Bash".into(),
            input: json!({"command": "echo RAW"}),
        })
        .await;
        ui.emit(UiEvent::ToolCallFinished {
            call_id: "b".into(),
            outcome: ToolOutcome::Ok {
                content: "RAW_BASH_OUT".into(),
                data: None,
            },
        })
        .await;

        let text = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        assert!(
            text.contains("[tool] \u{00bb} Grep TODO in src"),
            "the Grep header lost its kind's argument shape: {text:?}"
        );
        assert!(
            text.contains("[tool result] 2 files matched \u{b7} a.rs \u{b7} b.rs"),
            "the Grep result did not dispatch to its match summary: {text:?}"
        );
        assert!(
            text.contains("[tool] \u{00bb} Bash echo RAW"),
            "the Bash header is missing: {text:?}"
        );
        assert!(
            text.contains("[tool result] RAW_BASH_OUT"),
            "the Bash result lost its raw output: {text:?}"
        );
    }

    /// #32 acceptance shape: a `-p` turn in `stream-json` emits `system/init` → `assistant` →
    /// `result/success`, one JSON object per line (docs/spec/tui/stream-json.md §2–§4).
    #[tokio::test]
    async fn stream_json_emits_vocabulary() {
        let init = SessionInit::new("/work", "sid-1", "test-model");
        let (buf, ui) = capture(HeadlessUi::stream_json(init));

        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "hi".into(),
        })
        .await;
        ui.emit(UiEvent::AssistantTextDone { turn: 1 }).await;
        ui.emit(UiEvent::RunResult {
            session_id: "sid-1".into(),
            result: "hi".into(),
            stop_reason: StopReason::EndTurn,
            num_turns: 1,
            duration_ms: 42,
            // #680: this stub measured nothing.
            duration_api_ms: 0,
            usage: crate::RunUsage {
                input_tokens: 10,
                output_tokens: 2,
                calls: 1,
                unreported_calls: 0,
                // #661: this stub's wire states no cache breakdown.
                cache_read_input_tokens: None,
                cache_creation_input_tokens: None,
            },
        })
        .await;

        let text = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        let lines: Vec<serde_json::Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).expect("each line is one JSON object"))
            .collect();

        assert_eq!(lines.len(), 3, "init + assistant + result: {text:?}");
        assert_eq!(lines[0]["type"], "system");
        assert_eq!(lines[0]["subtype"], "init");
        assert_eq!(lines[0]["model"], "test-model");
        assert_eq!(lines[0]["session_id"], "sid-1");
        assert_eq!(lines[1]["type"], "assistant");
        assert_eq!(lines[1]["message"]["role"], "assistant");
        assert_eq!(lines[1]["message"]["content"][0]["text"], "hi");
        assert_eq!(lines[2]["type"], "result");
        assert_eq!(lines[2]["subtype"], "success");
        assert_eq!(lines[2]["stop_reason"], "end_turn");
        assert_eq!(lines[2]["result"], "hi");
        assert_eq!(lines[2]["duration_ms"], 42);
        assert_eq!(lines[2]["usage"]["output_tokens"], 2);
    }

    #[tokio::test]
    async fn stream_json_init_is_written_once() {
        let (buf, ui) = capture(HeadlessUi::stream_json(SessionInit::new("/w", "s", "m")));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::TurnStarted { turn: 2 }).await;
        let text = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        let inits = text.lines().filter(|l| l.contains("\"init\"")).count();
        assert_eq!(inits, 1, "init emitted exactly once: {text:?}");
    }

    #[tokio::test]
    async fn empty_input_queue_quits() {
        let ui = HeadlessUi::new(OutputFormat::Text);
        assert_eq!(ui.next_input().await, InputEvent::Quit);
    }

    #[tokio::test]
    async fn scripted_input_is_consumed_in_order() {
        let ui = HeadlessUi::new(OutputFormat::Text).with_inputs(vec![
            InputEvent::Submit {
                text: "do this".into(),
                display: String::new(),
                images: Vec::new(),
            },
            InputEvent::Interrupt,
        ]);
        assert_eq!(
            ui.next_input().await,
            InputEvent::Submit {
                text: "do this".into(),
                display: String::new(),
                images: Vec::new(),
            }
        );
        assert_eq!(ui.next_input().await, InputEvent::Interrupt);
        assert_eq!(ui.next_input().await, InputEvent::Quit);
    }

    #[tokio::test]
    async fn default_permission_is_deny() {
        let ui = HeadlessUi::new(OutputFormat::Text);
        let d = ui
            .request_permission(PermissionRequest {
                call_id: "c1".into(),
                tool: "Bash".into(),
                input: json!({"command": "rm -rf /"}),
                reason: "no matching allow rule".into(),
            })
            .await;
        assert!(matches!(d, PermissionDecision::Deny { .. }));
    }

    #[tokio::test]
    async fn headless_rewind_cancels() {
        // A headless run cannot pick a checkpoint: it must cancel, never silently rewind.
        let ui = HeadlessUi::new(OutputFormat::Text);
        let ck = Checkpoint {
            turn_index: 1,
            label: "first".into(),
            files: vec![],
            untracked: vec![],
        };
        let choice = ui.request_rewind(&[ck]).await;
        assert_eq!(choice, RewindChoice::Cancel);
    }
}
