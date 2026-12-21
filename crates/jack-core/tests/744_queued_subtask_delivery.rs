//! #744 RED: a queued operator message must reach the lead **while** the lead is blocked on a
//! graph pool round, not after the round has drained.
//!
//! Operator session 0.2.4859 (pid 600228), 2026-12-21. The lead's last tool call was 14:41:49Z, the
//! graph planner then ran 9 subtasks, and the operator queued a question at 14:42:54Z. The notice
//! said "the model sees it at the next tool call", but the lead makes no tool call until the whole
//! pool round finishes, so the question sat for 15+ minutes.
//!
//! The defect is structural: `run_graph_pool` (`agent.rs`) blocks the turn loop for the entire
//! round — one `Pool::run` over the whole frontier — and `peek_queued_prompts` sits *after* it. A
//! prompt queued during the wait therefore cannot be surfaced until the wait is over.
//!
//! ## What this test asserts, and on what ground truth
//!
//! The graph is a 2-subtask round of readers (declared `write_set: []`), so `safe_round` puts both
//! in ONE round and `Pool::run` blocks the loop across both of them — the #744 shape, at test speed.
//!
//! Each subtask's executor queues the operator's question from the pool's own thread (so nothing in
//! the harness has to be idle to do it) and then waits, with a deadline, for the **provider to
//! receive a request carrying that text** — read off `SharedStub::requests()`, the record of what
//! the transport really got, not a tally the harness keeps about itself.
//!
//! * Before the fix the loop cannot issue any model call while the round blocks, so the deadline
//!   expires and the subtask records that it finished without the lead ever being asked. `released`
//!   is 0 and the assertion below fails.
//! * After the fix the wait yields as soon as a queued prompt is pending, the lead is asked while
//!   both subtasks are still running, and each subtask sees the request before it returns.
//!
//! Nothing sleeps to paper over a race: the executor's wait is bounded, so a still-blocked wait
//! fails the assertion instead of hanging the suite.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use jack_core::graph_workers::{GraphExecute, SubtaskRun};
use jack_core::planner::PlannerSettings;
use jack_core::testing::{SharedStub, StubProvider};
use jack_core::{
    Agent, AgentConfig, PromptQueue, QueuedPrompt, ToolOutput, ToolRunner, TurnOutcome,
};
use jack_graph::{EdgeKind, GraphEvent, Journal, NodeKind, NodeState};
use jack_provider::{ContentBlock, Event, Message, Quirks, Role, StopReason, ToolDefinition};
use serde_json::{json, Value};

/// The operator's opening ask. Says nothing about subtasks or queues, so a pass cannot come from
/// the prompt naming the behaviour under test.
const ASK: &str = "audit the release gate notes and tell me what they say";

/// The question the operator types while the pool is busy. The whole point is that the lead is
/// asked this mid-round.
const QUEUED_TEXT: &str = "what did the gate say about the stale lock?";

/// How long a subtask waits for the lead to be asked before it gives up and reports that it was
/// not. Long enough that a correct fix always wins the race, short enough that the RED run is
/// quick.
const LEAD_WAIT: Duration = Duration::from_secs(8);

fn user(text: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text: text.into() }],
        is_meta: false,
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

/// How many requests the transport really received that put `needle` in front of the model.
///
/// Read off `StubProvider::requests` — the provider's own record — rather than off a counter the
/// harness keeps about its own intent, so a delivery the wire never saw cannot satisfy the arm.
fn lead_requests_carrying(provider: &SharedStub, needle: &str) -> usize {
    provider
        .requests()
        .iter()
        .filter(|request| {
            request.messages.iter().any(|message| {
                message.content.iter().any(
                    |block| matches!(block, ContentBlock::Text { text } if text.contains(needle)),
                )
            })
        })
        .count()
}

/// Serves the lead's own reads so the loop can keep taking turns after the wake.
struct ReadRunner;

#[async_trait]
impl ToolRunner for ReadRunner {
    async fn run(&self, _call_id: &str, tool: &str, input: &Value) -> ToolOutput {
        let path = input
            .get("file_path")
            .and_then(Value::as_str)
            .unwrap_or("<no path>");
        ToolOutput {
            harness_authored: false,
            content: format!("{tool} {path}: the gate rejects any archive with a stale lock"),
            blocks: None,
            transcript: None,
            is_error: false,
            outcome: None,
        }
    }
}

/// A graph with two ready **readers**, so `safe_round` puts both in ONE round and the pool's single
/// `run` call blocks the loop across both — the shape of the #744 session where nine subtasks ran
/// inside one wait.
///
/// The timestamps follow the #581 rule: the brief is recorded first and the rows are stamped past
/// it, because `Frontier::of` / `stale_filtered` drop every row untouched since the newest brief.
fn two_reader_journal(dir: &std::path::Path) -> Journal {
    let journal = Journal::new(dir.join("744.graph.jsonl"));
    const ARRIVAL: u64 = 10;
    const CREATED: u64 = 15;
    const TOUCHED: u64 = 20;
    journal
        .append(&GraphEvent::Brief { ts: ARRIVAL })
        .expect("arrival");
    journal
        .append(&GraphEvent::Node {
            id: "goal".to_string(),
            kind: NodeKind::Goal,
            ts: CREATED,
            fields: json!({ "summary": "audit the release gate" }),
        })
        .expect("goal node");
    for id in ["s0", "s1"] {
        journal
            .append(&GraphEvent::Node {
                id: id.to_string(),
                kind: NodeKind::Subtask,
                ts: CREATED,
                // An empty write set is a positive claim that the subtask writes nothing, which is
                // what makes it a READER and lets both rows share the round.
                fields: json!({ "summary": format!("gate note {id}"), "write_set": [] }),
            })
            .expect("subtask node");
        journal
            .append(&GraphEvent::Edge {
                from: "goal".to_string(),
                to: id.to_string(),
                kind: EdgeKind::Spawns,
            })
            .expect("spawn edge");
        journal
            .append(&GraphEvent::State {
                id: id.to_string(),
                state: NodeState::Open,
                ts: TOUCHED,
            })
            .expect("open state");
    }
    journal
}

