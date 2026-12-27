//! #774 acceptance replay: the operator's stall, reproduced against the real turn loop.
//!
//! Measured 2026-12-03 (session `pptp-fix`): for 2.5 hours the MAIN thread made 4 tool calls while
//! the graph planner re-injected `[planner] The task graph branched…` every 6-10 minutes. Each
//! injection told the working model to go and re-plan, so the step it was on was abandoned and
//! re-planned instead of finished. The run never ended with a result, because the planner kept
//! reaching the loop before the worker did.
//!
//! The shape replayed here is the operator's, at test speed: a graph whose frontier **keeps
//! branching** (two `running` subtasks, so `Frontier::branches` stays true), a stub planner that
//! answers every consultation with a plan, and a scripted model that wants to finish a concrete
//! step (a read) and then answer. Nothing here asserts on a whole prompt string: every claim is
//! read off a real seam — the request history the transport actually received, the observer's
//! event stream, and the `TurnOutcome` the loop chose.
//!
//! ## What each of the issue's three tests is anchored on
//!
//! 1. **The per-USER-TASK budget.** The count asserted is the number of `[planner] ` steers that
//!    actually reached the wire, taken from `StubProvider::requests` — the messages the model was
//!    really sent — not from a tally the harness keeps about itself. A budget that only bounded a
//!    counter would show here as an unbounded steer count.
//! 2. **No re-plan over an unfinished step.** A `ToolUse` with no matching `ToolResult` is a step
//!    in flight. Because a re-plan is a request to go and *plan*, the load-bearing assertion is a
//!    **placement** one: no `[planner] ` steer may sit between a tool call and its result in the
//!    transcript. A steer folded in mid-round is exactly the defect, and it is visible by index.
//! 3. **The stall check and its one status line.** The status line must reach
//!    `TurnObserver::notice` — the harness-voice channel — exactly once, and must NOT be in the
//!    transcript, because folded in as text it would be one more thing for the model to act on.
//!
//! The graph is armed through `with_graph_journal` on a real on-disk journal, and the planner
//! switch through `with_planner_settings`, so neither test depends on the operator's shell
//! (`JACK_GRAPH=0` in a lane must not flip these arms). Nothing sleeps: the loop is driven entirely
//! by the scripted provider.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use jack_core::planner::{Frontier, PlannerSettings, PlannerSplit};
use jack_core::testing::{SharedStub, StubProvider};
use jack_core::{Agent, AgentConfig, ToolOutput, ToolRunner, TurnObserver, TurnOutcome};
use jack_graph::{EdgeKind, GraphEvent, Journal, NodeKind, NodeState};
use jack_provider::{
    ContentBlock, Event, Message, Origin, Quirks, Role, StopReason, ToolDefinition,
};
use serde_json::{json, Value};

/// The operator's ask. Deliberately says nothing about planning, branching, or re-planning, so a
/// pass cannot come from the prompt naming the behaviour under test.
const ASK: &str = "read note 41394 and tell me what it says about the release gate";

/// The prefix `apply_planner_split` writes. Pinned here so the assertions read as "a steer landed",
/// and a rename in the loop shows up as a failure rather than as a silently-empty count.
const STEER: &str = "[planner] ";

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

/// How many steers the model was actually SENT, read off the requests the transport received.
///
/// This is the budget's real measure. Counting what the harness believes it did would let a
/// counter that never reached the wire pass, which is the shape #611 already had to fix once.
///
/// Counted as the MAXIMUM carried by any single request, not as a count of requests carrying one.
/// A steer is appended to the transcript and stays there, so every later request re-carries it and
/// a request count would report six steers where one was sent (measured). The max is the true
/// number of distinct steers that ever reached the wire.
fn steers_sent(provider: &SharedStub) -> usize {
    provider
        .requests()
        .iter()
        .map(|request| {
            request
                .messages
                .iter()
                .filter(|message| {
                    message.is_meta
                        && message.content.iter().any(
                            |block| matches!(block, ContentBlock::Text { text } if text.starts_with(STEER)),
                        )
                })
                .count()
        })
        .max()
        .unwrap_or(0)
}

/// Index of the last message that issued a tool call, and whether every call of that message was
/// answered by a `ToolResult` anywhere after it.
///
/// Used by the placement assertion: a steer at index `i` is "over an unfinished step" exactly when
/// the newest tool-issuing message before `i` still holds an unanswered call.
fn step_state_before(messages: &[Message], index: usize) -> Option<bool> {
    let newest = messages[..index].iter().rposition(|message| {
        message
            .content
            .iter()
            .any(|block| matches!(block, ContentBlock::ToolUse { .. }))
    })?;
    let answered: Vec<&str> = messages[newest + 1..]
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(|block| match block {
            ContentBlock::ToolResult { tool_use_id, .. } => Some(tool_use_id.as_str()),
            _ => None,
        })
        .collect();
    let open = messages[newest].content.iter().any(|block| match block {
        ContentBlock::ToolUse { id, .. } => !answered.contains(&id.as_str()),
        _ => false,
    });
    Some(open)
}

