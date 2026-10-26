//! #303 S2 acceptance, driven through the **real** agent loop.
//!
//! The in-crate units shape records; here a scripted turn runs through `Agent::run_with` and the
//! assertions sit at the two seams the plan names (note 15346 §B, S2): the **stub bridge** must
//! receive at least one write carrying a domain and a type, and a **bridge that cannot be
//! reached** must leave the turn successful and emit exactly one plain-language warning.

use std::sync::{Arc, Mutex};

use jack_core::testing::{SharedStub, StubProvider, StubToolRunner};
use jack_core::{
    Agent, AgentConfig, MemoryCapture, MemoryKind, MemoryRecord, MemorySink, TurnCommit,
    TurnObserver, TurnOutcome,
};
use jack_dynmem::{Objective, Pin, ThreadJudge, ThreadState, ThreadUpdate};
use jack_provider::{ContentBlock, Event, Message, Quirks, Role, StopReason, ToolDefinition};
use serde_json::{json, Value};

const REQUEST: &str = "the release bundle gate rejects our archive every time; work out why";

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

#[derive(Default)]
struct RecordingSink {
    records: Mutex<Vec<MemoryRecord>>,
    /// The verified bit the harness handed to `finish_turn`, once per turn — the §13.8 seam.
    commits: Mutex<Vec<bool>>,
}

impl MemorySink for RecordingSink {
    fn write(&self, record: &MemoryRecord) -> Result<(), String> {
        self.records.lock().unwrap().push(record.clone());
        Ok(())
    }

    fn finish_turn(&self, verified: bool) -> Result<TurnCommit, String> {
        self.commits.lock().unwrap().push(verified);
        Ok(TurnCommit::default())
    }
}

struct DownSink;

impl MemorySink for DownSink {
    fn write(&self, _record: &MemoryRecord) -> Result<(), String> {
        Err("no SAGE node".to_string())
    }
}

/// A sink that reports what the SAGE bridge reports at a verified turn end: two staged facts
/// landed. It stages nothing itself — the count is the seam's contract (#303 §13.8).
struct StagingSink;

impl MemorySink for StagingSink {
    fn write(&self, _record: &MemoryRecord) -> Result<(), String> {
        Ok(())
    }

    fn finish_turn(&self, verified: bool) -> Result<TurnCommit, String> {
        Ok(TurnCommit {
            committed: if verified { 2 } else { 0 },
            dropped: 0,
        })
    }
}

#[derive(Default)]
struct Notices {
    notices: Mutex<Vec<String>>,
}

impl TurnObserver for Notices {
    fn text_delta(&self, _text: &str) {}
    fn text_done(&self) {}
    fn tool_call(&self, _call_id: &str, _name: &str, _input: &Value) {}
    fn tool_result(&self, _call_id: &str, _content: &Value, _is_error: bool) {}
    fn notice(&self, text: &str) {
        self.notices.lock().unwrap().push(text.to_string());
    }
}

fn agent_with(capture: MemoryCapture, stub: SharedStub) -> Agent {
    Agent::new(
        Box::new(stub),
        AgentConfig {
            session_id: Some("s2".to_string()),
            ..Default::default()
        },
    )
    .with_memory_capture(capture)
}

#[tokio::test]
async fn a_scripted_turn_writes_one_observation_with_domain_and_type() {
    let stub = SharedStub::new(
        StubProvider::new(Quirks::VANILLA).with_script(text_turn("checked: two rules moved")),
    );
    let handle = stub.clone();
    let sink = Arc::new(RecordingSink::default());
    let agent = agent_with(MemoryCapture::new(sink.clone(), "project.test"), stub);

    let result = agent.run(vec![user(REQUEST)]).await.expect("turn");

    assert_eq!(result.outcome, TurnOutcome::EndTurn);
    let records = sink.records.lock().unwrap();
    assert!(
        !records.is_empty(),
        "the harness must record the finished turn without the model asking"
    );
    eprintln!(
        "WITNESS #303-S2 turn_end writes={} kind={} domain={}",
        records.len(),
        records[0].kind.as_str(),
        records[0].domain
    );
    assert_eq!(records[0].kind, MemoryKind::Observation);
    assert_eq!(records[0].kind.as_str(), "observation");
    assert_eq!(records[0].domain, "project.test");
    assert!(
        records[0].content.contains(REQUEST),
        "the record names the turn's request: {}",
        records[0].content
    );
    assert_eq!(
        *sink.commits.lock().unwrap(),
        vec![true],
        "a verified turn commits its staged facts exactly once"
    );
    // The boot nudge is the one model-facing half: it rides the system prompt.
    let requests = handle.requests();
    let system = requests[0].system.as_deref().unwrap_or_default();
    assert!(
        system.contains("Institutional memory is available for this session"),
        "the boot nudge points the session at memory: {system}"
    );
}

