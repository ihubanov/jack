//! #782 acceptance replay: a subtask whose tool keeps failing, from `Exhausted` to a clean stop.
//!
//! #782 is the root-cause half of the #774 stall, and its acceptance is deliberately narrow:
//!
//! > a replay test where a subtask's tool keeps failing. Expect exactly one re-plan that cites the
//! > failure, then a clean failure report to the user within N steps, and no steer or stall latch
//! > after that.
//!
//! ## Why this is a new file and not a fourth arm in `774_planner_replan_replay.rs`
//!
//! The #774 file exercises the **branch** arm: a frontier that keeps branching, driven by a stub
//! planner. This one exercises the **escalation ladder**, which needs a different world — the worker
//! pool armed, an executor that fails, and a graph that goes to `ready=0` with a row `Exhausted`.
//! Those two worlds collide: an armed pool dispatches rows on every iteration, so the branch arm's
//! "the model's own answer ends the run" no longer holds and its counts move. Adding it there would
//! have meant re-baselining three green tests to prove a fourth thing; separately, each file's claims
//! stay readable.
//!
//! ## What each acceptance clause is anchored on
//!
//! 1. **Exactly one citing re-plan.** Counted off `StubProvider::requests()` — the messages the model
//!    was really sent — not off a tally the harness keeps about itself. The max carried by any single
//!    request is the number of distinct steers that reached the wire, because a steer stays in the
//!    transcript and every later request re-carries it.
//! 2. **The re-plan CITES the failure.** The steer must name the failing row *and the reason the
//!    executor gave*. A steer that merely says "something failed" would satisfy a count and not the
//!    issue, so the reason string is asserted in the wire text.
//! 3. **A clean failure report, and the main agent keeps control.** The report must reach
//!    `TurnObserver::notice` — the harness's voice — and must NOT be folded into the transcript,
//!    because folded in as text it is one more thing for the model to act on. Since #489 the
//!    escalation does not end the turn: it reports once and hands control back, so the run ends on
//!    the main agent's own `EndTurn` (the scripted final text turn), not on the escalation.
//! 4. **No steer and no stall latch after that.** Both injection sites sit above the ladder, so this
//!    is asserted as a second count read after the run: the count must not have moved since the
//!    citing steer, and the last thing said about the graph must be the report.
//!
//! ## The row is failed by the POOL, not by hand
//!
//! The subtask starts `Open` and ready, and the armed executor fails it `Hard` when the pool claims
//! it — which is the shipped path from a tool error to `Exhausted` (`failure_for(is_error)` →
//! `Failure::Hard` → `retry_state_for` → `NodeState::Exhausted`, jack-graph/src/claims.rs:411). The
//! row is never handed out again, so from that point the frontier is `ready=0` with one failed row:
//! exactly the stall shape the issue describes, reached without the test writing a state by hand.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jack_core::graph_workers::{GraphExecute, SubtaskRun};
use jack_core::planner::{Frontier, PlannerSettings, PlannerSplit};
use jack_core::testing::{SharedStub, StubProvider};
use jack_core::{Agent, AgentConfig, TurnObserver, TurnOutcome};
use jack_graph::claims::Failure;
use jack_graph::{EdgeKind, GraphEvent, Journal, NodeKind, NodeState};
use jack_provider::{ContentBlock, Event, Message, Origin, Quirks, Role, StopReason};

/// The operator's ask. Says nothing about planning or failures, so a pass cannot come from the
/// prompt naming the behaviour under test.
const ASK: &str = "list the release gates and summarise each one";

/// The text that identifies the CITING steer. The exhausted arm builds it as
/// `"{n} graph subtask(s) ended without completing: … Re-plan: …"` (`agent.rs:5260`) and — unlike
/// the branch steer — it carries **no `[planner] ` prefix**, so a helper keyed on the prefix counts
/// zero citing steers (measured: this arm failed on exactly that).
const CITE: &str = "ended without completing";

/// The prefix the BRANCH steer carries (`PLANNER_STEER_PREFIX`). Present only on site 1, and its
/// absence is half of what "no steer after the citing one" means.
const BRANCH: &str = "[planner] ";

/// The reason the failing subtask gives, and the string clause 2 requires be cited forward. Worded as
/// a plausible tool fault, and long enough that a truncating render would show.
const REASON: &str = "the `gate-list` tool exited 2 on every call: /etc/gates is not a directory";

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

