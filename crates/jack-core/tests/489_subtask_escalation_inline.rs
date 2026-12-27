//! #489 acceptance replay: a graph-subtask escalation must hand control back to the main agent
//! when the main agent's own last text announced it would finish the work inline.
//!
//! Live shape (0.2.4060): the audit subtask ended on its read budget, the main agent wrote "The
//! audit subagent hit its budget without a result; I'll finish the wiring myself and do the
//! merge-list audit inline." and 0.5 s later `jack-subtask-escalate` ended the turn with
//! `SubtaskExhausted`. The announced inline work was dropped.
//!
//! The harness is the #782 escalation world (pool armed, executor fails the row `Hard`, citing
//! steer spent, `ready == 0`), with the main model scripted to announce inline work on its first
//! answer and then keep working with tool calls. On main the run ends `SubtaskExhausted` with the
//! inline tool call unexecuted; with the fix the turn continues and the main agent's next `Read`
//! runs.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use jack_core::graph_workers::{GraphExecute, SubtaskRun};
use jack_core::planner::{Frontier, PlannerSettings, PlannerSplit};
use jack_core::testing::{SharedStub, StubProvider};
use jack_core::{Agent, AgentConfig, TurnOutcome};
use jack_graph::claims::Failure;
use jack_graph::{EdgeKind, GraphEvent, Journal, NodeKind, NodeState};
use jack_provider::{ContentBlock, Event, Message, Origin, Quirks, Role, StopReason};

const ASK: &str = "plan the lane wiring and audit the accepted-but-unmerged MR set";

/// The main agent's own announcement — the sentence #489 reports is dropped.
const INLINE_ANNOUNCEMENT: &str =
    "The audit subagent hit its budget without a result; I'll finish the wiring myself and do \
     the merge-list audit inline.";

const REASON: &str = "read budget: 41 read-only calls with no edit";

fn user(text: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text: text.into() }],
        is_meta: false,
        origin: Origin::Operator,
    }
}