/// #322: a verified turn must report whether the staged facts were stored. Before this, only the
/// DROP path was observable, so a successful commit and "nothing was staged" were indistinguishable
/// from the session.
#[tokio::test]
async fn a_verified_commit_reports_how_many_staged_facts_were_stored() {
    let stub = SharedStub::new(
        StubProvider::new(Quirks::VANILLA).with_script(text_turn("checked: two rules moved")),
    );
    let notices = Notices::default();
    let agent = agent_with(
        MemoryCapture::new(Arc::new(StagingSink), "project.test"),
        stub,
    );

    let result = agent
        .run_with(vec![user(REQUEST)], Some(&notices))
        .await
        .expect("turn");
    assert_eq!(result.outcome, TurnOutcome::EndTurn);

    let notices = notices.notices.lock().unwrap();
    assert!(
        notices
            .iter()
            .any(|notice| notice.contains("stored 2 staged fact(s)")),
        "a verified commit must say what landed, got {notices:?}"
    );
}

#[tokio::test]
async fn a_multi_step_turn_adds_a_task_record() {
    // One user turn, two model calls: the model asks for a Read, clears it, then answers.
    let stub = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "t1",
                "Read",
                json!({ "file_path": "/tmp/ops/release-gate.sh" }),
            ))
            .with_script(text_turn("the gate rejects signature-less archives")),
    );
    let sink = Arc::new(RecordingSink::default());
    let agent = Agent::new(
        Box::new(stub),
        AgentConfig {
            session_id: Some("s2".to_string()),
            ..Default::default()
        },
    )
    .with_tools(
        vec![ToolDefinition {
            name: "Read".to_string(),
            description: "read a file".to_string(),
            input_schema: json!({ "type": "object" }),
        }],
        Box::new(StubToolRunner::returning("archive gate contents")),
    )
    .with_memory_capture(MemoryCapture::new(sink.clone(), "project.test"));

    let result = agent.run(vec![user(REQUEST)]).await.expect("turn");
    assert_eq!(result.turns, 2);

    let records = sink.records.lock().unwrap();
    let kinds: Vec<MemoryKind> = records.iter().map(|record| record.kind).collect();
    assert_eq!(
        kinds,
        vec![MemoryKind::Observation, MemoryKind::Task],
        "multi-step work is also a task record"
    );
    assert_eq!(records[0].domain, "project.test");
    assert_eq!(records[0].kind.as_str(), "observation");
    assert_eq!(records[1].kind.as_str(), "task");
    eprintln!(
        "WITNESS #303-S2 multi_step turns={} kinds=observation,task",
        result.turns
    );
}

/// §13.8 (`:530`): **an unverified turn commits nothing.** A turn that hits the cap did not
/// verify, so what the model staged is dropped and no observation is written for it.
#[tokio::test]
async fn an_unverified_turn_commits_nothing_and_drops_what_was_staged() {
    let stub = SharedStub::new(StubProvider::new(Quirks::VANILLA).with_script(tool_turn(
        "t1",
        "Read",
        json!({ "file_path": "/tmp/a" }),
    )));
    let sink = Arc::new(RecordingSink::default());
    let agent = Agent::new(
        Box::new(stub),
        AgentConfig {
            session_id: Some("s2".to_string()),
            max_turns: Some(1),
            ..Default::default()
        },
    )
    .with_tools(
        vec![ToolDefinition {
            name: "Read".to_string(),
            description: "read a file".to_string(),
            input_schema: json!({ "type": "object" }),
        }],
        Box::new(StubToolRunner::returning("contents")),
    )
    .with_memory_capture(MemoryCapture::new(sink.clone(), "project.test"));

    let result = agent.run(vec![user(REQUEST)]).await.expect("turn");
    assert_eq!(result.outcome, TurnOutcome::MaxTurns);

    let records = sink.records.lock().unwrap();
    assert!(
        records.is_empty(),
        "a capped turn records nothing: {records:?}"
    );
    assert_eq!(
        *sink.commits.lock().unwrap(),
        vec![false],
        "the harness drops staged facts on an unverified turn"
    );
    eprintln!("WITNESS #303-S2 unverified outcome=max-turns writes=0 verified=false");
}

