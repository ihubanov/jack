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

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use jack_core::graph_workers::{GraphExecute, SubtaskRun};
use jack_core::planner::PlannerSettings;
use jack_core::testing::{SharedStub, StubProvider};
use jack_core::{
    Agent, AgentConfig, PromptQueue, QueuedPrompt, ToolOutput, ToolRunner, TurnObserver,
    TurnOutcome,
};
use jack_graph::{EdgeKind, GraphEvent, Journal, NodeKind, NodeState};
use jack_provider::{
    ContentBlock, Event, Message, Origin, Quirks, Role, StopReason, ToolDefinition,
};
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
            floor_refused: false,
            guard_refused: false,
            refusal: None,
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

/// Records the pool-wait bracket, in arrival order.
///
/// A list rather than two counters so the test can tell a bracket apart from a bare arm: an arm
/// that is never cleared leaves the renderer's "waiting on N subtasks" row up for good.
struct PoolWaitObserver(std::sync::Mutex<Vec<String>>);

impl TurnObserver for PoolWaitObserver {
    fn text_delta(&self, _text: &str) {}
    fn text_done(&self) {}
    fn tool_call(&self, _call_id: &str, _name: &str, _input: &Value) {}
    fn tool_result(
        &self,
        _call_id: &str,
        _content: &Value,
        _outcome: Option<&Value>,
        _is_error: bool,
    ) {
    }
    fn pool_wait_started(&self, subtasks: usize) {
        self.0.lock().unwrap().push(format!("started:{subtasks}"));
    }
    fn pool_wait_cleared(&self) {
        self.0.lock().unwrap().push("cleared".to_string());
    }
}

