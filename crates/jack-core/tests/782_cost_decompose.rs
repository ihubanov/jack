//! #782 (COST, item 1) acceptance: **decompose only when it pays.**
//!
//! The operator's measured case (issue note 41559) is "edit a file, then run a script". Both steps
//! write, and `safe_round` admits at most ONE non-isolated writer per round
//! (`crates/jack-core/src/graph_workers.rs`), so however independently a plan declared them the
//! pool can only ever run them one at a time. Minting them as subtasks buys a claim store, child
//! agents and a wait for exactly the order the main thread would have worked through on its own —
//! which is how the main thread ended up frozen behind helpers on serial work.
//!
//! The graph is still worth having: the nodes stay, the pool runs them, the todo list shows them.
//! What changes is the STEER — the decomposition is no longer described back to the main thread as
//! "here is your plan", because the main thread is the thing that has to execute it either way.
//!
//! ## What makes this a witness and not a tautology
//!
//! Both arms drive the real `apply_planner_split` seam against a real on-disk journal, with the
//! planner armed. The two plans differ ONLY in width: the serial arm's two rows declare write sets
//! that `safe_round` cannot overlap, the parallel arm's two readers declare empty ones. So a pass
//! cannot come from one arm never reaching the gate, and a build that decomposes unconditionally
//! fails the serial arm while one that never decomposes fails the parallel arm.
//!
//! Assertions are read off ground truth on both sides: the steer count comes from the requests the
//! transport actually received (`StubProvider::requests`), and the node count from a replay of the
//! real journal to disk. Neither is a tally the harness keeps about itself.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use jack_core::planner::{Decomposition, Frontier, PlannedNode, PlannerSettings, PlannerSplit};
use jack_core::testing::{SharedStub, StubProvider};
use jack_core::{Agent, AgentConfig, ToolOutput, ToolRunner};
use jack_graph::{EdgeKind, GraphEvent, Journal, NodeKind, NodeState};
use jack_provider::{
    ContentBlock, Event, Message, Origin, Quirks, Role, StopReason, ToolDefinition,
};
use serde_json::{json, Value};

/// Prefix the decomposition steer carries. Pinned so a rename shows up as a failure rather than as
/// a silently-empty count (`spend_decomposition` writes it, see the loop).
const STEER: &str = "[planner] ";

/// The wording that separates a STEER from a HINT (#981), both of which ride the `[planner] ` family.
///
/// A steer says "Re-plan it" and describes a plan a pool will run. A hint (#981) says the plan is a
/// serial chain, nothing was spawned, and the steps are for the main thread to work in order. Both
/// prefixes are the same, so the body is what tells them apart — and #782's own two arms depend on
/// the difference: a serial plan must NOT be steered, but it must be hinted.
const REPLAN_WORDING: &str = "Re-plan it before continuing";
const HINT_WORDING: &str = "serial chain";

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

/// Serves every tool. The arms are about the PLANNER's verdict, so each step must complete and let
/// the loop reach its next top-of-loop seam.
struct AnythingRunner;

#[async_trait]
impl ToolRunner for AnythingRunner {
    async fn run(&self, _call_id: &str, tool: &str, _input: &Value) -> ToolOutput {
        ToolOutput {
            harness_authored: false,
            floor_refused: false,
            guard_refused: false,
            refusal: None,
            content: format!("{tool} ok"),
            blocks: None,
            transcript: None,
            is_error: false,
            outcome: None,
        }
    }
}

/// A planner that always decomposes into `nodes` — the plan is fixed, so the ONLY variable between
/// the two arms is the write sets, and therefore the width.
struct AlwaysDecomposes {
    nodes: Vec<PlannedNode>,
    spent: Mutex<u32>,
}

impl AlwaysDecomposes {
    fn new(nodes: Vec<PlannedNode>) -> Arc<Self> {
        Arc::new(Self {
            nodes,
            spent: Mutex::new(0),
        })
    }

    fn spent(&self) -> u32 {
        *self.spent.lock().unwrap()
    }
}

impl PlannerSplit for AlwaysDecomposes {
    fn plan(&self, _graph: &jack_graph::Graph, _frontier: &Frontier) -> Option<String> {
        // The decomposition path only, so a steer observed in these arms is provably from
        // `spend_decomposition` and not from a prose re-plan.
        None
    }