fn tool_turn(id: &str, name: &str, input: serde_json::Value) -> Vec<Event> {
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

/// A turn that both says the main agent will finish inline and makes a tool call — the shape the
/// live session had: the sentence is the assistant text, then the agent keeps working.
fn announcing_tool_turn(id: &str, name: &str, input: serde_json::Value, text: &str) -> Vec<Event> {
    vec![
        Event::TextDelta { text: text.into() },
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

fn tool_definition(name: &str) -> jack_provider::ToolDefinition {
    jack_provider::ToolDefinition {
        name: name.into(),
        description: format!("the {name} tool"),
        input_schema: serde_json::json!({ "type": "object" }),
    }
}

/// Executes the main thread's own tool calls and counts them: the count is the evidence that the
/// main agent actually acted after the escalation instead of the turn ending on it.
struct CountingReadRunner(Arc<AtomicUsize>);

#[async_trait::async_trait]
impl jack_core::ToolRunner for CountingReadRunner {
    async fn run(
        &self,
        _call_id: &str,
        tool: &str,
        _input: &serde_json::Value,
    ) -> jack_core::ToolOutput {
        self.0.fetch_add(1, Ordering::SeqCst);
        jack_core::ToolOutput {
            harness_authored: false,
            floor_refused: false,
            guard_refused: false,
            refusal: None,
            content: format!("{tool}: gate 1 rejects a stale lock"),
            blocks: None,
            transcript: None,
            is_error: false,
            outcome: None,
        }
    }
}

struct AlwaysPlans;

impl AlwaysPlans {
    fn new() -> Arc<Self> {
        Arc::new(Self)
    }
}

impl PlannerSplit for AlwaysPlans {
    fn plan(&self, _graph: &jack_graph::Graph, _frontier: &Frontier) -> Option<String> {
        Some("work the remaining rows in declaration order".to_string())
    }
}

fn journal(dir: &std::path::Path) -> Journal {
    let journal = Journal::new(dir.join("489.graph.jsonl"));
    journal.stamp_arrival(1).expect("session start");
    journal
        .append(&GraphEvent::Node {
            id: "goal".to_string(),
            kind: NodeKind::Goal,
            ts: 1,
            fields: serde_json::json!({ "summary": "audit the accepted-but-unmerged MR set" }),
        })
        .expect("goal node");
    journal
        .append(&GraphEvent::Node {
            id: "audit".to_string(),
            kind: NodeKind::Subtask,
            ts: 1,
            fields: serde_json::json!({ "summary": "audit the accepted-but-unmerged MR set" }),
        })
        .expect("subtask node");
    journal
        .append(&GraphEvent::Edge {
            from: "goal".to_string(),
            to: "audit".to_string(),
            kind: EdgeKind::Spawns,
        })
        .expect("spawn edge");
    journal
        .append(&GraphEvent::State {
            id: "audit".to_string(),
            state: NodeState::Open,
            ts: 2,
        })
        .expect("open state");
    journal
}

fn scratch(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "jack-489-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// **#489 defect 1.** Escalation fires right after the main agent's inline announcement; the turn
/// must continue with the main agent's own tool calls rather than end `SubtaskExhausted`.
#[tokio::test]
async fn escalation_after_an_inline_announcement_continues_with_main_agent_work() {
    let saved: Vec<(String, Option<String>)> = ["JACK_GRAPH", "JACK_GRAPH_MAX_WORKERS"]
        .iter()
        .map(|key| (key.to_string(), std::env::var(key).ok()))
        .collect();
    std::env::set_var("JACK_GRAPH", "1");
    std::env::set_var("JACK_GRAPH_MAX_WORKERS", "4");

    let dir = scratch("inline");
    let mut stub = StubProvider::new(Quirks::VANILLA);
    // Turn 1: the main agent announces it will finish inline, and makes its first tool call.
    stub = stub.with_script(announcing_tool_turn(
        "inline-0",
        "Read",
        serde_json::json!({ "file_path": "/mr/list" }),
        INLINE_ANNOUNCEMENT,
    ));
    // Later turns: ordinary tool calls, so the turn can continue and then finish.
    for index in 1..12 {
        stub = stub.with_script(tool_turn(
            &format!("inline-{index}"),
            "Read",
            serde_json::json!({ "file_path": format!("/mr/{index}.md") }),
        ));
    }
    let provider = SharedStub::new(stub);

    let execute: GraphExecute = Arc::new(
        move |_id: &str,
              _brief: &str,
              _writes: Option<Vec<String>>,
              _iso: Option<jack_core::agents::Isolation>| {
            SubtaskRun::failed_with(REASON, Failure::Hard, 40)
        },
    );
    let executed = Arc::new(AtomicUsize::new(0));
    let agent = Agent::new(
        Box::new(provider.clone()),
        AgentConfig {
            model: "stub-model".into(),
            ..Default::default()
        },
    )
    .with_graph_journal(Some(journal(&dir)))
    .with_graph_workers(execute, dir.join("claims"))
    .with_tools(
        vec![tool_definition("Read")],
        Box::new(CountingReadRunner(executed.clone())),
    )
    .with_planner_settings(PlannerSettings { planner: true })
    .with_planner_split(Some(AlwaysPlans::new()))
    .with_planner_stall_window(Duration::ZERO);

    let run = agent
        .run_with(vec![user(ASK)], None)
        .await
        .expect("the run terminates");

    for (key, value) in saved {
        match value {
            Some(v) => std::env::set_var(&key, v),
            None => std::env::remove_var(&key),
        }
    }

    // The escalation still happened (the citing steer is on the wire) ...
    assert!(
        provider
            .requests()
            .iter()
            .any(|request| request.messages.iter().any(|m| m.is_meta
                && m.content.iter().any(|b| matches!(b, ContentBlock::Text { text } if text.contains("ended without completing"))))),
        "the escalation world really was reached: requests={}",
        provider.requests().len()
    );

    // ... but the turn did NOT end on it: the main agent kept working.
    assert_ne!(
        run.outcome,
        TurnOutcome::StopCondition(jack_core::StopCondition::SubtaskExhausted),
        "the escalation ended the turn right after the main agent announced inline work (#489 \
         defect 1): turns={} requests={} tool calls executed={}",
        run.turns,
        provider.requests().len(),
        executed.load(Ordering::SeqCst)
    );
    assert!(
        executed.load(Ordering::SeqCst) >= 2,
        "the main agent's own tool calls ran past the escalation: executed={}",
        executed.load(Ordering::SeqCst)
    );
}