fn scratch(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "jack-744-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// A witness line on fd 2 (libtest captures the print macros for a passing test).
fn witness(line: &str) {
    use std::io::Write as _;
    use std::os::unix::io::FromRawFd as _;
    let mut fd2 = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(2) });
    let _ = fd2.write_all(format!("{line}\n").as_bytes());
}

/// `pool_workers()` asks the graph switch, which reads the process environment, and these are the
/// only two variables that decide whether a pool can run at all. A lane that exports `JACK_GRAPH=0`
/// must not turn this arm into a vacuous pass.
fn arm_env() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        std::env::set_var("JACK_GRAPH", "1");
        std::env::set_var("JACK_GRAPH_MAX_WORKERS", "2");
    });
}

/// **#744.** A queued operator message is put to the lead while the lead is blocked on a subtask
/// round, and the subtasks are still running when that happens.
#[tokio::test]
async fn a_queued_operator_message_reaches_the_lead_while_the_pool_round_is_blocked() {
    arm_env();

    let dir = scratch("wake");
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "r1",
                "Read",
                json!({ "file_path": "/notes/gate.md" }),
            ))
            .with_script(tool_turn(
                "r2",
                "Read",
                json!({ "file_path": "/notes/lock.md" }),
            ))
            .with_script(tool_turn(
                "r3",
                "Read",
                json!({ "file_path": "/notes/roll.md" }),
            ))
            .with_script(text_turn("the gate rejects any archive with a stale lock")),
    );

    let queue = PromptQueue::new();
    let executions = Arc::new(AtomicUsize::new(0));
    let released = Arc::new(AtomicUsize::new(0));
    let waited = Arc::new(AtomicUsize::new(0));

    let execute: GraphExecute = {
        let provider = provider.clone();
        let queue = queue.clone();
        let executions = executions.clone();
        let released = released.clone();
        let waited = waited.clone();
        Arc::new(
            move |id: &str,
                  _brief: &str,
                  _writes: Option<Vec<String>>,
                  _iso: Option<jack_core::agents::Isolation>| {
                let nth = executions.fetch_add(1, Ordering::SeqCst);
                // The operator asks the question while the pool is busy. Queued from the pool's
                // own thread, which is where the operator's question comes from in the live
                // session: a REPL that is not blocked by anything the pool holds.
                if nth == 0 {
                    queue.enqueue(QueuedPrompt::operator(QUEUED_TEXT));
                }
                // Wait for the LEAD to be asked — a request the transport really received that
                // carries the operator's text. Nothing the harness believes about itself counts.
                let start = Instant::now();
                let deadline = start + LEAD_WAIT;
                let mut asked = false;
                while Instant::now() < deadline {
                    if lead_requests_carrying(&provider, QUEUED_TEXT) > 0 {
                        asked = true;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                waited.fetch_add(start.elapsed().as_millis() as usize, Ordering::SeqCst);
                if asked {
                    released.fetch_add(1, Ordering::SeqCst);
                }
                SubtaskRun::done(
                    format!("{id}: finished; the lead was asked while this ran: {asked}"),
                    10,
                )
            },
        )
    };

    let agent = Agent::new(
        Box::new(provider.clone()),
        AgentConfig {
            model: "stub-model".into(),
            ..Default::default()
        },
    )
    .with_queued_prompts(queue.clone())
    .with_graph_journal(Some(two_reader_journal(&dir)))
    .with_graph_workers(execute, dir.join("claims"))
    .with_tools(vec![tool_definition("Read")], Box::new(ReadRunner))
    // ON explicitly: the switch is otherwise resolved from `JACK_GRAPH` at construction.
    .with_planner_settings(PlannerSettings { planner: true });

    let started = Instant::now();
    let run = agent
        .run_with(vec![user(ASK)], None)
        .await
        .expect("the run terminates");
    let elapsed = started.elapsed();

    assert_eq!(
        run.outcome,
        TurnOutcome::EndTurn,
        "the run must end on the lead's own answer: turns={}",
        run.turns
    );

    let execs = executions.load(Ordering::SeqCst);
    assert_eq!(
        execs, 2,
        "both reader subtasks must run in the one round under test, got {execs}"
    );

    // THE assertion: every subtask of the round saw the lead asked while it was still running.
    let rel = released.load(Ordering::SeqCst);
    let waited_ms = waited.load(Ordering::SeqCst);
    assert_eq!(
        rel,
        execs,
        "#744: a queued operator message must reach the lead while the pool round blocks it. \
         {rel} of {execs} subtasks were still running when the lead was asked \
         (each waited {waited_ms} ms, {execs} ms of it in the blocked wait); \
         requests the transport received: {}; run took {elapsed:?}",
        provider.requests().len()
    );

    // And the message really is on the wire — the lead was asked the operator's question.
    assert!(
        lead_requests_carrying(&provider, QUEUED_TEXT) > 0,
        "the operator's queued text must reach the model: requests={}",
        provider.requests().len()
    );

    witness(&format!(
        "WITNESS #744 wake: subtasks={execs} woken_while_running={rel} waited_ms={waited_ms} \
         requests={} elapsed_ms={} outcome=end-turn",
        provider.requests().len(),
        elapsed.as_millis()
    ));

    let _ = std::fs::remove_dir_all(&dir);
}