#[tokio::test]
async fn an_unreachable_bridge_never_blocks_the_turn_and_warns_once() {
    let stub = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(text_turn("done anyway"))
            .with_script(text_turn("done again")),
    );
    let agent = agent_with(MemoryCapture::new(Arc::new(DownSink), "project.test"), stub);
    let observer = Notices::default();

    for _ in 0..2 {
        let result = agent.run_with(vec![user(REQUEST)], Some(&observer)).await;
        assert!(result.is_ok(), "memory is fail-soft, never a turn failure");
        assert_eq!(result.unwrap().outcome, TurnOutcome::EndTurn);
    }

    let notices = observer.notices.lock().unwrap();
    assert_eq!(
        notices.len(),
        1,
        "one visible warning per session, got {notices:?}"
    );
    assert!(notices[0].contains("could not be recorded"));
    eprintln!(
        "WITNESS #303-S2 bridge=down outcome=end-turn notices={}",
        notices.len()
    );
}

/// A judge that says every user turn defines an objective (#303 M4 witness).
struct ObjectiveJudge;

impl ThreadJudge for ObjectiveJudge {
    fn defines_objective(&self, _turn_text: &str) -> Option<Objective> {
        Some(Objective {
            topic: "release".to_string(),
            topic_switch: false,
        })
    }

    fn supersedes(&self, _turn_text: &str, _existing: &[Pin]) -> Option<Vec<String>> {
        Some(Vec::new())
    }
}

/// #303 M4: a real `ThreadState` + stub judge pins an objective, and `record_objective` writes
/// exactly one `task` record tagged `objective` into the configured memory tier. A second judged
/// turn, and a replay of the first pin's source id, must not add a second entry. This is the
/// task-ledger (the tier the harness reads) — **not** a SAGE `sage_task` RPC.
#[test]
fn an_objective_pin_writes_exactly_one_task_ledger_entry() {
    let sink = Arc::new(RecordingSink::default());
    let capture = MemoryCapture::new(sink.clone(), "project.test");
    let judge = ObjectiveJudge;
    let mut st = ThreadState::new(true);

    // First judged turn: the tier pins the user's objective.
    let first = st.observe_turn("s4:u0", "ship the release gate", &judge);
    let ThreadUpdate::Pinned { pin: first_pin, .. } = &first else {
        panic!("the objective turn is pinned: {first:?}")
    };
    assert_eq!(first_pin.topic, "release");
    assert!(
        capture.record_objective(&first_pin.text, &first_pin.topic, &first_pin.id),
        "the first objective write lands"
    );

    // A second judged turn re-states the objective. The tier pins a new id; the ledger dedupes on
    // the source id, so replaying the first one (a re-judged turn) must be a no-op.
    let second = st.observe_turn("s4:u1", "ship the release gate now", &judge);
    assert!(
        matches!(&second, ThreadUpdate::Pinned { .. }),
        "the second turn is judged objective too: {second:?}"
    );
    let suppressed = !capture.record_objective(&first_pin.text, &first_pin.topic, &first_pin.id);

    let records = sink.records.lock().unwrap();
    let objectives: Vec<&MemoryRecord> = records
        .iter()
        .filter(|record| {
            record.kind == MemoryKind::Task && record.tags.iter().any(|tag| tag == "objective")
        })
        .collect();
    assert_eq!(objectives.len(), 1, "one ledger entry: {records:?}");
    assert!(
        objectives[0].tags.iter().any(|tag| tag == "task-ledger"),
        "the entry is tagged task-ledger: {:?}",
        objectives[0]
    );
    assert_eq!(objectives[0].domain, "project.test");
    assert_eq!(objectives[0].confidence, 0.90);
    assert!(
        objectives[0]
            .content
            .contains("Objective: \"ship the release gate\""),
        "the entry names the objective: {}",
        objectives[0].content
    );
    assert!(suppressed, "the replayed source id writes nothing");
    eprintln!(
        "WITNESS #303-M4 task-ledger entries={} dedupe={}",
        objectives.len(),
        if suppressed { 1 } else { 0 }
    );
}