fn text_turn(text: &str) -> Vec<Event> {
    vec![
        Event::TextDelta { text: text.into() },
        Event::MessageStop {
            stop_reason: StopReason::EndTurn,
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

/// Serves the main thread's own work. Leaf only: the point is that its step COMPLETES so the loop
/// may go round again and reach the escalation, not that it reads anything real.
struct ReadRunner;

#[async_trait::async_trait]
impl jack_core::ToolRunner for ReadRunner {
    async fn run(
        &self,
        _call_id: &str,
        tool: &str,
        input: &serde_json::Value,
    ) -> jack_core::ToolOutput {
        let path = input
            .get("file_path")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("<no path>");
        jack_core::ToolOutput {
            harness_authored: false,
            floor_refused: false,
            guard_refused: false,
            refusal: None,
            content: format!("{tool} {path}: gate 1 rejects a stale lock"),
            blocks: None,
            transcript: None,
            is_error: false,
            outcome: None,
        }
    }
}

/// How many distinct steers of `marker` ever reached the wire, as the MAXIMUM carried by any single
/// request.
///
/// The max, not a request count: a steer is appended to the transcript and every later request
/// re-carries it, so counting requests would report six where one was sent (the #611 shape, and
/// already measured in the 774 replay).
fn steers_sent(provider: &SharedStub, marker: &str) -> usize {
    provider
        .requests()
        .iter()
        .map(|request| {
            request
                .messages
                .iter()
                .filter(|message| {
                    message.is_meta
                        && message
                            .content
                            .iter()
                            .any(|block| matches!(block, ContentBlock::Text { text } if text.contains(marker)))
                })
                .count()
        })
        .max()
        .unwrap_or(0)
}

/// The text of every steers carrying `marker` the model was sent, de-duplicated (a steer is
/// re-carried by every later request, so the raw stream repeats it).
fn steer_texts(provider: &SharedStub, marker: &str) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for request in provider.requests() {
        for message in &request.messages {
            if !message.is_meta {
                continue;
            }
            for block in &message.content {
                if let ContentBlock::Text { text } = block {
                    if text.contains(marker) && !seen.iter().any(|held| held == text) {
                        seen.push(text.clone());
                    }
                }
            }
        }
    }
    seen
}

/// A planner that always answers, so "a steer too many" can never be blamed on a planner declining.
struct AlwaysPlans {
    consulted: Mutex<u32>,
}

impl AlwaysPlans {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            consulted: Mutex::new(0),
        })
    }
}

impl PlannerSplit for AlwaysPlans {
    fn plan(&self, _graph: &jack_graph::Graph, _frontier: &Frontier) -> Option<String> {
        *self.consulted.lock().unwrap() += 1;
        Some("work the remaining gates in declaration order".to_string())
    }
}

/// Records the harness-voice notices.
#[derive(Default)]
struct Recorder {
    notices: Mutex<Vec<String>>,
}

impl TurnObserver for Recorder {
    fn text_delta(&self, _text: &str) {}
    fn text_done(&self) {}
    fn tool_call(&self, _call_id: &str, _name: &str, _input: &serde_json::Value) {}
    fn tool_result(
        &self,
        _call_id: &str,
        _content: &serde_json::Value,
        _outcome: Option<&serde_json::Value>,
        _is_error: bool,
    ) {
    }
    fn notice(&self, text: &str) {
        self.notices.lock().unwrap().push(text.to_string());
    }
}

/// The graph this test needs: one goal and one subtask, declared but not yet claimed.
///
/// The row is left `Open` on purpose — [`jack_core::graph_workers::ready_subtasks`] counts anything
/// that is not `Done`/`Exhausted` as ready, so the armed pool claims it on the first evaluation and
/// the failing executor is what drives it to `Exhausted` (see the module doc).
fn exhausted_journal(dir: &std::path::Path) -> Journal {
    let journal = Journal::new(dir.join("782.graph.jsonl"));
    // #285: production always has the session-start stamp (the resume path writes it, and
    // `quarantine_superseded` writes one when there is none), so its rows are NEWER than the brief
    // line. Without it here every fixture row reads as older than the arrival's "now" and is
    // withheld as superseded — a graph with nothing left to run.
    journal.stamp_arrival(1).expect("session start");
    journal
        .append(&GraphEvent::Node {
            id: "goal".to_string(),
            kind: NodeKind::Goal,
            ts: 1,
            fields: serde_json::json!({ "summary": "list the release gates" }),
        })
        .expect("goal node");
    journal
        .append(&GraphEvent::Node {
            id: "gates".to_string(),
            kind: NodeKind::Subtask,
            ts: 1,
            fields: serde_json::json!({ "summary": "read every gate definition" }),
        })
        .expect("subtask node");
    journal
        .append(&GraphEvent::Edge {
            from: "goal".to_string(),
            to: "gates".to_string(),
            kind: EdgeKind::Spawns,
        })
        .expect("spawn edge");
    // `Exhausted` is `retry_state_for(&Failure::Hard)`'s state (jack-graph/src/claims.rs:414), which
    // is exactly the state the pool leaves behind and the one the ladder re-asserts. Left `Open`
    // here so the pool claims it and the executor fails it down this path for real.
    journal
        .append(&GraphEvent::State {
            id: "gates".to_string(),
            state: NodeState::Open,
            ts: 2,
        })
        .expect("open state");
    journal
}

