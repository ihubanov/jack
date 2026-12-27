//! #431: a live teammate's clock must not rewrite the request's system prefix.
//!
//! Measured from the live debug logs (`request block-hash` lines paired with the `model-call`
//! line they belong to): `sec_teammates` was the first block to move in **136 of 257**
//! consecutive-call pairs, and in **101 of 117** of those no child had done anything at all —
//! the `elapsed_secs` clock the block renders into the **system** prompt had ticked.
//!
//! The provider's prompt cache matches a byte prefix of the serialized request, so a clock in
//! the system prompt means the whole prefix is re-created on every model call of a turn that has
//! a live child. This test drives a real two-call turn with one registered child that does
//! nothing, waits long enough that the clock would tick between the calls, and asserts the
//! system prompt the two calls carry is byte-identical.

use std::time::{Duration, Instant};

use jack_core::testing::{SharedStub, StubProvider};
use jack_core::{Agent, AgentConfig, TaskEntry, TaskStatus, ToolOutput, ToolRunner, TurnOutcome};
use jack_provider::{
    ContentBlock, Event, Message, Origin, Quirks, Role, StopReason, ToolDefinition,
};

const ASK: &str = "the archive gate rejects our bundle; work out why";
const SYSTEM_PROMPT: &str = "You are a careful engineer. Read before you claim.";

/// Long enough that `elapsed_secs` MUST differ between the two requests of the turn: any gap
/// over one second guarantees the integer seconds changed, so the pre-fix clocked block renders
/// a different string on the second call.
const TOOL_DELAY: Duration = Duration::from_millis(1_100);

fn user(text: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text: text.into() }],
        is_meta: false,
        origin: Origin::Operator,
    }
}

/// Every text block of a request's messages, joined — where the tail-carried roster must appear
/// now that it is no longer a system section (#431).
fn request_text(request: &jack_provider::Request) -> String {
    request
        .messages
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn read_file_tool() -> ToolDefinition {
    ToolDefinition {
        name: "read_file".into(),
        description: "Read a file".into(),
        input_schema: serde_json::json!({ "type": "object" }),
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

/// A runner that takes a real second before answering, so the turn's two model calls straddle a
/// wall-clock second boundary — exactly the tick the pre-fix block rendered.
struct SlowRunner;

#[async_trait::async_trait]
impl ToolRunner for SlowRunner {
    async fn run(&self, _call_id: &str, _tool: &str, _input: &serde_json::Value) -> ToolOutput {
        // A blocking sleep, not `tokio::time`: this must not depend on the `time` feature, and the
        // turn is single-threaded here so pausing the runtime is exactly the wall-clock pause the
        // pre-fix clock would have seen.
        std::thread::sleep(TOOL_DELAY);
        ToolOutput {
            harness_authored: false,
            floor_refused: false,
            guard_refused: false,
            refusal: None,
            content: "the header check rejects the bundle".into(),
            blocks: None,
            transcript: None,
            is_error: false,
            outcome: None,
        }
    }
}

#[tokio::test]
async fn a_live_teammate_clock_does_not_rewrite_the_system_prompt_between_calls() {
    let mut stub = StubProvider::new(Quirks::VANILLA);
    stub = stub.with_script(tool_turn("c0"));
    stub = stub.with_script(text_turn("done"));
    let provider = SharedStub::new(stub);

    let agent = Agent::new(
        Box::new(provider.clone()),
        AgentConfig {
            model: "stub-model".into(),
            max_turns: Some(8),
            session_id: Some("sess-431-teammates".into()),
            system: Some(SYSTEM_PROMPT.into()),
            ..Default::default()
        },
    )
    .with_tools(vec![read_file_tool()], Box::new(SlowRunner));

    // One live child that does NOTHING for the length of the turn: the only thing about it that
    // moves is the clock. `started_at` is set so the block renders an elapsed time at all.
    agent.tasks().register(TaskEntry {
        id: "child-431".into(),
        brief: "watch the archive gate".into(),
        description: Some("gate-watcher".into()),
        agent_type: Some("Explore".into()),
        background: true,
        status: TaskStatus::Running,
        started_at: Some(Instant::now()),
        last_activity_at: Some(Instant::now()),
        activity: "reading the gate".into(),
        input_tokens: 0,
        output_tokens: 0,
    });

    let result = agent
        .run(vec![user(ASK)])
        .await
        .expect("the turn completes");
    assert_eq!(result.outcome, TurnOutcome::EndTurn);

    let requests = provider.requests();
    assert!(
        requests.len() >= 2,
        "the turn must make at least two model calls; got {}",
        requests.len()
    );
    let first = requests[0].system.clone().unwrap_or_default();
    let second = requests[1].system.clone().unwrap_or_default();
    // #431: the roster is no longer a system section — it rides the per-call tail — so the system
    // prompt must not carry it at all, and the block must be present in the request as a tail row.
    assert!(
        !first.contains("<teammates>"),
        "the roster must NOT be rendered into the system prompt any more: {first}"
    );
    assert!(
        request_text(&requests[0]).contains("<teammates>"),
        "the roster must still reach the model, on the request tail"
    );
    assert_eq!(
        first, second,
        "two model calls of one turn must carry a byte-identical system prompt — a live child's \
         elapsed clock must not rewrite the cached prefix (#431)"
    );
}
