//! #416: a turn that answers as if no instruction arrived must be diagnosable after the fact.
//!
//! Both recorded occurrences (J1 05:23Z, J2 06:50Z) left nothing to inspect: `--debug` was off and
//! the request body is never persisted (`live.rs` records the status only). The fix starts by
//! making the request measurable — one `--debug` line per model call naming the request's **final
//! user-role text block** and its length.
//!
//! Driven through the real agent loop (stub provider, one tool round), with the assertions at the
//! seam that matters: the line must agree with the bytes the provider actually received.

use std::sync::{Arc, Mutex};

use jack_core::testing::{SharedStub, StubProvider, StubToolRunner};
use jack_core::{Agent, AgentConfig, TurnOutcome};
use jack_provider::{
    ContentBlock, Event, Message, Origin, Quirks, Role, StopReason, ToolDefinition,
};
use serde_json::{json, Value};

const REQUEST: &str =
    "the export is approved: change the Excel writer to class-level def and commit it to this branch";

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
        input_schema: json!({ "type": "object" }),
    }
}

/// The process-wide `--debug` sink: the line is asserted where it is emitted, not inferred.
#[derive(Default)]
struct LineRecorder(Mutex<Vec<String>>);

impl jack_provider::debug::DebugSink for LineRecorder {
    fn log(&self, message: &str) {
        self.0.lock().unwrap().push(message.to_string());
    }
}

impl LineRecorder {
    fn request_lines(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.starts_with("request final_user"))
            .cloned()
            .collect()
    }
}

fn last_user_text(messages: &[Message]) -> String {
    messages
        .iter()
        .rev()
        .find(|m| m.role == Role::User)
        .map(|m| {
            m.content
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn the_debug_line_names_the_requests_final_user_block() {
    let sink = Arc::new(LineRecorder::default());
    assert!(
        jack_provider::debug::install(sink.clone()),
        "this test owns the integration binary's debug sink"
    );
    let stub = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("t1", "Read", json!({ "file_path": "export.rs" })))
            .with_script(text_turn("done")),
    );
    let agent = Agent::new(Box::new(stub.clone()), AgentConfig::default()).with_tools(
        vec![tool_definition("Read")],
        Box::new(StubToolRunner::returning("fn export() {}")),
    );

    let result = agent
        .run(vec![user(REQUEST)])
        .await
        .expect("the turn completes");
    assert_eq!(result.outcome, TurnOutcome::EndTurn);

    let lines = sink.request_lines();
    assert_eq!(
        lines.len(),
        2,
        "one line per model call (the ask, then the tool round): {lines:?}"
    );

    // The line must agree with the bytes the provider received — read back off the request that
    // was actually handed over, not re-derived from the transcript, and with no fixed shape.
    // `chars` is the final user block's trimmed length, `user_blocks` counts user-role messages,
    // `messages` counts all of them. A later change to what rides the request (say, keeping the
    // live ask as the final block) leaves this test green as long as the line keeps telling the
    // truth about what was sent.
    //
    // Today call 2's final user block is the tool result, so its `chars` reads 0. That is a
    // reading of this tree, not a requirement of the contract — nothing here forbids a later
    // non-zero value.
    let requests = stub.requests();
    assert_eq!(requests.len(), 2);
    for (call, (line, request)) in lines.iter().zip(&requests).enumerate() {
        let expect_chars = last_user_text(&request.messages).trim().chars().count();
        let expect_users = request
            .messages
            .iter()
            .filter(|m| m.role == Role::User)
            .count();
        for needle in [
            format!("chars={expect_chars} "),
            format!("user_blocks={expect_users} "),
            format!("messages={} ", request.messages.len()),
        ] {
            assert!(
                line.contains(&needle),
                "call {call}'s line disagrees with the wire on {needle:?}: {line}"
            );
        }
    }

    // The preview is what makes the reading human: the first line names the ask's opening.
    assert!(
        lines[0].contains(&REQUEST[..40]),
        "the first line's preview names the ask, got: {}",
        lines[0]
    );
    // #416's line proves the direction it was built for: it reads the request's FINAL user block
    // off the wire, so an ask-less final block shows as `chars=0` instead of passing silently.
    // This fixture runs with no session id, so request assembly is the transcript unchanged and
    // call 2's final user block is the tool result — the line reads `chars=0`, the honest reading
    // of a text-shaped request. Keeping this arm is what would still catch a silent regression.
    assert_eq!(last_user_text(&requests[1].messages).trim(), "");
}
