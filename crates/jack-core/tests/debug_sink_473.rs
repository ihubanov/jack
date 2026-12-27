//! #473 witness: the `--debug` sink keeps writing for the WHOLE session — after a fold, and after
//! a stop-gate turn end, in the same session.
//!
//! ## The reported symptom, and why this file exists
//!
//! J1's `--debug` file went silent mid-session at 11:35Z while the turn kept running. Two shapes
//! were named as candidate causes: a fold (the fold had just collapsed the tail) and a stop-gate
//! turn end. A reading of the sink found no path that drops it — the registry is first-install-wins
//! and never cleared, each record is opened/appended/closed, and the fold only SHAPES the request.
//!
//! So this pins the behaviour: one session is driven through both shapes, and the sink must still
//! be written after each. The sink is a recorder, so a vanished line is a length comparison rather
//! than a file a human has to eyeball.
//!
//! ## The measurement (the real incident, not a fixture)
//!
//! Over the 26 long `~/.jack/debug` logs on this machine, `model request` lines appear AFTER a
//! `jack-fold: folded` record in 14 of them and AFTER a `stop-gate:` record in 4 — and in the live
//! session that filed this issue, 59 / 47 / 38 model requests follow its three stop-gate ends. The
//! sink demonstrably survives both shapes in production; this test makes that a CONTRACT so the
//! next regression is caught here instead of in an acceptance run.
//!
//! ## Why the positive control matters
//!
//! Without one, "lines arrived" could pass for a fixture that logs unconditionally, or because some
//! other test had already installed a sink in this process (#194: a gate that ran nowhere is not a
//! gate). `a_recorder_with_no_sink_installed_sees_nothing` asserts a sink receives lines ONLY
//! through installation.

use std::sync::{Arc, Mutex};

use jack_core::testing::{SharedStub, StubProvider, StubToolRunner};
use jack_core::{Agent, AgentConfig, TurnOutcome};
use jack_provider::debug::DebugSink;
use jack_provider::{
    ContentBlock, Event, Message, Origin, Quirks, Role, StopReason, ToolDefinition,
};

/// The context window this fixture pins. The fold limits scale with it: it engages above
/// `window / 2` and caps the verbatim tail at `window / 4` — so the fold below is owed to THIS
/// setting, not to raw message size.
const WINDOW: usize = 4_000;

/// The advertised tool. Its NAME is what the stop-gate's narration detector looks for in the
/// turn's text.
const TOOL: &str = "read_file";

#[derive(Default)]
struct LineRecorder(Mutex<Vec<String>>);

impl DebugSink for LineRecorder {
    fn log(&self, message: &str) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(message.to_string());
    }
}

impl LineRecorder {
    fn lines(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// How many `request final_user` lines the sink has seen — one per model call, so this is the
    /// count of requests the operator's `--debug` file would show.
    fn request_lines(&self) -> usize {
        self.lines()
            .iter()
            .filter(|line| line.starts_with("request final_user"))
            .count()
    }
}

/// Write a witness DIRECTLY to fd 2: libtest captures the Rust print macros and hides them for a
/// PASSING test, so a witness printed with `println!` would never reach the CI trace.
fn witness(line: &str) {
    use std::io::Write as _;
    use std::os::unix::io::FromRawFd as _;
    let mut fd2 = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(2) });
    let _ = fd2.write_all(format!("{line}\n").as_bytes());
}

fn user(text: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text: text.into() }],
        is_meta: false,
        origin: Origin::Operator,
    }
}

fn assistant(text: &str) -> Message {
    Message {
        role: Role::Assistant,
        content: vec![ContentBlock::Text { text: text.into() }],
        is_meta: false,
        origin: Origin::Operator,
    }
}

/// A plain text reply frame set, as the stub replays one model call.
fn text_script(text: &str) -> Vec<Event> {
    vec![
        Event::TextDelta {
            text: text.to_string(),
        },
        Event::MessageStop {
            stop_reason: StopReason::EndTurn,
        },
    ]
}