fn scratch(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "jack-782-{tag}-{}-{:?}",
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

/// **The acceptance replay.**
///
/// A scripted model that keeps trying to work the graph and answers if it ever gets the chance; a
/// pool armed with an executor that fails the row `Hard` every time it is asked; and a journal whose
/// one subtask starts ready, so the pool claims it and fails it to `Exhausted` on the first
/// evaluation — after which `ready == 0` with one failed row. The ladder must cite the failure once
/// — carrying the reason — and then end the turn with a report.
///
/// The model is scripted for many more turns than the run is allowed, so a ladder that never engages
/// shows up as a run that keeps going, and a ladder that re-cites shows up in the steer count.
#[tokio::test]
async fn an_exhausted_subtask_is_replanned_once_then_reported() {
    // `pool_workers()` asks the graph switch, which reads the process environment, and these are the
    // only two variables that decide whether a pool can run at all. `JACK_GRAPH=0` in a developer's
    // shell must not turn this arm into a vacuous pass, so they are set explicitly and restored.
    let saved: Vec<(String, Option<String>)> = ["JACK_GRAPH", "JACK_GRAPH_MAX_WORKERS"]
        .iter()
        .map(|key| (key.to_string(), std::env::var(key).ok()))
        .collect();
    std::env::set_var("JACK_GRAPH", "1");
    std::env::set_var("JACK_GRAPH_MAX_WORKERS", "4");

    let dir = scratch("escalate");
    // The model must be scripted for TOOL rounds, not for an answer. The pool fails its row on the
    // first loop iteration, before the first model call, so the citing steer is already in the
    // transcript when the run's first request goes out; a text frame there would end the run at
    // `EndTurn` before the ladder could be reached. Each later turn reads another gate, so the
    // frontier does not look finished and the loop keeps going. Since #489 the escalation does NOT
    // end the turn — it reports once and hands control back — so the run now ends on the main
    // agent's OWN `EndTurn`: the trailing text turn below is what ends it, and a ladder that never
    // handed control back would end `SubtaskExhausted` before reaching that turn (RED).
    let mut stub = StubProvider::new(Quirks::VANILLA);
    for index in 0..12 {
        stub = stub.with_script(tool_turn(
            &format!("r{index}"),
            "Read",
            serde_json::json!({ "file_path": format!("/gates/{index}.md") }),
        ));
    }
    stub = stub.with_script(text_turn(
        "reported the failed gates row; the rest of the work is mine to finish.",
    ));
    let provider = SharedStub::new(stub);

    // The executor fails the row every time. `Failure::Hard` is what `failure_for(is_error)` yields
    // for a tool error (jack-core/src/graph_workers.rs:456), so this is the shipped classification
    // for exactly the fault `REASON` describes.
    let executions = Arc::new(AtomicUsize::new(0));
    let cues = executions.clone();
    let execute: GraphExecute = Arc::new(
        move |_id: &str,
              _brief: &str,
              _writes: Option<Vec<String>>,
              _iso: Option<jack_core::agents::Isolation>| {
            cues.fetch_add(1, Ordering::Relaxed);
            SubtaskRun::failed_with(REASON, Failure::Hard, 40)
        },
    );

    let recorder = Recorder::default();
    let agent = Agent::new(
        Box::new(provider.clone()),
        AgentConfig {
            model: "stub-model".into(),
            ..Default::default()
        },
    )
    .with_graph_journal(Some(exhausted_journal(&dir)))
    .with_graph_workers(execute, dir.join("claims"))
    .with_tools(vec![tool_definition("Read")], Box::new(ReadRunner))
    .with_planner_settings(PlannerSettings { planner: true })
    .with_planner_split(Some(AlwaysPlans::new()))
    // The stall latch is ten minutes of wall clock and nothing here sleeps; zero makes every
    // completed round close one, which is the same latch with the rate taken out.
    .with_planner_stall_window(Duration::ZERO);

    let run = agent
        .run_with(vec![user(ASK)], Some(&recorder))
        .await
        .expect("the run terminates");

    // (c) since #489 the escalation REPORTS and hands control back, so the turn ends on the main
    // agent's OWN EndTurn (the scripted final text turn) — not on the escalation. That the
    // escalation itself landed is asserted below off the report notice; a ladder that ended the
    // turn instead would return SubtaskExhausted here and never reach the text turn.
    assert_eq!(
        run.outcome,
        TurnOutcome::EndTurn,
        "the run must end on the main agent's own end, not on the escalation (#489): turns={}",
        run.turns
    );

    // (a) exactly one citing steer reached the wire.
    let sent = steers_sent(&provider, CITE);
    assert_eq!(
        sent,
        1,
        "exactly one re-plan per failure set (#782), got {sent} over {} requests; steers: {:?}",
        provider.requests().len(),
        steer_texts(&provider, CITE)
    );

    // (b) and it CITED the failure — the row and the reason the executor gave.
    let steer = steer_texts(&provider, CITE).remove(0);
    assert!(
        steer.contains("gates"),
        "the steer must name the failing subtask, got {steer:?}"
    );
    assert!(
        steer.contains("/etc/gates is not a directory"),
        "the steer must carry the failure's own reason, not just its id (#782 item 2), got {steer:?}"
    );

    // (d) the report went to the operator's voice, once, and named the row and its reason.
    let notices = recorder.notices.lock().unwrap().clone();
    let reports: Vec<&String> = notices
        .iter()
        .filter(|text| text.contains("nothing else is ready"))
        .collect();
    assert_eq!(
        reports.len(),
        1,
        "exactly one failure report, got {notices:?}"
    );
    let report = reports[0];
    assert!(
        report.contains("gates"),
        "the report must name the failed subtask, got {report:?}"
    );
    assert!(
        report.contains("/etc/gates is not a directory"),
        "the report must carry the reason, got {report:?}"
    );
    // #509: the report says what really happens now — since #489 the arm hands control back to the
    // main agent instead of ending the turn, so the wording must not tell the operator it ended.
    assert!(
        report.contains("the turn continues"),
        "the report must say the turn continues (#509), got {report:?}"
    );
    assert!(
        !report.contains("ending the turn"),
        "the report must not claim the turn ends (#509), got {report:?}"
    );

    // (e) and it is a notice, never transcript text — folded in, it would be one more instruction.
    assert!(
        !run.messages.iter().any(|message| message
            .content
            .iter()
            .any(|block| matches!(block, ContentBlock::Text { text }
                if text.contains("nothing else is ready")))),
        "the report must not be folded into the transcript"
    );

    // (f) no steer AFTER the citing one. Both steers are counted wire-side, and each must be
    // exactly one: a second citing steer is the hammer the ladder replaced, and a branch steer
    // landing beside it would read to the user as two re-plans for one failure (`may_branch_steer`
    // refuses it). Measured as a re-read after the run, so "moved on after the report" would show.
    assert_eq!(
        steers_sent(&provider, CITE),
        1,
        "the citing steer must not repeat after the report; steers: {:?}",
        steer_texts(&provider, CITE)
    );
    assert_eq!(
        steers_sent(&provider, BRANCH),
        0,
        "no branch steer beside the citing one; branch steers: {:?}",
        steer_texts(&provider, BRANCH)
    );

    // (g) the pool was really asked (a green test that never dispatched proves nothing).
    assert!(
        executions.load(Ordering::Relaxed) > 0,
        "the executor was never called, so the pool was not live and the arm is vacuous"
    );

    witness(&format!(
        "WITNESS #782 escalate: steers={sent} outcome={:?} turns={} executions={} report=yes",
        run.outcome,
        run.turns,
        executions.load(Ordering::Relaxed)
    ));

    let _ = std::fs::remove_dir_all(&dir);
    for (key, value) in saved {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }
}