/// A planner that always answers. The gate is what decides whether it is *asked*, so "one steer
/// too many" can never be blamed on a careful planner declining.
struct AlwaysPlans {
    consulted: Mutex<u32>,
}

impl AlwaysPlans {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            consulted: Mutex::new(0),
        })
    }

    fn consulted(&self) -> u32 {
        *self.consulted.lock().unwrap()
    }
}

impl PlannerSplit for AlwaysPlans {
    fn plan(&self, _graph: &jack_graph::Graph, _frontier: &Frontier) -> Option<String> {
        *self.consulted.lock().unwrap() += 1;
        Some("prioritise the note read; the gate work can wait".to_string())
    }
}

/// Records the two harness-voice streams this acceptance reads: notices (the stall status line) and
/// planner inferences (the trigger the gate attributed, proof the seam was live).
#[derive(Default)]
struct Recorder {
    notices: Mutex<Vec<String>>,
    inferences: Mutex<Vec<(String, usize, usize)>>,
}

impl TurnObserver for Recorder {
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
    fn notice(&self, text: &str) {
        self.notices.lock().unwrap().push(text.to_string());
    }
    fn planner_inference(&self, trigger: &str, ready: usize, stalled: usize) {
        self.inferences
            .lock()
            .unwrap()
            .push((trigger.to_string(), ready, stalled));
    }
}

/// Serves the read. A leaf runner is enough: the point is that the step COMPLETES, so the loop must
/// be free to issue its next turn rather than being diverted into a re-plan.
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

/// A journal whose frontier **branches**: one goal with `ready` subtasks all `running`.
///
/// Two `running` subtasks is `Frontier::ready_total() == 2`, so `Frontier::branches()` stays true on
/// every evaluation — the chronic condition of the #774 session, where the graph never collapsed
/// back to a single frontier choice and so every turn looked like a reason to re-plan.
///
/// #581: the brief is recorded FIRST and the rows are stamped past it, because `Frontier::of` drops
/// every row untouched since the newest brief. A fixture stamped `ts: 1` / `ts: 2` described rows
/// from an *earlier* brief, and the session's own arrival then recorded a brief at "now" — so the
/// filter rightly read the frontier as empty and the replay never consulted the planner at all.
/// These are the CURRENT brief's rows, in flight (mirrors the same fix in `agent.rs`).
fn branching_journal(ready: usize, dir: &std::path::Path) -> Journal {
    let journal = Journal::new(dir.join("774.graph.jsonl"));
    const ARRIVAL: u64 = 10;
    const CREATED: u64 = 15;
    const TOUCHED: u64 = 20;
    journal
        .append(&GraphEvent::Brief { ts: ARRIVAL })
        .expect("arrival");
    let node = |id: &str, kind: NodeKind| GraphEvent::Node {
        id: id.to_string(),
        kind,
        ts: CREATED,
        fields: json!({ "summary": id }),
    };
    journal
        .append(&node("goal", NodeKind::Goal))
        .expect("goal node");
    for index in 0..ready {
        let id = format!("s{index}");
        journal
            .append(&node(&id, NodeKind::Subtask))
            .expect("subtask node");
        journal
            .append(&GraphEvent::Edge {
                from: "goal".to_string(),
                to: id.clone(),
                kind: EdgeKind::Spawns,
            })
            .expect("spawn edge");
        journal
            .append(&GraphEvent::State {
                id,
                state: NodeState::Running,
                ts: TOUCHED,
            })
            .expect("running state");
    }
    journal
}

fn scratch(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "jack-774-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// Build the armed agent every arm shares: real loop, scripted model, stub planner, real journal.
fn armed(provider: SharedStub, journal: Journal, split: Arc<AlwaysPlans>) -> Agent {
    Agent::new(
        Box::new(provider),
        AgentConfig {
            model: "stub-model".into(),
            ..Default::default()
        },
    )
    .with_tools(vec![tool_definition("Read")], Box::new(ReadRunner))
    .with_graph_journal(Some(journal))
    // ON explicitly: the switch is otherwise resolved from `JACK_GRAPH` at construction, and a lane
    // that exports `JACK_GRAPH=0` must not turn these arms into vacuous passes.
    .with_planner_settings(PlannerSettings { planner: true })
    .with_planner_split(Some(split))
}

/// A witness line on fd 2 (libtest captures the print macros for a passing test).
fn witness(line: &str) {
    use std::io::Write as _;
    use std::os::unix::io::FromRawFd as _;
    let mut fd2 = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(2) });
    let _ = fd2.write_all(format!("{line}\n").as_bytes());
}