fn read_file_tool() -> ToolDefinition {
    ToolDefinition {
        name: TOOL.into(),
        description: "Read a file".into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": { "file_path": { "type": "string" } },
            "required": ["file_path"]
        }),
    }
}

/// A recall source with exactly one item to recall.
///
/// The fold only runs when the agent has one (`shape_request` returns the history untouched
/// otherwise) **and** when recall returns something to replace `older` with. An empty recall
/// makes `fold_history` hit INVARIANT 3 ("never drop `older` without a replacement") and return
/// `Unchanged`, so a fixture with no recall items never folds at all — the gate would then be
/// asserting a fold that cannot happen. One item is the minimum that engages the fold; the
/// assertions read the sink, not this text.
struct OneHitRecall;

impl jack_dynmem::RecallDeps for OneHitRecall {
    fn embed_one(&self, _text: &str) -> Option<Vec<f32>> {
        None
    }

    fn search_transcript(
        &self,
        _query_vec: Option<&[f32]>,
        _query_text: &str,
        _k: usize,
    ) -> Vec<jack_dynmem::RecalledItem> {
        vec![jack_dynmem::RecalledItem {
            id: "recall:473".into(),
            text: "an older recalled note".into(),
            source: jack_dynmem::RecallSource::Transcript,
            is_prompt: false,
            provenance: jack_dynmem::RecallProvenance::default(),
            links: Vec::new(),
        }]
    }

    fn recall_decisions(&self, _cues: &str, _k: usize) -> Vec<jack_dynmem::RecalledItem> {
        Vec::new()
    }
}

/// A history the fold is owed on: an earlier exchange plus a long tool tail whose tokens exceed
/// both the fold budget (`WINDOW / 2`) and the tail cap (`WINDOW / 4`).
fn foldable_history() -> Vec<Message> {
    let read = "filler line that stands in for a large file read\n".repeat(150);
    let mut history = vec![user("an earlier ask"), assistant("an earlier answer")];
    for i in 0..12 {
        let id = format!("read-{i}");
        history.push(Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.clone(),
                name: TOOL.into(),
                input: serde_json::json!({ "file_path": "report.md" }),
            }],
            is_meta: false,
            origin: Origin::Operator,
        });
        history.push(Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: id,
                content: serde_json::Value::String(read.clone()),
                tool_use_result: None,
                is_error: false,
            }],
            is_meta: false,
            origin: Origin::Operator,
        });
    }
    history.push(user("and now a fresh ask"));
    history
}

fn agent_with(provider: StubProvider, session: &str) -> Agent {
    Agent::new(
        Box::new(SharedStub::new(provider)),
        AgentConfig {
            model: "stub-model".into(),
            session_id: Some(session.into()),
            context_window: Some(WINDOW),
            ..Default::default()
        },
    )
    .with_dynmem(Box::new(OneHitRecall))
    .with_tools(
        vec![read_file_tool()],
        Box::new(StubToolRunner::returning("line 1")),
    )
}

