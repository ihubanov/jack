//! #488 acceptance, driven through the **real** agent loop.
//!
//! This file is its own integration-test binary on purpose. The witness asserts on the
//! process-wide `--debug` sink, so it must not share a process with other agent turns: a peer
//! test's verified turn also logs `jack-memory: no durable fact …`, which made the same
//! assertions flaky when they lived beside the other memory tests (pipeline 8702, job 172729).
//!
//! The discriminator: a turn whose tool sequence contains **zero `remember_fact` calls** still
//! commits a fact, derived by the harness from the structured completion record, and the fact is
//! read back from the sink's durable list — never the in-band readback flag (#487).

use std::sync::{Arc, Mutex};

use jack_core::testing::{SharedStub, StubProvider, StubToolRunner};
use jack_core::{
    Agent, AgentConfig, MemoryCapture, MemoryKind, MemoryRecord, MemorySink, TurnCommit,
};
use jack_provider::{
    ContentBlock, Event, Message, Origin, Quirks, Role, StopReason, ToolDefinition,
};
use serde_json::{json, Value};

const REQUEST: &str = "the release bundle gate rejects our archive every time; work out why";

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

/// A sink with a real staging half: `stage` collects, `finish_turn` commits (or drops).
/// `stored` is the independent read surface the witness grades on — outside the write path.
#[derive(Default)]
struct FactStagingSink {
    staged: Mutex<Vec<MemoryRecord>>,
    stored: Mutex<Vec<MemoryRecord>>,
    finish_calls: Mutex<Vec<bool>>,
}

impl MemorySink for FactStagingSink {
    fn write(&self, _record: &MemoryRecord) -> Result<(), String> {
        // The turn-end observation is not what this test grades (#436 filters it in production).
        Ok(())
    }

    fn stage(&self, record: &MemoryRecord) -> Result<(), String> {
        self.staged.lock().unwrap().push(record.clone());
        Ok(())
    }

    fn finish_turn(&self, verified: bool) -> Result<TurnCommit, String> {
        self.finish_calls.lock().unwrap().push(verified);
        let drained: Vec<MemoryRecord> = {
            let mut staged = self.staged.lock().unwrap();
            staged.drain(..).collect()
        };
        let committed = if verified {
            self.stored.lock().unwrap().extend(drained.iter().cloned());
            drained.len()
        } else {
            0
        };
        Ok(TurnCommit {
            committed,
            dropped: if verified { 0 } else { drained.len() },
            held: 0,
            held_verdicts: Vec::new(),
            unjudged: 0,
            unverified: 0,
            queued: 0,
        })
    }
}

/// The process-wide `--debug` sink, so the #488 status line is asserted where it is emitted.
#[derive(Default)]
struct MemoryLines(Mutex<Vec<String>>);

impl jack_provider::debug::DebugSink for MemoryLines {
    fn log(&self, message: &str) {
        self.0.lock().unwrap().push(message.to_string());
    }
}

impl MemoryLines {
    fn matching(&self, prefix: &str) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.starts_with(prefix))
            .cloned()
            .collect()
    }
}

/// A witness line on fd 2 (libtest captures the print macros for a passing test).
fn witness(line: &str) {
    use std::io::Write as _;
    use std::os::unix::io::FromRawFd as _;
    let mut fd2 = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(2) });
    let _ = fd2.write_all(format!("{line}\n").as_bytes());
}