    fn decompose(&self, _graph: &jack_graph::Graph, _frontier: &Frontier) -> Option<Decomposition> {
        *self.spent.lock().unwrap() += 1;
        Some(Decomposition {
            nodes: self.nodes.clone(),
            steer: None,
        })
    }

    fn decomposes(&self) -> bool {
        true
    }
}

/// A graph the planner will be consulted over: one goal and two OPEN subtasks.
///
/// Open and edge-attached, which is what `Frontier::branches()` reads — an empty or single-row
/// frontier is skipped by the gate before the planner is ever asked.
fn branchy_journal(dir: &std::path::Path) -> Journal {
    let journal = Journal::new(dir.join("782.graph.jsonl"));
    // The two trigger rows declare an EMPTY set, so they are readers. An undeclared row collapses
    // `safe_round` to a single row, and the arms below are about the shape of the BATCH - a frontier
    // that serialises for its own reasons would decline every plan and measure nothing. The
    // undeclared case has its own arm (`a_stray_undeclared_row_does_not_veto_but_a_colliding_one_does`
    // in `graph_workers`) rather than being smuggled into these.
    let node = |id: &str, kind: NodeKind| GraphEvent::Node {
        id: id.to_string(),
        kind,
        ts: 1,
        fields: match kind {
            NodeKind::Subtask => json!({ "summary": id, "write_set": [] }),
            _ => json!({ "summary": id }),
        },
    };
    journal
        .append(&node("goal", NodeKind::Goal))
        .expect("goal node");
    for id in ["a", "b"] {
        journal
            .append(&node(id, NodeKind::Subtask))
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
                state: NodeState::Running,
                ts: 2,
            })
            .expect("running state");
    }
    journal
}