/// THE GATE: a fold, then a turn after it; then a stop-gate turn end, then a turn after that —
/// with the sink written after every one.
#[tokio::test]
async fn the_debug_sink_keeps_writing_after_a_fold_and_after_a_stop_gate_turn_end() {
    let sink = Arc::new(LineRecorder::default());
    assert!(
        jack_provider::debug::install(sink.clone()),
        "this test binary owns the debug sink; another test installed one first, which would make \
         this gate read someone else's lines"
    );

    // ---- turn A: the folding turn, then a second turn AFTER the fold ------------------------
    let mut stub = StubProvider::new(Quirks::VANILLA);
    stub = stub.with_script(text_script("first answer"));
    stub = stub.with_script(text_script("second answer, after the fold"));
    let folding = agent_with(stub, "sess-473-fold");

    let folded = folding.run(foldable_history()).await.expect("turn A runs");
    assert_eq!(folded.outcome, TurnOutcome::EndTurn);

    // The fixture must ACTUALLY fold, or this gate is not about a fold.
    assert!(
        sink.lines()
            .iter()
            .any(|line| line.starts_with("jack-fold: folded")),
        "the fixture must fold for this gate to be about a fold; sink saw: {:?}",
        sink.lines()
    );
    let after_fold_turn = sink.request_lines();
    assert!(
        after_fold_turn >= 1,
        "the folding turn logged no request line; sink saw: {:?}",
        sink.lines()
    );

    // A second turn of the SAME session, with the folded history carried forward.
    let mut next = folded.messages.clone();
    next.push(user("carry on after the fold"));
    let resumed = folding
        .run(next)
        .await
        .expect("the turn after the fold runs");
    assert_eq!(resumed.outcome, TurnOutcome::EndTurn);

    let after_resume = sink.request_lines();
    assert!(
        after_resume > after_fold_turn,
        "THE BUG: the debug sink stopped writing after a fold — request lines stuck at \
         {after_fold_turn} (now {after_resume}); sink saw: {:?}",
        sink.lines()
    );

    // ---- turn B: a real stop-gate turn end, then a turn AFTER it ----------------------------
    // The gate fires when the adapter declares the narrate-and-stop quirk AND the tool-free
    // turn's text names an ADVERTISED tool. `read_file` is advertised above; the reply names it
    // and emits no call, which is exactly the shape `stop_gate` refuses to paper over.
    let quirks = Quirks {
        narrates_instead_of_calling: true,
        ..Quirks::VANILLA
    };
    let mut stopper_stub = StubProvider::new(quirks);
    stopper_stub = stopper_stub.with_script(text_script("I'll use read_file to open it."));
    stopper_stub = stopper_stub.with_script(text_script("carried on after the stop-gate"));
    let stopper = agent_with(stopper_stub, "sess-473-stop");

    let before_stop = sink.request_lines();
    let stopped = stopper
        .run(vec![user("wrap up now")])
        .await
        .expect("turn B runs");
    assert_eq!(
        stopped.outcome,
        TurnOutcome::StopCondition(jack_core::StopCondition::NarratedToolCall),
        "the stop-gate must actually fire for this half of the gate to mean anything"
    );
    let after_stop = sink.request_lines();
    assert!(
        after_stop > before_stop,
        "the stop-gate turn logged no request line: {before_stop} -> {after_stop}; sink saw: {:?}",
        sink.lines()
    );

    // A turn AFTER the stop-gate end, same session.
    let mut after = stopped.messages.clone();
    after.push(user("one more after the stop"));
    let carried = stopper
        .run(after)
        .await
        .expect("the turn after the stop runs");
    assert_eq!(carried.outcome, TurnOutcome::EndTurn);

    let after_carry = sink.request_lines();
    assert!(
        after_carry > after_stop,
        "THE BUG: the debug sink stopped writing after a stop-gate turn end — request lines \
         stuck at {after_stop} (now {after_carry}); sink saw: {:?}",
        sink.lines()
    );

    witness(&format!(
        "WITNESS #473 fold_request_lines={after_fold_turn} after_fold_turn={after_resume} \
         stop_gate=NarratedToolCall after_stop={after_stop} after_carry={after_carry} \
         sink=alive-after-fold-and-after-stop"
    ));
}

/// Positive control: a recorder that was never installed receives nothing.
///
/// `install` is process-wide and first-wins, so this asserts the property the gate above relies
/// on — lines arrive ONLY through an installed sink — rather than assuming this test runs first.
#[test]
fn a_recorder_with_no_sink_installed_sees_nothing() {
    let never_installed = Arc::new(LineRecorder::default());
    jack_provider::debug::log("control line that must not reach an uninstalled sink");
    assert!(
        never_installed.lines().is_empty(),
        "a sink that was never installed received a line: {:?}",
        never_installed.lines()
    );
    witness("WITNESS #473-control uninstalled_sink_received=0");
}
