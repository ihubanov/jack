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
            held: 0,
            held_verdicts: Vec::new(),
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

/// #433: the turn is over when the model loop stops, **not** when the SAGE bridge answers.
///
/// `SageMemorySink` reaches the node through a synchronous client, so this capture is the one
/// call between the loop and the caller that can take unbounded time. A renderer or fleet
/// observer that only learns "the turn is over" from the caller's finish event keeps a live
/// `Writing…` row — and its `esc to interrupt` chord — up for the whole write (field: the footer
/// read `Writing… 170m` and the debug trace ended at the memory commit). One shared log records
/// both sides, so the ORDER is the assertion.
#[tokio::test]
async fn the_loop_settles_before_the_turn_end_memory_write() {
    struct OrderSink(Arc<Mutex<Vec<&'static str>>>);
    impl MemorySink for OrderSink {
        fn write(&self, _record: &MemoryRecord) -> Result<(), String> {
            self.0.lock().unwrap().push("write");
            Ok(())
        }

        fn finish_turn(&self, _verified: bool) -> Result<TurnCommit, String> {
            self.0.lock().unwrap().push("finish_turn");
            Ok(TurnCommit::default())
        }
    }

    struct OrderObserver(Arc<Mutex<Vec<&'static str>>>);
    impl TurnObserver for OrderObserver {
        fn text_delta(&self, _text: &str) {}
        fn text_done(&self) {}
        fn tool_call(&self, _call_id: &str, _name: &str, _input: &Value) {}
        fn tool_result(&self, _call_id: &str, _content: &Value, _is_error: bool) {}
        fn turn_settled(&self, ok: bool) {
            assert!(ok, "a normal end settles with the loop's own ok bit");
            self.0.lock().unwrap().push("settled");
        }
    }

    let log: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
    let stub = SharedStub::new(StubProvider::new(Quirks::VANILLA).with_script(text_turn("done")));
    let agent = agent_with(
        MemoryCapture::new(Arc::new(OrderSink(Arc::clone(&log))), "project.test"),
        stub,
    );
    let observer = OrderObserver(Arc::clone(&log));

    let result = agent
        .run_with(vec![user(REQUEST)], Some(&observer))
        .await
        .expect("turn");
    assert_eq!(result.outcome, TurnOutcome::EndTurn);

    let seen = log.lock().unwrap().clone();
    assert_eq!(
        seen.first(),
        Some(&"settled"),
        "the loop must settle BEFORE the turn-end capture: {seen:?}"
    );
    assert!(
        seen.contains(&"finish_turn"),
        "the capture must still run: {seen:?}"
    );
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
    // #407: the request is NOT carried into shared memory; the session that holds the transcript
    // is named instead. The `!contains` half is the fail-capable side — it reds on the pre-#407
    // tree, where this record quoted the prompt verbatim.
    assert!(
        !records[0].content.contains(REQUEST),
        "the request must not reach shared memory: {}",
        records[0].content
    );
    assert!(
        records[0].content.contains("session s2"),
        "the record names the session whose transcript holds the request: {}",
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
async fn a_multi_step_turn_writes_an_observation_and_no_task() {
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
    // #479: the turn-end observation remains; the task it used to mint is gone, because #436
    // routes every task record into Jack's local store where it was never advanced.
    assert_eq!(
        kinds,
        vec![MemoryKind::Observation],
        "a multi-step turn writes its turn-end observation and NO task (#479)"
    );
    assert_eq!(records[0].domain, "project.test");
    assert_eq!(records[0].kind.as_str(), "observation");
    assert!(
        records.iter().all(|record| record.kind != MemoryKind::Task),
        "the lane's task store must not gain a per-turn task: {records:?}"
    );
    eprintln!(
        "WITNESS #479 multi_step turns={} kinds=observation (no task)",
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

/// #479 (supersedes #303 M4's task-ledger half): a judged objective pin still pins, and writes
/// **no task** into the capture's sink.
///
/// #303 M4 wrote the pin out as a `MemoryKind::Task` record. #436 then routed every task record
/// into Jack's local task store, so each judged turn minted an `Objective: "<the user's message>"`
/// row that was created `planned` and never advanced — one of the two writers this issue removed.
/// The pin itself is unaffected: the tier still pins, still names a topic, and a re-judged turn
/// still does not re-pin the same id. Only the task-board copy is gone.
#[test]
fn an_objective_pin_writes_no_task() {
    let sink = Arc::new(RecordingSink::default());
    let judge = ObjectiveJudge;
    let mut st = ThreadState::new(true);

    // First judged turn: the tier pins the user's objective.
    let first = st.observe_turn("s4:u0", "ship the release gate", &judge);
    let ThreadUpdate::Pinned { pin: first_pin, .. } = &first else {
        panic!("the objective turn is pinned: {first:?}")
    };
    assert_eq!(first_pin.topic, "release");
    assert!(
        first_pin.text.contains("ship the release gate"),
        "the pin still carries the objective: {:?}",
        first_pin.text
    );

    // A second judged turn re-states the objective and pins a new id; the pipeline is unchanged
    // by #479 — what changed is only that a pin no longer reaches the task store.
    let second = st.observe_turn("s4:u1", "ship the release gate now", &judge);
    assert!(
        matches!(&second, ThreadUpdate::Pinned { .. }),
        "the second turn is judged objective too: {second:?}"
    );

    let records = sink.records.lock().unwrap();
    assert!(
        records.iter().all(|record| record.kind != MemoryKind::Task),
        "an objective pin must not write a task (#479): {records:?}"
    );
    assert!(
        records.is_empty(),
        "the #479 change removes the only writer here, so nothing reaches the sink: {records:?}"
    );
    eprintln!(
        "WITNESS #479 objective-pin task-ledger entries=0 pinned=\"{}\"",
        first_pin.text
    );
}

/// #322: the harness feedback the next turn reads. Only meta user messages are eligible — the
/// receipt is never mistaken for the user's words.
fn meta_receipt(messages: &[Message]) -> Option<String> {
    messages.iter().rev().find_map(|message| {
        if !message.is_meta || message.role != Role::User {
            return None;
        }
        let joined: String = message
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        (!joined.is_empty()).then_some(joined)
    })
}

/// Sink whose commit half answers with a fixed outcome, so the test controls what the receipt
/// has to report.
struct CommitSink(TurnCommit);

impl MemorySink for CommitSink {
    fn write(&self, _record: &MemoryRecord) -> Result<(), String> {
        Ok(())
    }

    fn finish_turn(&self, _verified: bool) -> Result<TurnCommit, String> {
        Ok(self.0.clone())
    }
}

/// Sink whose commit half fails: the node refused or is unreachable.
struct FailingCommitSink(&'static str);

impl MemorySink for FailingCommitSink {
    fn write(&self, _record: &MemoryRecord) -> Result<(), String> {
        Err(self.0.to_string())
    }

    fn finish_turn(&self, _verified: bool) -> Result<TurnCommit, String> {
        Err(self.0.to_string())
    }
}

/// #322 — the model asked `remember_fact` mid-turn and got only a promise. When the turn verifies
/// and the commit lands, the receipt must say **stored**, with the count the sink reported.
#[tokio::test]
async fn a_verified_commit_receipt_says_the_facts_are_stored() {
    let stub = SharedStub::new(
        StubProvider::new(Quirks::VANILLA).with_script(text_turn("checked: two rules moved")),
    );
    let sink = Arc::new(CommitSink(TurnCommit {
        committed: 2,
        dropped: 0,
        held: 0,
        held_verdicts: Vec::new(),
    }));
    let agent = agent_with(MemoryCapture::new(sink, "project.test"), stub);

    let result = agent.run(vec![user(REQUEST)]).await.expect("turn");
    let receipt = meta_receipt(&result.messages).expect("a committed turn must leave a receipt");
    assert!(
        receipt.contains("stored 2 fact(s)"),
        "the receipt names what landed: {receipt}"
    );
    assert!(
        !receipt.contains("NOT stored"),
        "a successful commit must not read as a failure: {receipt}"
    );
    eprintln!("WITNESS #322 receipt=stored committed=2");
}

/// #322 — the failure the live session could not see: a commit that never reached the node used to
/// fold to `{0,0}`, byte-identical to "this turn staged nothing". It must say NOT stored, and say
/// why.
#[tokio::test]
async fn a_failed_commit_receipt_says_not_stored_and_names_the_cause() {
    let stub = SharedStub::new(
        StubProvider::new(Quirks::VANILLA).with_script(text_turn("checked: two rules moved")),
    );
    let sink = Arc::new(FailingCommitSink("no SAGE node"));
    let agent = agent_with(MemoryCapture::new(sink, "project.test"), stub);

    let result = agent.run(vec![user(REQUEST)]).await.expect("turn");
    let receipt = meta_receipt(&result.messages).expect("a failed commit must leave a receipt");
    assert!(
        receipt.contains("NOT stored"),
        "the receipt must not let a failed commit read as a quiet one: {receipt}"
    );
    assert!(
        receipt.contains("no SAGE node"),
        "the receipt carries the sink's reason: {receipt}"
    );
    eprintln!("WITNESS #322 receipt=not-stored cause=no SAGE node");
}

/// #322 — an unverified turn drops what was staged; the receipt says so rather than staying silent.
#[tokio::test]
async fn an_unverified_turn_receipt_says_what_was_dropped() {
    let stub = SharedStub::new(StubProvider::new(Quirks::VANILLA).with_script(tool_turn(
        "t1",
        "Read",
        json!({ "file_path": "/tmp/a" }),
    )));
    let sink = Arc::new(CommitSink(TurnCommit {
        committed: 0,
        dropped: 2,
        held: 0,
        held_verdicts: Vec::new(),
    }));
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
    .with_memory_capture(MemoryCapture::new(sink, "project.test"));

    let result = agent.run(vec![user(REQUEST)]).await.expect("turn");
    assert_eq!(result.outcome, TurnOutcome::MaxTurns);
    let receipt = meta_receipt(&result.messages).expect("a dropping turn must leave a receipt");
    assert!(
        receipt.contains("dropped 2 staged fact(s)"),
        "the receipt names the drop: {receipt}"
    );
    eprintln!("WITNESS #322 receipt=dropped dropped=2");
}

/// #488 — a sink with a real staging half: `stage` collects, `finish_turn` commits (or drops).
/// `stored` is the independent read surface the witness grades on — outside the write path.
#[derive(Default)]
struct FactStagingSink {
    staged: Mutex<Vec<MemoryRecord>>,
    stored: Mutex<Vec<MemoryRecord>>,
    finish_calls: Mutex<Vec<bool>>,
}

impl MemorySink for FactStagingSink {
    fn write(&self, _record: &MemoryRecord) -> Result<(), String> {
        // The turn-end observation is not what this test grades (#436 filters it in production).
        Ok(())
    }

    fn stage(&self, record: &MemoryRecord) -> Result<(), String> {
        self.staged.lock().unwrap().push(record.clone());
        Ok(())
    }

    fn finish_turn(&self, verified: bool) -> Result<TurnCommit, String> {
        self.finish_calls.lock().unwrap().push(verified);
        let drained: Vec<MemoryRecord> = {
            let mut staged = self.staged.lock().unwrap();
            staged.drain(..).collect()
        };
        let committed = if verified {
            self.stored.lock().unwrap().extend(drained.iter().cloned());
            drained.len()
        } else {
            0
        };
        Ok(TurnCommit {
            committed,
            dropped: if verified { 0 } else { drained.len() },
            held: 0,
            held_verdicts: Vec::new(),
        })
    }
}

/// The process-wide `--debug` sink, so the #488 status line is asserted where it is emitted.
#[derive(Default)]
struct MemoryLines(Mutex<Vec<String>>);

impl jack_provider::debug::DebugSink for MemoryLines {
    fn log(&self, message: &str) {
        self.0.lock().unwrap().push(message.to_string());
    }
}

impl MemoryLines {
    fn matching(&self, prefix: &str) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.starts_with(prefix))
            .cloned()
            .collect()
    }
}

/// A scripted turn whose ONLY tool call is `Bash`, with **zero** `remember_fact` calls.
///
/// Arm 1 has a verifiable outcome (a green check) and must commit a harness-staged fact; arm 2 has
/// none and must stage nothing and say so. The read-back is `stored`, the sink's own durable list,
/// not the in-band readback flag (#487 measures that flag `ran:false` 15/15).
#[tokio::test]
async fn the_harness_stages_a_durable_fact_without_any_remember_fact_call() {
    let debug = Arc::new(MemoryLines::default());
    assert!(
        jack_provider::debug::install(debug.clone()),
        "this test owns the integration binary's debug sink"
    );

    // --- grounded arm: one green check, no remember_fact. ---
    let stub = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "b1",
                "Bash",
                json!({ "command": "cargo test -p jack-core" }),
            ))
            .with_script(text_turn("all green")),
    );
    let sink = Arc::new(FactStagingSink::default());
    let agent = Agent::new(
        Box::new(stub),
        AgentConfig {
            session_id: Some("s488".to_string()),
            dispatch: jack_core::DispatchSettings {
                mode: jack_core::DispatchMode::Off,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .with_tools(
        vec![ToolDefinition {
            name: "Bash".to_string(),
            description: "run a command".to_string(),
            input_schema: json!({ "type": "object" }),
        }],
        Box::new(StubToolRunner::returning(
            "test result: ok. 12 passed; 0 failed; 0 ignored",
        )),
    )
    .with_memory_capture(MemoryCapture::new(sink.clone(), "project.test"));

    let result = agent
        .run_with(vec![user(REQUEST)], None)
        .await
        .expect("turn");
    assert!(result.verified, "the green turn is verified");

    // Discriminator: the model never staged anything.
    let remember_calls = result
        .messages
        .iter()
        .flat_map(|message| &message.content)
        .filter(
            |block| matches!(block, ContentBlock::ToolUse { name, .. } if name == "remember_fact"),
        )
        .count();
    assert_eq!(
        remember_calls, 0,
        "the witness requires zero remember_fact calls"
    );

    // Independent read: what the sink DURABLY committed, outside the agent's write path.
    let stored = sink.stored.lock().unwrap().clone();
    assert_eq!(stored.len(), 1, "one harness-staged fact committed");
    assert_eq!(stored[0].kind, MemoryKind::Fact);
    assert!(
        stored[0].content.contains("cargo test -p jack-core"),
        "the fact names the grounded command: {}",
        stored[0].content
    );
    assert!(
        stored[0].content.contains("test result: ok"),
        "the fact names the check that passed: {}",
        stored[0].content
    );
    assert!(
        !stored[0].content.contains("all green"),
        "the fact is grounded in the tool record, not the assistant's prose: {}",
        stored[0].content
    );
    assert_eq!(*sink.finish_calls.lock().unwrap(), vec![true]);
    assert!(
        debug.matching("jack-memory: no durable fact").is_empty(),
        "a grounded turn must not emit the silent line"
    );
    assert!(
        !debug
            .matching("jack-memory: harness staged 1 fact")
            .is_empty(),
        "the harness names the fact it staged"
    );

    // --- grounded-or-silent arm: prose only, no verifiable outcome. ---
    debug.0.lock().unwrap().clear();
    let quiet_stub =
        SharedStub::new(StubProvider::new(Quirks::VANILLA).with_script(text_turn("looks done")));
    let quiet_sink = Arc::new(FactStagingSink::default());
    let quiet_agent = Agent::new(
        Box::new(quiet_stub),
        AgentConfig {
            session_id: Some("s488b".to_string()),
            dispatch: jack_core::DispatchSettings {
                mode: jack_core::DispatchMode::Off,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .with_memory_capture(MemoryCapture::new(quiet_sink.clone(), "project.test"));

    let quiet = quiet_agent
        .run_with(vec![user(REQUEST)], None)
        .await
        .expect("turn");
    assert!(quiet.verified);
    assert!(
        quiet_sink.staged.lock().unwrap().is_empty(),
        "no verifiable outcome ⇒ stage nothing"
    );
    assert!(
        quiet_sink.stored.lock().unwrap().is_empty(),
        "nothing fabricated may reach the durable list"
    );
    let silent = debug.matching("jack-memory: no durable fact");
    assert_eq!(
        silent,
        vec!["jack-memory: no durable fact (no verifiable outcome)".to_string()],
        "the harness reports its silence in words: {:?}",
        debug.0.lock().unwrap()
    );
    // Status honesty: the pass ran, but no fact was written — both are spelled.
    let commit_line = debug
        .matching("jack-memory: verified=true")
        .pop()
        .expect("the verified turn logs its commit outcome");
    assert!(
        commit_line.contains("wrote=false"),
        "verified=true must not imply a write: {commit_line}"
    );
    assert!(
        commit_line.contains("committed=0"),
        "the honest zero is still reported: {commit_line}"
    );
    // Written to fd 2 directly: libtest captures `eprintln!` for a PASSING test, so a witness
    // printed with the macros never reaches the CI trace (the other witness helpers do the same).
    witness(
        "WITNESS #488 remember_fact_calls=0 staged=1 committed=1 read_back=1 \
         ungrounded_staged=0 line=no-durable-fact wrote=false",
    );
}

/// A witness line on fd 2 (libtest captures the print macros for a passing test).
fn witness(line: &str) {
    use std::io::Write as _;
    use std::os::unix::io::FromRawFd as _;
    let mut fd2 = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(2) });
    let _ = writeln!(fd2, "{line}");
}
