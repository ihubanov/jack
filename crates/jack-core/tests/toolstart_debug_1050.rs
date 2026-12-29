//! #1050 witness: a call leaves a `tool-start` row BEFORE it is dispatched, and a call that waits
//! by design says what it waits for.
//!
//! ## The reported symptom
//!
//! 1 run in 20 of the small jobs stood still for 248 s. The records show it plainly: a `TodoWrite`
//! end line at 22:29:08.913, and then nothing at all — no next request, no round close, no further
//! tool call — until the harness killed the run. The round never reached the transcript, so ANOTHER
//! call of the same reply had been started and never returned.
//!
//! Which one could not be said, because a call was logged only once it was DONE. The hung call was
//! invisible for exactly the reason it was interesting.
//!
//! ## What this pins
//!
//! Two properties, each against a call that really does not return:
//!
//! - **The start row** — `tool-start name=… call_id=… agent=…` reaches the sink while the call is
//!   still running, so a stand-still has a name. Its absence after a timeout is the failure.
//! - **The wait row** — a call that blocks on a person or on a background thing logs
//!   `tool-wait name=… for=…` beside its start, so a long wait there is not read as a hang. `Bash`
//!   is the row's NEGATIVE: it runs a command with its own timeout, so it must not claim to wait.
//!
//! The wait row has its OWN prefix rather than reusing `tool-call name=`: that spelling is what
//! every log reader in the repo greps for a FINISHED call — `ops/measure/wasted-calls.py` and
//! `conformance/ab/bench-queue-711-640/analysis.py` both pin `outcome=` straight behind it — so a
//! waiting row under that prefix would be counted as a call that finished with no outcome.
//!
//! The runner below hangs on `Bash` and answers everything else at once, so the hung call and the
//! waiting call are driven from their own tasks against one sink.
//!
//! ## Why this is its own test binary
//!
//! `jack_provider::debug::install` is process-wide and FIRST-WINS, exactly as in
//! `toolcall_debug_501.rs`; a shared binary would race its recorder.

use std::sync::Arc;
use std::sync::Mutex;

use jack_core::testing::{SharedStub, StubProvider};
use jack_core::{Agent, AgentConfig, DispatchMode, DispatchSettings, ToolOutput, ToolRunner};
use jack_provider::debug::DebugSink;
use jack_provider::{
    ContentBlock, Event, Message, Origin, Quirks, Role, StopReason, ToolDefinition,
};
use serde_json::Value;

/// The call that never returns — the stand-still the issue is about.
const HANG_ID: &str = "call-hang-1050";

/// The call that waits on a person by design.
const WAIT_ID: &str = "call-wait-1050";

/// How long the start row is given to arrive. It is emitted before the dispatch, so this is a
/// generous bound for a row that should be there in microseconds — and its expiry is the failure.
const PATIENCE: std::time::Duration = std::time::Duration::from_secs(5);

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

    fn with_prefix(&self, prefix: &str) -> Vec<String> {
        self.lines()
            .into_iter()
            .filter(|line| line.starts_with(prefix))
            .collect()
    }

    /// The rows naming `call_id`, whatever their kind.
    fn for_call(&self, call_id: &str) -> Vec<String> {
        let needle = format!("call_id={call_id}");
        self.lines()
            .into_iter()
            .filter(|line| line.contains(&needle))
            .collect()
    }

    /// Wait until `prefix` rows naming `call_id` exist, then hand them back.
    async fn await_rows(&self, prefix: &str, call_id: &str) -> Vec<String> {
        let needle = format!("call_id={call_id}");
        for _ in 0..200 {
            let hits = self
                .with_prefix(prefix)
                .into_iter()
                .filter(|line| line.contains(&needle))
                .collect::<Vec<_>>();
            if !hits.is_empty() {
                return hits;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        panic!(
            "no `{prefix}` row for {call_id} within {PATIENCE:?}; the whole log was: {:#?}",
            self.lines()
        );
    }
}

/// Write the witness to fd 2 directly: libtest hides the print macros for a PASSING test.
fn witness(line: &str) {
    use std::io::Write as _;
    use std::os::unix::io::FromRawFd as _;
    let mut fd2 = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(2) });
    let _ = fd2.write_all(format!("{line}\n").as_bytes());
}

/// A runner that NEVER returns for `Bash` and answers every other tool at once.
struct HangingRunner {
    /// Names the runner hangs on.
    hangs_on: &'static str,
}

#[async_trait::async_trait]
impl ToolRunner for HangingRunner {
    async fn run(&self, _call_id: &str, tool: &str, _input: &Value) -> ToolOutput {
        if tool == self.hangs_on {
            // The call under test: it never settles, so nothing after it can be logged by RETURNING.
            std::future::pending::<()>().await;
        }
        ToolOutput {
            harness_authored: false,
            floor_refused: false,
            guard_refused: false,
            refusal: None,
            content: "answered".to_string(),
            blocks: None,
            transcript: None,
            is_error: false,
            outcome: None,
        }
    }
}

fn user(text: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text: text.into() }],
        is_meta: false,
        origin: Origin::Operator,
    }
}