/// **Test 1.** Repeated branch events stop injecting once the ask's re-plan budget is spent.
///
/// The graph branches on every evaluation, so the ONLY thing that can stop the eleventh steer is the
/// per-user-task budget. The model is scripted for far more turns than the budget plus one, so a
/// budget that never engaged shows up as a steer on every turn and the count assertion fails.
///
/// The load-bearing assertion is `steers <= REPLANS_PER_ASK` measured on
/// `StubProvider::requests()`. A false pass needs the provider to have been sent more requests than
/// it was scripted for — impossible here, since the script is longer than any bound under test — or
/// for `[planner] ` to have been folded somewhere other than a meta user message, which would also
/// fail the placement arm below.
#[tokio::test]
async fn repeated_branch_events_stop_injecting_after_the_budget() {
    let dir = scratch("budget");
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            // Turn 1 must be a TOOL round: the planner seam refuses at `turns == 0` by design, so
            // an `EndTurn` first frame would end the run before the seam was ever reached.
            .with_script(tool_turn(
                "r1",
                "Read",
                json!({ "file_path": "/notes/41394.md" }),
            ))
            .with_script(tool_turn(
                "r2",
                "Read",
                json!({ "file_path": "/notes/41395.md" }),
            ))
            .with_script(tool_turn(
                "r3",
                "Read",
                json!({ "file_path": "/notes/41396.md" }),
            ))
            .with_script(tool_turn(
                "r4",
                "Read",
                json!({ "file_path": "/notes/41397.md" }),
            ))
            .with_script(tool_turn(
                "r5",
                "Read",
                json!({ "file_path": "/notes/41398.md" }),
            ))
            .with_script(tool_turn(
                "r6",
                "Read",
                json!({ "file_path": "/notes/41399.md" }),
            ))
            .with_script(text_turn("note 41394 says the gate rejects a stale lock")),
    );
    let split = AlwaysPlans::new();
    let recorder = Recorder::default();
    let agent = armed(provider.clone(), branching_journal(2, &dir), split.clone());

    let run = agent
        .run_with(vec![user(ASK)], Some(&recorder))
        .await
        .expect("the run terminates");

    // (a) the main thread FINISHED its step and the task ENDED WITH A RESULT.
    assert_eq!(
        run.outcome,
        TurnOutcome::EndTurn,
        "the run must end on the model's own answer, not be diverted forever"
    );
    assert!(
        run.messages
            .last()
            .is_some_and(|message| message.role == Role::Assistant),
        "the transcript must end on the answer"
    );

    // (b) the budget held. Bound read from the shipped const's contract (2), asserted on the wire.
    let sent = steers_sent(&provider);
    assert!(
        sent > 0,
        "the seam must be live or the bound below is vacuous: requests={}",
        provider.requests().len()
    );
    assert!(
        sent <= 2,
        "at most two re-plans per user task (#774), got {sent} on requests {}",
        provider.requests().len()
    );

    // (c) the branch is what kept offering a re-plan — so the bound is what stopped it.
    let inferences = recorder.inferences.lock().unwrap().clone();
    assert!(
        inferences
            .iter()
            .all(|(trigger, ..)| trigger == "frontier_branch"),
        "every inference here is a branch re-plan, got {inferences:?}"
    );
    assert!(
        split.consulted() as usize >= sent,
        "a consultation that produced a steer is what charges the budget"
    );

    witness(&format!(
        "WITNESS #774 budget: steers={} outcome=end-turn turns={} answer=yes",
        sent, run.turns
    ));
    let _ = std::fs::remove_dir_all(&dir);
}

