//! #953: the PRODUCT default is the process-wide stop cell, and this file is the only place that
//! can pin it.
//!
//! Inside the library's own tests `cfg!(test)` is on, so an agent gets a fresh cell of its own — no
//! row can hear a neighbour's key. That is right for the tests and wrong for the program if it ever
//! leaked out: the operator's ctrl+k presses the process-wide cell, so an agent that quietly held
//! its own would never see it, and the key would look ignored.
//!
//! An INTEGRATION test compiles the library without `cfg(test)`, so an agent built here takes the
//! product path. No `with_hold`, no `on_the_process_hold()`: the key is pressed on the process cell
//! between the answer's two calls, and the second call must not run.
//!
//! Alone in its file, so no other row shares the process cell and no lock is needed.

use std::sync::{Arc, Mutex};

use jack_core::testing::{SharedStub, StubProvider};
use jack_core::{Agent, AgentConfig, ToolOutput, ToolRunner};
use jack_provider::{Event, Quirks, StopReason, ToolDefinition};
use serde_json::Value;

/// A two-call answer: `Read` A and `Read` B in ONE answer (one `MessageStop`), then a closing text
/// round. Both calls belong to the same answer on purpose — a second ANSWER is dispatched after the
/// key and its calls run anyway (#942 M3), so only this shape shows whether the rest of the answer
/// was stopped.
fn two_calls_then_a_close() -> StubProvider {
    StubProvider::new(Quirks::VANILLA)
        .with_script(vec![
            Event::ToolCallDelta {
                id: "call_a".into(),
                name: Some("Read".into()),
                arguments_json: serde_json::json!({ "file_path": "/tmp/x" }).to_string(),
            },
            Event::ToolCallDelta {
                id: "call_b".into(),
                name: Some("Read".into()),
                arguments_json: serde_json::json!({ "file_path": "/tmp/y" }).to_string(),
            },
            Event::MessageStop {
                stop_reason: StopReason::ToolUse,
            },
        ])
        .with_script(vec![
            Event::TextDelta {
                text: "both read".into(),
            },
            Event::MessageStop {
                stop_reason: StopReason::EndTurn,
            },
        ])
}

fn ran(call_id: &str) -> ToolOutput {
    ToolOutput {
        content: format!("ran {call_id}"),
        blocks: None,
        transcript: None,
        outcome: None,
        refusal: None,
        harness_authored: false,
        floor_refused: false,
        guard_refused: false,
        is_error: false,
    }
}

/// Declared, so the agent really hands these calls to the runner instead of dropping them as
/// unknown: without a definition the row could pass while nothing ever reached the presser.
fn read_tool() -> ToolDefinition {
    ToolDefinition {
        name: "Read".into(),
        description: "Read a file".into(),
        input_schema: serde_json::json!({ "type": "object" }),
    }
}

/// Records each call and presses the real operator key on the process-wide cell from inside the
/// FIRST one — the key lands while the answer is between its two calls, exactly as a human's would.
struct Presser(Arc<Mutex<Vec<String>>>);

#[async_trait::async_trait]
impl ToolRunner for Presser {
    async fn run(&self, call_id: &str, _tool: &str, _input: &Value) -> ToolOutput {
        self.0.lock().expect("calls").push(call_id.to_string());
        if call_id == "call_a" {
            jack_graph::workers::process_hold().stop(1);
        }
        ran(call_id)
    }
}

#[tokio::test]
async fn an_agent_without_a_hold_asks_the_process_cell_the_key_presses() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    // No `with_hold`: this is the product default, which under `cfg(test)` would be an own cell.
    let agent = Agent::new(
        Box::new(SharedStub::new(two_calls_then_a_close())),
        AgentConfig {
            model: "stub-model".into(),
            ..Default::default()
        },
    )
    .with_tools(vec![read_tool()], Box::new(Presser(seen.clone())));

    agent.run(vec![]).await.expect("stub turn runs");

    assert_eq!(
        *seen.lock().expect("calls"),
        vec!["call_a"],
        "the key was pressed on the process-wide cell, as the operator's ctrl+k does, and the \
         answer still ran its second call: an agent built without a hold is not asking that cell. \
         The product default must stay the process cell."
    );
}
