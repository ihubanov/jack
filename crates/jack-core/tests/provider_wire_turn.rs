//! End-to-end provider path (issue #29): the agent loop over the **real** provider wire
//! adapter, completing a streamed turn and calling a tool.
//!
//! The adapter and its decoder are exercised against the captured SSE fixtures (the same
//! bytes the live gateway returns), so this runs in CI without egress; a live `Transport`
//! (#27, the `live-transport` feature) drops in unchanged for the real endpoint.

use std::collections::VecDeque;
use std::io::{BufRead, Cursor};
use std::sync::Mutex;

use jack_core::testing::StubToolRunner;
use jack_core::{Agent, AgentConfig, TurnOutcome};
use jack_provider::{
    AnthropicWire, ContentBlock, Message, ProviderError, Role, ToolDefinition, Transport,
    WireRequest,
};

const TOOL_TURN: &str = include_str!("../../../conformance/fixtures/provider/sse-tool-turn.sse");
const TEXT_TURN: &str = include_str!("../../../conformance/fixtures/provider/sse-text-turn.sse");

/// A [`Transport`] that replays a queue of SSE bodies, one per `stream()` call.
struct ReplayTransport(Mutex<VecDeque<Vec<u8>>>);

impl ReplayTransport {
    fn new(bodies: impl IntoIterator<Item = String>) -> Self {
        Self(Mutex::new(
            bodies.into_iter().map(String::into_bytes).collect(),
        ))
    }
}

impl Transport for ReplayTransport {
    fn send(&self, _request: &WireRequest) -> Result<Box<dyn BufRead + Send>, ProviderError> {
        let body = self.0.lock().unwrap().pop_front().unwrap_or_default();
        Ok(Box::new(Cursor::new(body)))
    }
}

#[tokio::test]
async fn agent_completes_a_streamed_turn_and_calls_a_tool() {
    // Turn 1 streams a Bash tool call; turn 2 streams the final text.
    let provider = AnthropicWire::with_transport(
        "http://localhost",
        Box::new(ReplayTransport::new([
            TOOL_TURN.to_string(),
            TEXT_TURN.to_string(),
        ])),
    );

    let bash = ToolDefinition {
        name: "Bash".into(),
        description: "Run a shell command".into(),
        input_schema: serde_json::json!({ "type": "object" }),
    };
    let agent = Agent::new(
        Box::new(provider),
        AgentConfig {
            model: "nvidia/DeepSeek-V4.1-Flash-NVFP4".into(),
            ..Default::default()
        },
    )
    .with_tools(
        vec![bash],
        Box::new(StubToolRunner::returning("echo wire-probe")),
    );

    let result = agent
        .run(vec![Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: "run it".into(),
            }],
            is_meta: false,
        }])
        .await
        .expect("the turn completes");

    assert_eq!(result.outcome, TurnOutcome::EndTurn);
    assert_eq!(result.turns, 2, "tool turn, then the final turn");

    // user → assistant(tool_use Bash) → user(tool_result) → assistant(text)
    assert_eq!(result.messages.len(), 4);
    match &result.messages[1].content[0] {
        ContentBlock::ToolUse { name, input, .. } => {
            assert_eq!(name, "Bash");
            assert_eq!(
                input,
                &serde_json::json!({ "command": "echo wire-probe", "description": "Echo wire-probe" })
            );
        }
        other => panic!("expected tool_use, got {other:?}"),
    }
    match &result.messages[2].content[0] {
        // #76 made the poll nudge ON by default, so the result now carries its note: `echo
        // wire-probe` parses as a wait shape, the note is appended once, and the two are split by
        // a blank line (`repeat_nudge::append_note`). The assertion is built from the published
        // constant rather than a copy of the sentence, and still proves the tool's own output is
        // what precedes it.
        ContentBlock::ToolResult { content, .. } => assert_eq!(
            content,
            &format!(
                "echo wire-probe\n\n{}",
                jack_core::poll_nudge::POLL_NUDGE_NOTE
            )
        ),
        other => panic!("expected tool_result, got {other:?}"),
    }
    match &result.messages[3].content[0] {
        ContentBlock::Text { text } => assert_eq!(text, "ok"),
        other => panic!("expected text, got {other:?}"),
    }
}

#[test]
fn base_url_must_come_from_the_environment() {
    // No hardcoded host: with the WHOLE chain (#127: JACK_ -> CLAUDE_ -> ANTHROPIC_BASE_URL) unset
    // the live constructor refuses.
    let keys = ["JACK_BASE_URL", "CLAUDE_BASE_URL", "ANTHROPIC_BASE_URL"];
    let saved: Vec<Option<String>> = keys.iter().map(|k| std::env::var(k).ok()).collect();
    for k in keys {
        std::env::remove_var(k);
    }
    let err = jack_provider::base_url_from_env().unwrap_err();
    assert!(matches!(err, ProviderError::Unsupported(_)), "got {err:?}");
    for (k, v) in keys.iter().zip(saved) {
        if let Some(v) = v {
            std::env::set_var(k, v);
        }
    }
}