impl PoolWaitObserver {
    fn events(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

/// `two_reader_journal` generalised to any number of reader subtasks, so a round can have rows left
/// over after its width is filled.
fn readers_journal(dir: &std::path::Path, ids: &[&str]) -> Journal {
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
    for id in ids {
        journal
            .append(&GraphEvent::Node {
                id: (*id).to_string(),
                kind: NodeKind::Subtask,
                ts: CREATED,
                fields: json!({ "summary": format!("gate note {id}"), "write_set": [] }),
            })
            .expect("subtask node");
        journal
            .append(&GraphEvent::Edge {
                from: "goal".to_string(),
                to: (*id).to_string(),
                kind: EdgeKind::Spawns,
            })
            .expect("spawn edge");
        journal
            .append(&GraphEvent::State {
                id: (*id).to_string(),
                state: NodeState::Open,
                ts: TOUCHED,
            })
            .expect("open state");
    }
    journal
}

/// **#744 finding 1.** A run that ends while its pool round is still in flight still accounts for
/// that round and still clears the pool-wait row it armed.
///
/// The shape: a two-reader round runs on its own thread; the first subtask queues the operator
/// question, the wait yields, the lead answers `EndTurn` and `run_with` returns — while both
/// subtasks are still inside their bounded wait. The round then ends with nobody left to collect
/// its report, unless the teardown collects it.
///
/// Two facts are asserted, both off ground the code cannot fake:
///
/// * `worker_runs` (read off `Agent::graph_counts`, the same counter the terminal frame reports)
///   equals the number of subtasks the executor closure really ran — so the round was accounted;
/// * the observer saw a `pool_wait_started` and a `pool_wait_cleared` after it — so the wait row is
///   not left standing when the run ended through a path other than the pool site's own clear.
///
/// Before the fix both fail: the report is dropped with the handle and the clear only runs on the
/// normal exit of the pool block.
#[tokio::test]
async fn a_run_that_ends_mid_round_still_accounts_for_the_round_and_clears_the_wait() {
    arm_env();

    /// How long a subtask stays in flight. Long enough that the lead's one stub model call wins the
    /// race and the run really does end mid-round; short enough to keep the suite quick.
    const SUBTASK_HOLD: Duration = Duration::from_millis(700);

    let dir = scratch("account");
    // Three scripts for one ending, for the same reason as the join row below: the run reaches its
    // `EndTurn` exit while the round is still in flight, that exit folds the round (#1007) and spends
    // a further model call before it may return. Without the third the stub runs dry and the run ends
    // on a transport failure instead of on a reply, which is what this asserts.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(text_turn("the gate rejects stale locks"))
            .with_script(text_turn("both notes say the same"))
            .with_script(text_turn("that is what the notes say")),
    );

    let queue = PromptQueue::new();
    let executions = Arc::new(AtomicUsize::new(0));

    let execute: GraphExecute = {
        let queue = queue.clone();
        let executions = executions.clone();
        Arc::new(
            move |id: &str,
                  _brief: &str,
                  _writes: Option<Vec<String>>,
                  _iso: Option<jack_core::agents::Isolation>| {
                let nth = executions.fetch_add(1, Ordering::SeqCst);
                if nth == 0 {
                    queue.enqueue(QueuedPrompt::operator(QUEUED_TEXT));
                }
                std::thread::sleep(SUBTASK_HOLD);
                SubtaskRun::done(format!("{id}: held {SUBTASK_HOLD:?} then reported"), 10)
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
    .with_graph_journal(Some(readers_journal(&dir, &["s0", "s1"])))
    .with_graph_workers(execute, dir.join("claims"))
    // Needs no tools: the round runs at the top of the first iteration, the wait yields, and the
    // lead's own answer ends the run.
    .with_planner_settings(PlannerSettings { planner: true });

    let observer = PoolWaitObserver(std::sync::Mutex::new(Vec::new()));
    let run = agent
        .run_with(vec![user(ASK)], Some(&observer))
        .await
        .expect("the run terminates");
    assert_eq!(
        run.outcome,
        TurnOutcome::EndTurn,
        "the lead's own answer ends the run"
    );

    // THE assertions: the round is accounted for even though the run ended mid-round, and the wait
    // row it armed was cleared on the way out.
    let execs = executions.load(Ordering::SeqCst);
    let (_, worker_runs, max_width, _) = agent.graph_counts();
    let events = observer.events();

    assert!(
        execs > 0,
        "the round must have started executing before the run ended: {execs} subtasks ran"
    );
    assert_eq!(
        worker_runs as usize, execs,
        "#744 finding 1: a round that ends with the run must still be tallied — the executor ran \
         {execs} subtasks but `graph_counts` reports worker_runs={worker_runs} (max_width={max_width})"
    );
    assert!(
        max_width >= 1,
        "the pool's measured width must survive the teardown, got {max_width}"
    );
    assert!(
        events.iter().any(|event| event.starts_with("started:")),
        "the pool wait must have been armed: {events:?}"
    );
    assert!(
        events.iter().any(|event| event == "cleared"),
        "#744 finding 1: the armed pool-wait row must be cleared on the run's exit path, \
         observed: {events:?}"
    );

    witness(&format!(
        "WITNESS #744 finding-1 account: subtasks={execs} worker_runs={worker_runs} \
         max_width={max_width} events={events:?}"
    ));

    let _ = std::fs::remove_dir_all(&dir);
}

/// **#744 finding 2.** The round's thread is not orphaned when the run ends: it is cancelled and
/// joined, and a row it has not claimed yet is never claimed afterwards.
///
/// A three-reader round at width two leaves one row unclaimed while the first two execute. The run
/// ends mid-round (same yield shape as the finding above), and the test then asserts:
///
/// * no executor is still running when `run_with` returns (the thread was joined, not detached);
/// * no row is claimed after the run returned — observed for a bounded window afterwards, long
///   enough for a detached round to have picked the remaining row up and run it.
///
/// Before the fix the round's thread is detached: executors are still in flight at the return and
/// the third row is claimed and run afterwards.
#[tokio::test]
async fn a_run_that_ends_mid_round_joins_the_thread_and_claims_no_further_row() {
    arm_env();

    const SUBTASK_HOLD: Duration = Duration::from_millis(350);

    let dir = scratch("join");
    // THREE scripts for one ending: the third row here is left open when the lead's reply arrives, so
    // the `EndTurn` exit (#1007) folds a round over it and spends a further model call before the run
    // may really end. Two would be the fold's continuation and its answer; the third is slack, so a
    // missing script cannot be mistaken for the count under test (a stub that runs dry ends the run
    // on a transport failure, not on a reply).
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(text_turn("the gate rejects stale locks"))
            .with_script(text_turn("the third gate note says the same"))
            .with_script(text_turn("that is what the notes say")),
    );

    let queue = PromptQueue::new();
    let executions = Arc::new(AtomicUsize::new(0));
    let in_flight = Arc::new(AtomicUsize::new(0));
    let run_returned = Arc::new(AtomicBool::new(false));
    let claims_after_return = Arc::new(AtomicUsize::new(0));

    let execute: GraphExecute = {
        let queue = queue.clone();
        let executions = executions.clone();
        let in_flight = in_flight.clone();
        let run_returned = run_returned.clone();
        let claims_after_return = claims_after_return.clone();
        Arc::new(
            move |id: &str,
                  _brief: &str,
                  _writes: Option<Vec<String>>,
                  _iso: Option<jack_core::agents::Isolation>| {
                // Entering the executor is the observable proof that the row was CLAIMED: the pool
                // claims (CAS) before it executes.
                if run_returned.load(Ordering::SeqCst) {
                    claims_after_return.fetch_add(1, Ordering::SeqCst);
                }
                in_flight.fetch_add(1, Ordering::SeqCst);
                let nth = executions.fetch_add(1, Ordering::SeqCst);
                if nth == 0 {
                    queue.enqueue(QueuedPrompt::operator(QUEUED_TEXT));
                }
                std::thread::sleep(SUBTASK_HOLD);
                in_flight.fetch_sub(1, Ordering::SeqCst);
                SubtaskRun::done(format!("{id}: held {SUBTASK_HOLD:?} then reported"), 10)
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
    .with_graph_journal(Some(readers_journal(&dir, &["s0", "s1", "s2"])))
    .with_graph_workers(execute, dir.join("claims"))
    .with_planner_settings(PlannerSettings { planner: true });

    let run = agent
        .run_with(vec![user(ASK)], None)
        .await
        .expect("the run terminates");
    assert_eq!(
        run.outcome,
        TurnOutcome::EndTurn,
        "the lead's own answer ends the run"
    );

    // Ground truth at the instant the run returned: no executor is still in flight, because the
    // teardown joined the round's thread (and the pool's own workers) before returning.
    let in_flight_at_return = in_flight.load(Ordering::SeqCst);
    run_returned.store(true, Ordering::SeqCst);

    // Give a detached round all the room it would need to pick up the row it had not claimed yet.
    let settle = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < settle && in_flight.load(Ordering::SeqCst) > 0 {
        std::thread::sleep(Duration::from_millis(20));
    }
    // The window above can end while a detached worker is still sleeping between rows; a second
    // bounded wait covers the gap between one row's report and the next claim.
    if claims_after_return.load(Ordering::SeqCst) == 0 {
        let extra = Instant::now() + Duration::from_millis(600);
        while Instant::now() < extra && claims_after_return.load(Ordering::SeqCst) == 0 {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    let execs = executions.load(Ordering::SeqCst);
    let after = claims_after_return.load(Ordering::SeqCst);

    assert_eq!(
        in_flight_at_return, 0,
        "#744 finding 2: the round's thread must be joined by the time `run_with` returns — \
         {in_flight_at_return} subtask executor(s) were still running"
    );
    assert_eq!(
        after, 0,
        "#744 finding 2: a cancelled round must claim no further row — {after} subtask(s) were \
         claimed and executed after the run returned (total executions={execs}, rows=3, width=2)"
    );
    // THREE is now right, and only three: the round the run yielded on claims s0 and s1, the run
    // reaches its `EndTurn` exit, and that exit's own round claims s2 — before the return, which is
    // the point of #1007. The `after` assert above still says nothing is claimed once it returned, so
    // the bound is "each of the three rows at most once, none of them late"; a fourth execution would
    // be a row run twice.
    assert!(
        (1..=3).contains(&execs),
        "only the rows of the plan may run, and only before the run ends; got {execs} executions \
         over its 3 rows"
    );

    witness(&format!(
        "WITNESS #744 finding-2 join: executions={execs} in_flight_at_return={in_flight_at_return} \
         claims_after_return={after}"
    ));

    let _ = std::fs::remove_dir_all(&dir);
}
