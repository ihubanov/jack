//! #431 / #453 prefix-stability regression.
//!
//! The provider's prompt cache matches a byte prefix of the serialized request. When a
//! mid-turn recall block is appended at the tail, the second of two consecutive requests of
//! one turn must still carry the entire previous request's serialized messages unchanged.
//! `lift_synthetic_blocks` used to splice that block back up at the live ask's seat, which
//! shifted the in-flight tool history and broke the prefix after the first few KB.

use std::sync::Mutex;

use jack_core::poll_nudge::PollNudgeSettings;
use jack_core::repeat_nudge::RepeatNudgeSettings;
use jack_core::testing::{SharedStub, StubProvider};
use jack_core::{Agent, AgentConfig, ToolOutput, ToolRunner, TurnOutcome};
use jack_dynmem::{RecallDeps, RecallSource, RecalledItem};
use jack_provider::{
    ContentBlock, Event, Message, Origin, Quirks, Role, StopReason, ToolDefinition,
};
use serde_json::json;

const REQUEST: &str = "the release bundle gate rejects our archive every time; work out why";
const FIRST_RESULT: &str = "first read: the archive gate reports a single header mismatch";
const SECOND_CUE: &str = "NEWFILE src/gate/archive.rs — the header check rejects the bundle";

fn user(text: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text: text.into() }],
        is_meta: false,
        origin: Origin::Operator,
    }
}

fn tool_turn(id: &str) -> Vec<Event> {
    vec![
        Event::ToolCallDelta {
            id: id.into(),
            name: Some("read_file".into()),
            arguments_json: "{}".into(),
        },
        Event::MessageStop {
            stop_reason: StopReason::ToolUse,
        },
    ]
}

fn text_turn(text: &str) -> Vec<Event> {
    vec![
        Event::TextDelta { text: text.into() },
        Event::MessageStop {
            stop_reason: StopReason::EndTurn,
        },
    ]
}

fn read_file_tool() -> ToolDefinition {
    ToolDefinition {
        name: "read_file".into(),
        description: "Read a file".into(),
        input_schema: json!({ "type": "object" }),
    }
}

fn message_text(message: &Message) -> String {
    message
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Only the second tool result carries `NEWFILE`; the opening request and the first tool result
/// return no items, so the request without a memo and the next one with a memo are a clean
/// consecutive pair.
struct SecondCueRecall;

impl RecallDeps for SecondCueRecall {
    fn embed_one(&self, _text: &str) -> Option<Vec<f32>> {
        None
    }

    fn search_transcript(
        &self,
        _query_vec: Option<&[f32]>,
        query_text: &str,
        _k: usize,
    ) -> Vec<RecalledItem> {
        if !query_text.contains("NEWFILE") {
            return Vec::new();
        }
        vec![RecalledItem {
            id: "prefix-1".into(),
            text: "RECALLED ITEM 1.0".into(),
            source: RecallSource::Transcript,
            is_prompt: false,
            provenance: jack_dynmem::RecallProvenance::default(),
            links: Vec::new(),
        }]
    }

    fn recall_decisions(&self, _cues: &str, _k: usize) -> Vec<RecalledItem> {
        Vec::new()
    }
}

struct PerCallRunner {
    outputs: Vec<String>,
    next: Mutex<usize>,
}

#[async_trait::async_trait]
impl ToolRunner for PerCallRunner {
    async fn run(&self, _call_id: &str, _tool: &str, _input: &serde_json::Value) -> ToolOutput {
        let mut next = self.next.lock().unwrap();
        let index = (*next).min(self.outputs.len() - 1);
        *next += 1;
        ToolOutput {
            harness_authored: false,
            floor_refused: false,
            guard_refused: false,
            refusal: None,
            content: self.outputs[index].clone(),
            blocks: None,
            transcript: None,
            is_error: false,
            outcome: None,
        }
    }
}

fn serialized_messages(request: &jack_provider::Request) -> String {
    let body = jack_provider::encode_request("http://127.0.0.1:8789", request).body;
    let value: serde_json::Value = serde_json::from_str(&body).expect("encoded body is JSON");
    serde_json::to_string(value.get("messages").expect("body carries messages"))
        .expect("messages serialize")
}

#[tokio::test]
async fn a_mid_turn_recall_keeps_the_previous_request_prefix_byte_identical() {
    let mut stub = StubProvider::new(Quirks::VANILLA);
    stub = stub.with_script(tool_turn("c0"));
    stub = stub.with_script(tool_turn("c1"));
    let provider = SharedStub::new(stub.with_script(text_turn("the header check is the cause")));
    let agent = Agent::new(
        Box::new(provider.clone()),
        AgentConfig {
            model: "stub-model".into(),
            max_turns: Some(8),
            session_id: Some("sess-453-prefix".into()),
            context_window: Some(32_000),
            ..Default::default()
        },
    )
    .with_tools(
        vec![read_file_tool()],
        Box::new(PerCallRunner {
            outputs: vec![FIRST_RESULT.to_string(), SECOND_CUE.to_string()],
            next: Mutex::new(0),
        }),
    )
    .with_dynmem(Box::new(SecondCueRecall))
    .with_repeat_nudge(RepeatNudgeSettings { nudge: false })
    .with_poll_nudge(PollNudgeSettings {
        nudge: false,
        convert: false,
    });

    let result = agent.run(vec![user(REQUEST)]).await.unwrap();
    assert_eq!(result.outcome, TurnOutcome::EndTurn);

    let requests = provider.requests();
    let pair = requests
        .windows(2)
        .find(|pair| {
            pair[1]
                .messages
                .iter()
                .any(|message| message_text(message).contains("<mid-turn-recall>"))
        })
        .expect("a mid-turn recall block must land on a later request of the turn");
    assert!(
        !pair[0]
            .messages
            .iter()
            .any(|message| message_text(message).contains("<mid-turn-recall>")),
        "this pair must isolate the request where the recall block first appears"
    );

    let previous = serialized_messages(&pair[0]);
    let next = serialized_messages(&pair[1]);
    let previous_body = previous
        .strip_suffix(']')
        .expect("the serialized messages field is a JSON array");
    assert!(
        next.starts_with(previous_body),
        "the second request must preserve every byte of the previous request's serialized \
         messages; previous={previous} next={next}"
    );
}