/// A scripted turn whose ONLY tool call is `Bash`, with **zero** `remember_fact` calls.
///
/// Arm 1 has a verifiable outcome (a green check) and must commit a harness-staged fact; arm 2 has
/// none and must stage nothing and say so.
#[tokio::test]
async fn the_harness_stages_a_durable_fact_without_any_remember_fact_call() {
    let debug = Arc::new(MemoryLines::default());
    assert!(
        jack_provider::debug::install(debug.clone()),
        "this test owns the integration binary's debug sink"
    );

    // --- grounded arm: one green check, no remember_fact. ---
    let stub = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "b1",
                "Bash",
                json!({ "command": "cargo test -p jack-core" }),
            ))
            .with_script(text_turn("all green")),
    );
    let sink = Arc::new(FactStagingSink::default());
    let agent = Agent::new(
        Box::new(stub),
        AgentConfig {
            session_id: Some("s488".to_string()),
            dispatch: jack_core::DispatchSettings {
                mode: jack_core::DispatchMode::Off,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .with_tools(
        vec![ToolDefinition {
            name: "Bash".to_string(),
            description: "run a command".to_string(),
            input_schema: json!({ "type": "object" }),
        }],
        Box::new(StubToolRunner::returning(
            "test result: ok. 12 passed; 0 failed; 0 ignored",
        )),
    )
    .with_memory_capture(MemoryCapture::new(sink.clone(), "project.test"));

    let result = agent
        .run_with(vec![user(REQUEST)], None)
        .await
        .expect("turn");
    assert!(result.verified, "the green turn is verified");

    // Discriminator: the model never staged anything.
    let remember_calls = result
        .messages
        .iter()
        .flat_map(|message| &message.content)
        .filter(
            |block| matches!(block, ContentBlock::ToolUse { name, .. } if name == "remember_fact"),
        )
        .count();
    assert_eq!(
        remember_calls, 0,
        "the witness requires zero remember_fact calls"
    );

    // Independent read: what the sink DURABLY committed, outside the agent's write path.
    let stored = sink.stored.lock().unwrap().clone();
    assert_eq!(stored.len(), 1, "one harness-staged fact committed");
    assert_eq!(stored[0].kind, MemoryKind::Fact);
    assert!(
        stored[0].content.contains("cargo test -p jack-core"),
        "the fact names the grounded command: {}",
        stored[0].content
    );
    assert!(
        stored[0].content.contains("test result: ok"),
        "the fact names the check that passed: {}",
        stored[0].content
    );
    assert!(
        !stored[0].content.contains("all green"),
        "the fact is grounded in the tool record, not the assistant's prose: {}",
        stored[0].content
    );
    assert_eq!(*sink.finish_calls.lock().unwrap(), vec![true]);
    assert!(
        debug.matching("jack-memory: no durable fact").is_empty(),
        "a grounded turn must not emit the silent line"
    );
    assert!(
        !debug
            .matching("jack-memory: harness staged 1 fact")
            .is_empty(),
        "the harness names the fact it staged"
    );

    // --- grounded-or-silent arm: prose only, no verifiable outcome. ---
    debug.0.lock().unwrap().clear();
    let quiet_stub =
        SharedStub::new(StubProvider::new(Quirks::VANILLA).with_script(text_turn("looks done")));
    let quiet_sink = Arc::new(FactStagingSink::default());
    let quiet_agent = Agent::new(
        Box::new(quiet_stub),
        AgentConfig {
            session_id: Some("s488b".to_string()),
            dispatch: jack_core::DispatchSettings {
                mode: jack_core::DispatchMode::Off,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .with_memory_capture(MemoryCapture::new(quiet_sink.clone(), "project.test"));

    let quiet = quiet_agent
        .run_with(vec![user(REQUEST)], None)
        .await
        .expect("turn");
    assert!(quiet.verified);
    assert!(
        quiet_sink.staged.lock().unwrap().is_empty(),
        "no verifiable outcome ⇒ stage nothing"
    );
    assert!(
        quiet_sink.stored.lock().unwrap().is_empty(),
        "nothing fabricated may reach the durable list"
    );
    let silent = debug.matching("jack-memory: no durable fact");
    assert_eq!(
        silent,
        vec!["jack-memory: no durable fact (no verifiable outcome)".to_string()],
        "the harness reports its silence in words: {:?}",
        debug.0.lock().unwrap()
    );
    // Status honesty: the pass ran, but no fact was written — both are spelled.
    let commit_line = debug
        .matching("jack-memory: verified=true")
        .pop()
        .expect("the verified turn logs its commit outcome");
    assert!(
        commit_line.contains("wrote=false"),
        "verified=true must not imply a write: {commit_line}"
    );
    assert!(
        commit_line.contains("committed=0"),
        "the honest zero is still reported: {commit_line}"
    );
    witness(
        "WITNESS #488 remember_fact_calls=0 staged=1 committed=1 read_back=1 \
         ungrounded_staged=0 line=no-durable-fact wrote=false",
    );
}