fn text_turn(text: &str) -> Vec<Event> {
    vec![
        Event::TextDelta { text: text.into() },
        Event::MessageStop {
            stop_reason: StopReason::EndTurn,
        },
    ]
}

fn tool_turn(id: &str, name: &str, input: Value) -> Vec<Event> {
    vec![
        Event::ToolCallDelta {
            id: id.into(),
            name: Some(name.into()),
            arguments_json: input.to_string(),
        },
        Event::MessageStop {
            stop_reason: StopReason::ToolUse,
        },
    ]
}

fn tool_definition(name: &str) -> ToolDefinition {
    ToolDefinition {
        name: name.into(),
        description: format!("the {name} tool"),
        input_schema: serde_json::json!({ "type": "object" }),
    }
}

fn dispatch_off() -> DispatchSettings {
    DispatchSettings {
        mode: DispatchMode::Off,
        ..Default::default()
    }
}

/// An agent whose FIRST reply is one call to `Bash` (which hangs) and whose second reply is one call
/// to `AskUserQuestion` (which answers at once), each from its own task.
async fn build(lead: &SharedStub) -> Agent {
    Agent::new(
        Box::new(lead.clone()),
        AgentConfig {
            dispatch: dispatch_off(),
            ..Default::default()
        },
    )
    .with_tools(
        vec![tool_definition("Bash"), tool_definition("AskUserQuestion")],
        Box::new(HangingRunner { hangs_on: "Bash" }),
    )
}

#[tokio::test]
async fn a_started_call_names_itself_before_it_runs_and_a_waiting_call_says_someone_else_is_owed() {
    let sink = Arc::new(LineRecorder::default());
    assert!(
        jack_provider::debug::install(sink.clone()),
        "this test binary owns the debug sink; a second install would leave the assertions unwitnessed"
    );

    // 1. The call that never returns. Its task is abandoned on purpose — nothing awaits it.
    let hung_lead = SharedStub::new(StubProvider::new(Quirks::VANILLA).with_script(tool_turn(
        HANG_ID,
        "Bash",
        serde_json::json!({ "command": "sleep 100000" }),
    )));
    let hung = tokio::spawn({
        let agent = build(&hung_lead).await;
        async move { agent.run_with(vec![user("stand still")], None).await }
    });

    // 1a. The start row exists WHILE the call runs — this is the whole of #1050 part 1, and the
    //     absence (a timeout) is the failure the issue describes.
    let starts = sink.await_rows("tool-start ", HANG_ID).await;
    let start = starts.first().expect("a start row was awaited");
    assert!(
        start.contains("name=Bash"),
        "the start row must name the call, got: {start}"
    );
    assert!(
        start.contains("call_id="),
        "the start row must carry the call id, got: {start}"
    );
    assert!(
        start.contains("agent=main"),
        "the start row must attribute the agent, got: {start}"
    );
    assert!(
        start.contains("command=sleep 100000"),
        "the start row carries the same shortened input as the end row, got: {start}"
    );
    // 1b. And it says what ran. `Bash` runs a command with its own timeout, so it claims no wait.
    assert!(
        !sink
            .for_call(HANG_ID)
            .iter()
            .any(|l| l.starts_with("tool-wait ")),
        "Bash must not claim to wait on a person or a background thing, saw: {:#?}",
        sink.for_call(HANG_ID)
    );
    // 1c. NEGATIVE — the call has NOT returned, so there is no `tool-call`/`outcome` row for it.
    //     Without this the row could pass by being emitted after the call, which is the defect.
    assert!(
        !sink
            .for_call(HANG_ID)
            .iter()
            .any(|line| line.starts_with("tool-call ")),
        "a hung call must have no end row yet; saw: {:#?}",
        sink.for_call(HANG_ID)
    );

    // 2. The call that waits on a person: its result comes at once, but the wait row must be there
    //    BEFORE the dispatch, so it is checked on the same sink by its own id.
    let waiting_lead = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                WAIT_ID,
                "AskUserQuestion",
                serde_json::json!({ "question": "which archive?" }),
            ))
            .with_script(text_turn("done")),
    );
    let outcome = build(&waiting_lead)
        .await
        .run_with(vec![user("ask")], None)
        .await
        .expect("the waiting turn completes");
    assert_eq!(outcome.outcome, jack_core::TurnOutcome::EndTurn);

    let waits = sink
        .for_call(WAIT_ID)
        .into_iter()
        .filter(|line| line.starts_with("tool-wait "))
        .collect::<Vec<_>>();
    let wait = waits
        .first()
        .unwrap_or_else(|| panic!("no `tool-wait` row for {WAIT_ID}; saw: {:#?}", sink.lines()));
    assert!(
        wait.contains("name=AskUserQuestion"),
        "the wait row must name the call, got: {wait}"
    );
    assert!(
        wait.contains("for="),
        "the wait row must say what it waits FOR as its own field, got: {wait}"
    );
    assert!(
        wait.contains("a person"),
        "the wait row must say a person is owed, got: {wait}"
    );

    hung.abort();
    witness(&format!(
        "WITNESS #1050 start_rows_while_running={} hung_end_rows=0 wait_rows={}",
        starts.len(),
        waits.len()
    ));
    for line in [start, wait] {
        witness(&format!("WITNESS #1050 line: {line}"));
    }
}