fn scratch(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "jack-782-cost-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// The armed agent every arm shares: real loop, a scripted model that keeps taking steps, a planner
/// that always decomposes, and a real journal on disk.
fn armed(provider: SharedStub, journal: Journal, planner: Arc<AlwaysDecomposes>) -> Agent {
    Agent::new(
        Box::new(provider),
        AgentConfig {
            model: "stub-model".into(),
            ..Default::default()
        },
    )
    .with_tools(
        vec![tool_definition("Edit"), tool_definition("Bash")],
        Box::new(AnythingRunner),
    )
    .with_graph_journal(Some(journal))
    // ON explicitly: the switch is otherwise resolved from `JACK_GRAPH` at construction, and a lane
    // that exports `JACK_GRAPH=0` must not turn these arms into vacuous passes.
    .with_planner_settings(PlannerSettings { planner: true })
    .with_planner_split(Some(planner))
}

fn tool_definition(name: &str) -> ToolDefinition {
    ToolDefinition {
        name: name.into(),
        description: format!("the {name} tool"),
        input_schema: json!({ "type": "object" }),
    }
}

/// How many distinct messages carry `needle` reached the wire, under the `[planner] ` family.
///
/// The MAXIMUM carried by any single request, not a count of requests carrying one: a steer is
/// appended and then re-carried by every later request, so a request count reports the same steer
/// many times (the measure used by the #774 replay for the same reason).
fn planner_messages(provider: &SharedStub, needle: &str) -> usize {
    provider
        .requests()
        .iter()
        .map(|request| {
            request
                .messages
                .iter()
                .filter(|message| {
                    message.is_meta
                        && message.content.iter().any(|block| {
                            matches!(block, ContentBlock::Text { text }
                                if text.starts_with(STEER) && text.contains(needle))
                        })
                })
                .count()
        })
        .max()
        .unwrap_or(0)
}

/// A STEER: the plan is journaled, a pool will run it, and the lead re-plans around it.
fn steers_sent(provider: &SharedStub) -> usize {
    planner_messages(provider, REPLAN_WORDING)
}

/// A HINT (#981): the plan is NOT journaled, and its steps go to the lead to work in order. #782
/// forbids the steer here, not the plan's words — the lead was frozen by WAITING on helpers, which a
/// hint does not create.
fn hints_sent(provider: &SharedStub) -> usize {
    planner_messages(provider, HINT_WORDING)
}

/// The text of the one hint, when one went out.
fn hint_text(provider: &SharedStub) -> Option<String> {
    provider.requests().iter().find_map(|request| {
        request.messages.iter().find_map(|message| {
            message.content.iter().find_map(|block| match block {
                ContentBlock::Text { text }
                    if text.starts_with(STEER) && text.contains(HINT_WORDING) =>
                {
                    Some(text.clone())
                }
                _ => None,
            })
        })
    })
}

/// How many nodes the PLANNER created, read back from the journal on disk.
///
/// Filtered by the record's own `source` rather than by kind: `branchy_journal` seeds two subtasks
/// to make the frontier branch, so a raw kind count would report 2 where nothing was planned.
fn planned_nodes(journal: &Journal) -> usize {
    journal
        .replay()
        .expect("replay")
        .nodes()
        .filter(|node| {
            node.fields.get("source").and_then(Value::as_str) == Some("planner-decomposition")
        })
        .count()
}

/// The steps the main thread would otherwise do itself: a write, then a command.
fn scripted(provider: StubProvider) -> StubProvider {
    provider
        .with_script(tool_turn(
            "c1",
            "Edit",
            json!({ "file_path": "/w/one.rs", "old_string": "a", "new_string": "b" }),
        ))
        .with_script(tool_turn(
            "c2",
            "Bash",
            json!({ "command": "cargo script.sh" }),
        ))
        .with_script(tool_turn("c3", "Bash", json!({ "command": "true" })))
        .with_script(tool_turn("c4", "Bash", json!({ "command": "true" })))
        .with_script(text_turn("done"))
        .with_script(text_turn("done again"))
}

/// **Test 1 — the operator's case.** Two writers whose declared sets cannot overlap are width 1, so
/// the decomposition must NOT be steered back at the main thread.
#[tokio::test]
async fn a_serial_edit_then_run_plan_is_not_steered() {
    let dir = scratch("serial");
    let journal = branchy_journal(&dir);
    // Two shared-checkout writers: `safe_round` admits one non-isolated writer per round, so the
    // plan's own width is 1 however disjoint the declarations are (the shell can write anything).
    let planner = AlwaysDecomposes::new(vec![
        PlannedNode {
            summary: "edit one.rs".into(),
            files: Some(vec!["src/one.rs".into()]),
        },
        PlannedNode {
            summary: "run the script".into(),
            files: Some(vec!["src/two.rs".into()]),
        },
    ]);
    let provider = SharedStub::new(scripted(StubProvider::new(Quirks::VANILLA)));
    let agent = armed(provider.clone(), journal.clone(), Arc::clone(&planner));

    let result = agent
        .run(vec![user("edit one.rs then run the script")])
        .await
        .expect("the turn must not error");

    // The inference WAS spent — this is not a "the planner was never consulted" pass.
    assert!(
        planner.spent() > 0,
        "the planner must have been asked at least once"
    );
    // Ground truth on the wire: no decomposition steer.
    assert_eq!(
        steers_sent(&provider),
        0,
        "a width-1 plan must be left to the main thread, not steered; got:\n{:#?}",
        provider.requests()
    );
    // #981: but the steps DO go back, as a hint. #782 declined to describe the plan as the pool's
    // work; it never said the lead should not be told the order, and the lead was frozen by WAITING
    // on helpers, which a hint does not create. The operator's own two steps must both be named.
    assert_eq!(
        hints_sent(&provider),
        1,
        "the declined plan must still reach the lead as ONE hint; got:\n{:#?}",
        provider.requests()
    );
    let hint = hint_text(&provider).expect("a hint");
    for step in ["edit one.rs", "run the script"] {
        assert!(
            hint.contains(step),
            "the hint must name the step `{step}`: {hint}"
        );
    }
    // And in plan ORDER, which is the whole value of the hint.
    let (first, second) = (
        hint.find("edit one.rs").unwrap(),
        hint.find("run the script").unwrap(),
    );
    assert!(
        first < second,
        "the hint must keep the planner's order: {hint}"
    );
    // The acceptance in so many words: zero subtasks. A declined plan is not journaled at all, so
    // no pool, no claims and no child agents are minted for work one thread will do in order.
    assert_eq!(
        planned_nodes(&journal),
        0,
        "a width-1 plan must leave no subtasks behind"
    );
    assert_eq!(
        result.outcome,
        jack_core::TurnOutcome::EndTurn,
        "the run must still finish"
    );
}

/// **Test 2 — the control arm.** Two READERS (empty declared sets) are width 2, so the same plan
/// shape must still be steered. Without this arm, a build that stopped decomposing entirely would
/// pass test 1.
#[tokio::test]
async fn a_wide_read_only_plan_is_still_steered() {
    let dir = scratch("wide");
    let journal = branchy_journal(&dir);
    let planner = AlwaysDecomposes::new(vec![
        PlannedNode {
            summary: "read one.rs".into(),
            // Empty set = a reader: any number may run together.
            files: Some(Vec::new()),
        },
        PlannedNode {
            summary: "read two.rs".into(),
            files: Some(Vec::new()),
        },
    ]);
    let provider = SharedStub::new(scripted(StubProvider::new(Quirks::VANILLA)));
    let agent = armed(provider.clone(), journal.clone(), Arc::clone(&planner));

    let result = agent
        .run(vec![user("read both files")])
        .await
        .expect("the turn must not error");

    assert!(
        planner.spent() > 0,
        "the planner must have been asked at least once"
    );
    assert!(
        steers_sent(&provider) > 0,
        "a width-2 plan must still be steered; got:\n{:#?}",
        provider.requests()
    );
    // And the contrast that makes the first arm mean something: a paying plan IS journaled.
    assert_eq!(
        planned_nodes(&journal),
        2,
        "a width-2 plan must still be written to the graph"
    );
    assert_eq!(
        result.outcome,
        jack_core::TurnOutcome::EndTurn,
        "the run must still finish"
    );
    // Nothing sleeps: the loop is driven entirely by the scripted provider.
    let _ = Duration::from_millis(0);
}

/// **Test 3 — the two REAL batches from the operator's `be749e4c` journal.**
///
/// Both cleared the old `width <= 1` gate; the first froze the main thread for 344 s behind
/// sequential helpers. Summaries and write sets are copied verbatim from the journal, so this arm
/// fails on exactly the plans that caused the bug rather than on a shape invented for the test.
///
/// The verdicts differ, and the difference is the whole point of replacing a width with a round:
///
/// * ts 1796342191737 — one reader + four writers. `safe_round` admits every reader and stops at one
///   writer, so four of the five rows spill past the round. Five rows over four rounds is a serial
///   chain: it may NOT be steered and must leave no planner-minted node behind.
/// * ts 1796370276656 — three readers + one writer. All four rows fit ONE round (the readers are
///   admitted, the lone writer joins them), so it MUST be steered. It cleared the old width gate at
///   4 and still felt slow, which is why a bare `Thinking` was not enough to judge it: slow is not
///   serial, and the wait row (item 2) is what shows the difference.
#[tokio::test]
async fn only_the_real_batch_that_overflows_a_round_is_not_steered() {
    // Verbatim from the journal, batches in journal order.
    let first: [(&str, &[&str]); 5] = [
        (
            "Inspect the investigation directory, locate today's conversation store and its format, \
             and report how to filter conversations by date. This is read-only recon to unblock the \
             stalled subtasks.",
            &[],
        ),
        (
            "Inventory the two presentations in investigate/client-02Dec2026/: record exact \
             filenames, hashes, titles, timestamps, and distinctive content snippets to use as sweep \
             signatures.",
            &["investigate/client-02Dec2026/target_presentations.md"],
        ),
        (
            "Enumerate today's conversation records, capture IDs/paths/timestamps/message counts, and \
             write a machine-readable index for the sweep.",
            &["investigate/client-02Dec2026/today_conversations_index.json"],
        ),
        (
            "Search today's conversations for presentation filenames, hashes, and content \
             signatures; record raw candidate hits with message locations and surrounding context.",
            &[
                "investigate/client-02Dec2026/sweep_conversations.py",
                "investigate/client-02Dec2026/sweep_raw_hits.md",
            ],
        ),
        (
            "For each candidate hit, verify the deployment generated the presentation via author metadata, tool \
             calls, and timestamps, then write the final findings.",
            &[
                "investigate/client-02Dec2026/acme_authorship_verification.md",
                "investigate/client-02Dec2026/final_findings.md",
            ],
        ),
    ];
    // The reopen batch: three readers, then the one writer they still cannot fence.
    let second: [(&str, &[&str]); 4] = [
        (
            "List everything under investigate/client-02Dec2026/, isolate the two presentation \
             files, and record their exact filenames, titles, formats and metadata. Write nothing.",
            &[],
        ),
        (
            "Sweep today's conversation and agent transcripts for mentions of either presentation: \
             exact filename, slugged title, slide/deck talk, or attachment references. Read-only.",
            &[],
        ),
        (
            "For each raw hit, determine whether the deployment's agent is the author of the deck. Output a \
             per-conversation verdict with evidence citations. Read-only.",
            &[],
        ),
        (
            "Synthesize the confirmed mapping of each presentation to the deployment's generated \
             conversations, with ids, timestamps, evidence quotes, and ruled-out false positives.",
            &["investigate/client-02Dec2026/findings.md"],
        ),
    ];

    // `pays` is the round verdict each batch must get: only the first one overflows.
    for (tag, batch, expected_readers, pays) in [
        ("first", &first[..], 1usize, false),
        ("second", &second[..], 3usize, true),
    ] {
        let dir = scratch(tag);
        let journal = branchy_journal(&dir);
        let nodes: Vec<PlannedNode> = batch
            .iter()
            .map(|(summary, files)| PlannedNode {
                summary: (*summary).to_string(),
                files: Some(files.iter().map(|file| (*file).to_string()).collect()),
            })
            .collect();
        // Guard the premise: if the reader/writer split ever drifts from the journal, the arm would
        // be testing a different plan than the one that caused the bug.
        assert_eq!(
            nodes
                .iter()
                .filter(|node| node.files.as_deref() == Some(&[]))
                .count(),
            expected_readers,
            "{tag}: the batch must keep the journal's reader count"
        );
        let planner = AlwaysDecomposes::new(nodes);
        let provider = SharedStub::new(scripted(StubProvider::new(Quirks::VANILLA)));
        let agent = armed(provider.clone(), journal.clone(), Arc::clone(&planner));

        let result = agent
            .run(vec![user("do the investigation")])
            .await
            .expect("the turn must not error");

        assert!(
            planner.spent() > 0,
            "{tag}: the planner must have been asked — this is not a never-consulted pass"
        );
        assert_eq!(
            steers_sent(&provider),
            usize::from(pays),
            "{tag}: a one-round batch must be steered, a spilling one must not; got:\n{:#?}",
            provider.requests()
        );
        // #981: the arm that declines must HINT instead — same text, no graph behind it. The paying
        // arm is journaled and steered, so it must NOT hint, or the lead would read the plan twice.
        assert_eq!(
            hints_sent(&provider),
            usize::from(!pays),
            "{tag}: a declined plan must go back as a hint, a journaled one must not; got:\n{:#?}",
            provider.requests()
        );
        if !pays {
            let hint = hint_text(&provider).expect("a hint");
            for (summary, _) in batch {
                assert!(
                    hint.contains(summary),
                    "{tag}: the hint must name the step `{summary}`: {hint}"
                );
            }
            // In plan order: the order is the whole worth of a hint for a serial chain, and it is
            // what the pool would have given by running the rows. Reversed, the lead would work the
            // steps backwards and the plan would be no better than none.
            let mut cursor = 0usize;
            for (summary, _) in batch {
                let at = hint.find(summary).expect("named above");
                assert!(
                    at >= cursor,
                    "{tag}: the hint must keep the planner's order, `{summary}` is out of place: {hint}"
                );
                cursor = at;
            }
        }
        assert_eq!(
            planned_nodes(&journal),
            if pays { batch.len() } else { 0 },
            "{tag}: the journal must agree with the verdict"
        );
        assert_eq!(
            result.outcome,
            jack_core::TurnOutcome::EndTurn,
            "{tag}: the run must still finish"
        );
    }
}