/// **Test 2.** An unfinished concrete step is not interrupted by a re-plan.
///
/// A `ToolUse` with no matching `ToolResult` is a step in flight. The assertion is on PLACEMENT in
/// the transcript: no `[planner] ` steer may sit between a tool call and the result that answers
/// it, so the model is never asked to re-plan instead of finishing the read it opened.
///
/// **Known limitation, measured.** This arm passes for a structural reason as much as for the
/// refusal: both injection sites sit at the top of the loop body, and by the time control reaches
/// them the round's results are already appended (`agent.rs`: the assistant turn is pushed, its
/// results follow in the SAME iteration, then `continue`). Instrumenting
/// `progress_ledger::step_in_flight` logs `false` on all ten calls of this replay, and removing the
/// refusal from `may_inject` leaves this test green. So the arm pins the SHAPE the operator sees
/// (no steer between a call and its result) but cannot prove the refusal is what produces it — the
/// direct unit tests in `progress_ledger::tests` do that. The refusal still earns its place: it is
/// what keeps the shape if a site ever moves below the result append.
///
/// It is not a duplicate of test 1: that one bounds the COUNT, this one bounds the PLACE.
#[tokio::test]
async fn an_unfinished_step_is_never_interrupted_by_a_replan() {
    let dir = scratch("placement");
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "r1",
                "Read",
                json!({ "file_path": "/notes/41394.md" }),
            ))
            .with_script(tool_turn(
                "r2",
                "Read",
                json!({ "file_path": "/notes/41395.md" }),
            ))
            .with_script(text_turn("41394 is about the stale-lock rejection")),
    );
    let split = AlwaysPlans::new();
    let recorder = Recorder::default();
    let agent = armed(provider.clone(), branching_journal(2, &dir), split.clone());

    let run = agent
        .run_with(vec![user(ASK)], Some(&recorder))
        .await
        .expect("the run terminates");
    assert_eq!(run.outcome, TurnOutcome::EndTurn);

    // The read the model opened was ANSWERED: one result per call id, in the transcript.
    let results: Vec<&str> = run
        .messages
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(|block| match block {
            ContentBlock::ToolResult { tool_use_id, .. } => Some(tool_use_id.as_str()),
            _ => None,
        })
        .collect();
    let calls: Vec<&str> = run
        .messages
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(|block| match block {
            ContentBlock::ToolUse { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        calls,
        ["r1", "r2"],
        "both scripted reads ran in order: {calls:?}"
    );
    assert_eq!(
        results,
        ["r1", "r2"],
        "every call was answered, so no step was left open: {results:?}"
    );

    // THE placement assertion: at every steer, the newest round before it is fully answered.
    let mut checked = 0;
    for (index, message) in run.messages.iter().enumerate() {
        let is_steer = message.is_meta
            && message.content.iter().any(
                |block| matches!(block, ContentBlock::Text { text } if text.starts_with(STEER)),
            );
        if !is_steer {
            continue;
        }
        checked += 1;
        assert_eq!(
            step_state_before(&run.messages, index),
            Some(false),
            "the re-plan at message {index} landed over an OPEN tool step; transcript: {:#?}",
            run.messages
        );
    }
    assert!(
        checked > 0,
        "no steer landed, so the placement arm proved nothing: {:?}",
        run.messages
    );

    witness(&format!(
        "WITNESS #774 placement: steers={checked} all_over_completed_round=true reads=2 answered=2"
    ));
    let _ = std::fs::remove_dir_all(&dir);
}

/// **Test 3.** The stall check fires and surfaces exactly one status line to the operator.
///
/// The line must ride `TurnObserver::notice` — the harness's own voice — and must NOT enter the
/// transcript, because folded in as text it would become one more instruction for the model.
///
/// It is asserted by its shape (`planner:` + both counts), which is the operator-visible contract
/// from the issue's "`planner: 3 re-plans, 12 subtasks`". A pass requires a notice that names BOTH
/// numbers, so a generic "stalled" notice cannot satisfy it.
#[tokio::test]
async fn the_stall_check_surfaces_one_status_line() {
    let dir = scratch("stall");
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "r1",
                "Read",
                json!({ "file_path": "/notes/41394.md" }),
            ))
            .with_script(tool_turn(
                "r2",
                "Read",
                json!({ "file_path": "/notes/41395.md" }),
            ))
            .with_script(text_turn("nothing moved in the graph")),
    );
    let split = AlwaysPlans::new();
    let recorder = Recorder::default();
    // The shipped window is ten minutes of wall clock and nothing here sleeps, so it could never
    // elapse. A zero window makes every completed round close one immediately, which is the same
    // latch with the rate taken out — the unit tests in `planner_budget` cover the arithmetic.
    let agent = armed(provider.clone(), branching_journal(2, &dir), split.clone())
        .with_planner_stall_window(Duration::ZERO);

    let run = agent
        .run_with(vec![user(ASK)], Some(&recorder))
        .await
        .expect("the run terminates");
    assert_eq!(run.outcome, TurnOutcome::EndTurn);

    let notices = recorder.notices.lock().unwrap().clone();
    let status: Vec<&String> = notices
        .iter()
        .filter(|text| text.starts_with("planner:"))
        .collect();
    assert_eq!(
        status.len(),
        1,
        "exactly one status line per stall, got {notices:?}"
    );
    let line = status[0];
    assert!(
        line.contains("re-plans") && line.contains("subtasks"),
        "the line must show both counts (re-plans and subtasks), got {line:?}"
    );

    // It is a notice, never transcript text.
    assert!(
        !run.messages
            .iter()
            .any(|message| message.content.iter().any(
                |block| matches!(block, ContentBlock::Text { text } if text.starts_with("planner:"))
            )),
        "the status line must not be folded into the transcript"
    );

    witness(&format!(
        "WITNESS #774 stall: status_line={line:?} notices={}",
        notices.len()
    ));
    let _ = std::fs::remove_dir_all(&dir);
}
