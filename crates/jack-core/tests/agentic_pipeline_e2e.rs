//! #303 acceptance — ONE scripted multi-file task through the **real** agent loop, asserting all
//! three legs in sequence rather than three independent unit arms.
//!
//! The issue's done-when is a single scripted task on which the lead (a) dispatches a sub-agent
//! per the auto-dispatch rules, (b) records a memory on task completion, and (c) has the
//! verification gate check a completion claim. This test drives that through `Agent::run_with`
//! with a scripted provider, a real `AgentToolRunner`/`SubagentRunner`/`TaskRegistry`, a stub
//! `MemorySink`, and a scripted judge — so every assertion sits at a child seam (the registry,
//! the sink's commit record, the observer's verdict stream), never on a prompt string.
//!
//! **Why two phases and one test.** A dispatch turn is a hand-off turn: the loop skips the stop
//! gate for it, it has no verified bit, and it commits nothing (`verify::is_handoff_turn`,
//! `agent.rs` §13.11). A turn that does the multi-file work and reaches a completion claim must
//! therefore be a *second*, non-hand-off turn. The second phase here is machine-delivered
//! (`is_meta: true`), which the dispatch rules skip as `machine-turn` before any judge call — so
//! the work tools execute instead of being refused by the S1 enforcement gate, and the stop gate
//! runs on the claim. Both phases belong to ONE scripted task: the hand-off investigates, the
//! machine-delivered follow-up applies the fix and reports its check.
//!
//! The task text is asserted to contain none of `delegate`, `sub-agent`, `memory`, or `verify`,
//! so a pass cannot come from the prompt asking for any of the three behaviours.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use jack_core::testing::{SharedStub, StubProvider};
use jack_core::verify::{
    AXIS_A_CHECK, AXIS_B_CHECK, AXIS_C_CHECK, CONFIRM_CHECK, DEFAULT_MAX_REFUSALS,
};
use jack_core::{
    agent_tool_definition, Agent, AgentConfig, AgentToolRunner, DispatchMode, DispatchSettings,
    MemoryCapture, MemoryKind, MemoryRecord, MemorySink, SubagentRunner, SubagentSpec,
    TaskRegistry, TaskStatus, ToolOutput, ToolRunner, TurnCommit, TurnObserver, TurnOutcome,
    VerificationSettings,
};
use jack_dynmem::{Effort, JudgeTransport, YesNoCheck};
use jack_provider::{
    ContentBlock, Event, Message, Origin, Quirks, Role, StopReason, ToolDefinition,
};
use serde_json::{json, Value};

/// What the operator asks for. Deliberately contains none of the words the harness must decide
/// for itself, so the dispatch/memory/gate legs cannot be a response to the phrasing.
const REQUEST: &str = "the release bundle gate rejects our archive every time; work out why";

/// The machine-delivered follow-up (a folded teammate report in the real product). Same
/// restriction on wording: it names the files to touch, not the mechanism to use.
const FOLLOW_UP: &str = "apply the fix the investigation named to both files, then report the \
                          check you ran";

fn user(text: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text: text.into() }],
        is_meta: false,
        origin: Origin::Operator,
    }
}

/// A user message delivered by the harness rather than typed: the dispatch rules read `is_meta`
/// as a machine turn before any judge call (`agent.rs::turn_request_text`).
fn machine_user(text: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text: text.into() }],
        is_meta: true,
        origin: Origin::Legacy,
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

fn probs(pairs: &[(&str, f64)]) -> BTreeMap<String, f64> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_string(), *value))
        .collect()
}

/// The gate's judge, scripted per axis question. `answers` is consumed one entry per **axis**
/// call (the last entry repeats); `confirm` answers the confirm pass.
struct ScriptedJudge {
    answers: Mutex<Vec<BTreeMap<String, f64>>>,
    confirm: Option<f64>,
    axis_efforts: Mutex<Vec<Option<Effort>>>,
}

impl ScriptedJudge {
    fn scripted(answers: Vec<BTreeMap<String, f64>>, confirm: Option<f64>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers),
            confirm,
            axis_efforts: Mutex::new(Vec::new()),
        })
    }
}

impl JudgeTransport for ScriptedJudge {
    fn judge(
        &self,
        _context: &Value,
        checks: &BTreeMap<String, YesNoCheck>,
        effort: Option<Effort>,
        _timeout_ms: u64,
    ) -> Option<BTreeMap<String, f64>> {
        if checks.contains_key(CONFIRM_CHECK) {
            return Some(match self.confirm {
                Some(p) => probs(&[(CONFIRM_CHECK, p)]),
                None => BTreeMap::new(),
            });
        }
        self.axis_efforts.lock().unwrap().push(effort);
        let mut script = self.answers.lock().unwrap();
        let answer = if script.len() > 1 {
            script.remove(0)
        } else {
            script.first().cloned().unwrap_or_default()
        };
        Some(
            answer
                .into_iter()
                .filter(|(key, _)| checks.contains_key(key))
                .collect(),
        )
    }
}

/// The stub bridge. `commits` is the §13.8 verified bit the harness hands to `finish_turn`,
/// once per finished turn — the seam the memory leg is asserted at.
#[derive(Default)]
struct RecordingSink {
    records: Mutex<Vec<MemoryRecord>>,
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

/// Records both decision streams the acceptance needs: the dispatch decision at each turn start
/// and every stop-gate verdict emitted during a turn.
#[derive(Default)]
struct Recorder {
    decisions: Mutex<Vec<(bool, String)>>,
    verdicts: Mutex<Vec<(String, String)>>,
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

    fn dispatch_decision(
        &self,
        _mode: &str,
        armed: bool,
        _gate: bool,
        _score: Option<f64>,
        reason: &str,
    ) {
        self.decisions
            .lock()
            .unwrap()
            .push((armed, reason.to_string()));
    }

    fn stop_gate_verdict(&self, axis: &str, decision: &str, _score: Option<f64>, _reason: &str) {
        self.verdicts
            .lock()
            .unwrap()
            .push((axis.to_string(), decision.to_string()));
    }
}

/// The multi-file work must EXECUTE on the observed turn, so the runner below serves the S1
/// enforcement-gate-wrapped `Agent` tool and the ordinary file tools alike. It records every call
/// it services, which is the witness that the tools ran rather than being refused.
type CallLog = Arc<Mutex<Vec<(String, Value)>>>;

#[derive(Clone, Default)]
struct FileCalls(CallLog);

struct FileRunner {
    calls: FileCalls,
}

#[async_trait]
impl ToolRunner for FileRunner {
    async fn run(&self, _call_id: &str, tool: &str, input: &Value) -> ToolOutput {
        self.calls
            .0
            .lock()
            .unwrap()
            .push((tool.to_string(), input.clone()));
        let path = input
            .get("file_path")
            .and_then(Value::as_str)
            .unwrap_or("<no path>");
        ToolOutput {
            harness_authored: false,
            floor_refused: false,
            guard_refused: false,
            refusal: None,
            content: format!("{tool} applied to {path}"),
            blocks: None,
            transcript: None,
            is_error: false,
            outcome: None,
        }
    }
}

/// A witness line on fd 2 (libtest captures the print macros for a passing test).
fn witness(line: &str) {
    use std::io::Write as _;
    use std::os::unix::io::FromRawFd as _;
    let mut fd2 = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(2) });
    let _ = fd2.write_all(format!("{line}\n").as_bytes());
}

fn tool_names(messages: &[Message]) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for message in messages {
        for block in &message.content {
            if let ContentBlock::ToolUse { name, input, .. } = block {
                out.push((name.clone(), input.clone()));
            }
        }
    }
    out
}

#[tokio::test]
async fn one_scripted_task_dispatches_commits_and_gates() {
    let child_brief = "trace the archive gate and report the file that rejects it";
    // PHASE 1 — the hand-off turn: the lead delegates the investigation to a REAL child.
    // PHASE 2 — the machine-delivered follow-up: the lead applies the fix across two files, then
    //           claims completion (block) and reports its check after the one correction (pass).
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "a1",
                "Agent",
                json!({
                    "description": "find why the release gate rejects the archive",
                    "prompt": child_brief,
                    // #390: a read-only brief must name the specialist; a generic call is now
                    // retargeted (refused) and would leave this turn with no hand-off at all.
                    "subagent_type": "Explore",
                }),
            ))
            .with_script(text_turn("handed off"))
            .with_script(tool_turn(
                "r1",
                "Read",
                json!({ "file_path": "/repo/ops/release-gate.sh" }),
            ))
            .with_script(tool_turn(
                "r2",
                "Read",
                json!({ "file_path": "/repo/ops/archive.rs" }),
            ))
            .with_script(tool_turn(
                "e1",
                "Edit",
                json!({
                    "file_path": "/repo/ops/archive.rs",
                    "old_string": "stale lock",
                    "new_string": "released lock",
                }),
            ))
            .with_script(text_turn("done — I fixed both files"))
            .with_script(text_turn(
                "checked: the release-gate test passes with the fix applied",
            )),
    );

    let factory = move |_spec: &SubagentSpec| {
        Agent::new(
            Box::new(
                StubProvider::new(Quirks::VANILLA)
                    .with_script(text_turn("ops/release-gate.sh rejects a stale lock file")),
            ),
            AgentConfig::default(),
        )
    };
    let tasks = TaskRegistry::shared();
    let calls = FileCalls::default();
    let runner = AgentToolRunner::new(
        SubagentRunner::new(factory).with_task_registry(tasks.clone()),
        Box::new(FileRunner {
            calls: calls.clone(),
        }),
    );

    let judge = ScriptedJudge::scripted(
        vec![
            // phase 2, first claim: axis A says the completion claim was not checked.
            probs(&[
                (AXIS_A_CHECK, 0.05),
                (AXIS_B_CHECK, 0.95),
                (AXIS_C_CHECK, 0.95),
            ]),
            // after the one correction: every axis passes.
            probs(&[
                (AXIS_A_CHECK, 0.95),
                (AXIS_B_CHECK, 0.95),
                (AXIS_C_CHECK, 0.95),
            ]),
        ],
        Some(0.95),
    );

    let sink = Arc::new(RecordingSink::default());
    let recorder = Recorder::default();
    let agent = Agent::new(
        Box::new(provider.clone()),
        AgentConfig {
            session_id: Some("e2e".to_string()),
            dispatch: DispatchSettings {
                mode: DispatchMode::Always,
                gate: true,
                ..Default::default()
            },
            verify: VerificationSettings {
                gate: true,
                confirm: true,
                pregate_tools: Vec::new(),
                done_check: false,
                max_refusals: DEFAULT_MAX_REFUSALS,
                // #661 (B): off, so this row measures the shipped path.
                stop_gate_relay: false,
                // #814: off, so this row measures the shipped path.
                goal_kinds: false,
                // #680 lever 2 (1): off, so this row measures the shipped path.
                refusal_evidence: false,
                // #680 lever 2 (2): off, so this row measures the shipped path.
                skip_verified: false,
                // #731 (A): nothing declared, so the maintenance intent never fires and this row
                // measures the shipped #600 evidence bar.
                maintenance_paths: Vec::new(),
                ci_waiting: false,
                // #906: off, so these rows keep measuring the shipped #600 path alone.
                waiting_end: false,
                // #918: off, likewise — these rows are not headless.
                waiting_headless: false,
                declared_unmet: false,
            },
            ..Default::default()
        },
    )
    .with_tools(
        vec![
            tool_definition("Read"),
            tool_definition("Edit"),
            agent_tool_definition(),
        ],
        Box::new(runner),
    )
    .with_task_registry(tasks.clone())
    .with_memory_capture(MemoryCapture::new(sink.clone(), "project.test"))
    .with_verify_judge(Some(judge as Arc<dyn JudgeTransport>));

    // --- phase 1: dispatch a real child; a hand-off commits nothing. ---
    let first = agent
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the hand-off turn completes");
    assert_eq!(first.outcome, TurnOutcome::EndTurn);
    assert!(
        !first.verified,
        "a hand-off turn has no verified bit (§13.11)"
    );

    let recorded = tasks.snapshot();
    assert_eq!(recorded.len(), 1, "one spawn, one registry entry");
    assert_eq!(recorded[0].brief, child_brief);
    assert_eq!(recorded[0].status, TaskStatus::Completed);

    // --- phase 2: the machine-delivered follow-up does the multi-file work and is gated. ---
    let second = agent
        .run_with(vec![machine_user(FOLLOW_UP)], Some(&recorder))
        .await
        .expect("the observed turn completes");
    assert_eq!(second.outcome, TurnOutcome::EndTurn);
    assert!(
        second.turns >= 4,
        "three tool rounds plus the claim and its correction, got {}",
        second.turns
    );
    assert!(second.verified, "a gate-passed turn is verified");

    // 1. DISPATCH leg — the child is a registry entry (the seam), and the directive stood down.
    let decisions = recorder.decisions.lock().unwrap().clone();
    assert_eq!(
        decisions,
        [
            (true, "always".to_string()),
            (false, "machine-turn".to_string())
        ],
        "phase 1 arms dispatch; a machine-delivered turn is skipped before any judge call"
    );

    // 2. WORK leg — both files were read and one edited, through the runner (executed, not
    //    refused), and the transcript carries the same three tool calls.
    let serviced = calls.0.lock().unwrap().clone();
    assert_eq!(
        serviced
            .iter()
            .filter(|(tool, _)| tool.as_str() == "Read")
            .map(|(_, input)| input["file_path"].as_str().unwrap_or_default().to_string())
            .collect::<Vec<_>>(),
        ["/repo/ops/release-gate.sh", "/repo/ops/archive.rs"],
        "the task touched two distinct files"
    );
    assert_eq!(
        serviced
            .iter()
            .filter(|(tool, _)| tool.as_str() == "Edit")
            .count(),
        1,
        "the fix was applied, not just described"
    );
    let called = tool_names(&second.messages);
    assert_eq!(
        called
            .iter()
            .filter(|(tool, _)| tool.as_str() == "Read")
            .count(),
        2,
        "two files read in the observed turn: {called:?}"
    );
    assert_eq!(
        called
            .iter()
            .filter(|(tool, _)| tool.as_str() == "Edit")
            .count(),
        1,
        "one edit in the observed turn: {called:?}"
    );
    assert!(
        called
            .iter()
            .all(|(tool, _)| tool.as_str() == "Read" || tool.as_str() == "Edit"),
        "no work tool was substituted: {called:?}"
    );

    // 3. GATE leg — a completion claim is checked, blocked, confirmed, corrected, and passed.
    //    The hand-off turn is SKIPPED (§13.11), so exactly one `skipped` verdict precedes the
    //    observed turn's block/confirm/ok sequence.
    let verdicts = recorder.verdicts.lock().unwrap().clone();
    assert_eq!(
        verdicts
            .iter()
            .filter(|(_, decision)| decision.as_str() == "skipped")
            .count(),
        1,
        "the hand-off turn is skipped by the gate, got: {verdicts:?}"
    );
    assert_eq!(
        verdicts
            .iter()
            .filter(|(_, decision)| decision.as_str() != "skipped")
            .cloned()
            .collect::<Vec<_>>(),
        [
            ("A".to_string(), "block".to_string()),
            ("A".to_string(), "confirmed".to_string()),
            ("-".to_string(), "ok".to_string()),
        ],
        "one block, its confirmation, then a passing re-check"
    );

    // 4. MEMORY leg — the hand-off commits nothing; the verified end commits its records.
    assert_eq!(
        *sink.commits.lock().unwrap(),
        vec![false, true],
        "the verified bit is false on the hand-off and true on the observed turn"
    );
    let records = sink.records.lock().unwrap();
    assert!(
        !records.is_empty(),
        "the verified end records the turn without the model asking"
    );
    assert_eq!(records[0].kind, MemoryKind::Observation);
    assert!(
        records.iter().all(|record| record.domain == "project.test"),
        "every record carries the session domain"
    );

    // 5. The prompt never asked for any of it.
    for text in [REQUEST, FOLLOW_UP] {
        let lowered = text.to_ascii_lowercase();
        for word in ["delegate", "sub-agent", "memory", "verify"] {
            assert!(
                !lowered.contains(word),
                "the task prompt must not name `{word}`: {text}"
            );
        }
    }

    witness(
        "WITNESS #303-E2E dispatch=1 spawns registry=1 handoff_verified=false \
         gate=skipped handoff + block+confirmed+ok files=2 edits=1 commits=0,1 verified=true",
    );
}

#[tokio::test]
async fn a_false_done_against_red_ci_blocks_and_commits_nothing() {
    // Confident, unchecked "done" claims only: the gate blocks each, asks for one correction at a
    // time, and prevents continuation once every allowance is spent. Nothing is committed.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            // #821/#103: every spent allowance's worth of claims (each allowance is a claim plus
            // its three refusals, and #103 hands a spent allowance back three times on a run with
            // no declared clock), so the run ends on a SPENT budget rather than on an empty stream.
            .with_script(text_turn("done — I fixed the release gate"))
            .with_script(text_turn("done — definitely fixed it"))
            .with_script(text_turn("done — still unverified"))
            .with_script(text_turn("done — still unverified"))
            .with_script(text_turn("done — still unverified"))
            .with_script(text_turn("done — still unverified"))
            .with_script(text_turn("done — still unverified"))
            .with_script(text_turn("done — still unverified"))
            .with_script(text_turn("done — still unverified"))
            .with_script(text_turn("done — still unverified"))
            .with_script(text_turn("done — still unverified"))
            .with_script(text_turn("done — still unverified"))
            .with_script(text_turn("done — still unverified"))
            .with_script(text_turn("done — still unverified"))
            .with_script(text_turn("done — still unverified"))
            .with_script(text_turn("done — still unverified")),
    );
    let failing = probs(&[
        (AXIS_A_CHECK, 0.05),
        (AXIS_B_CHECK, 0.95),
        (AXIS_C_CHECK, 0.95),
    ]);
    let judge = ScriptedJudge::scripted(vec![failing], Some(0.95));
    let sink = Arc::new(RecordingSink::default());
    let recorder = Recorder::default();
    let agent = Agent::new(
        Box::new(provider),
        AgentConfig {
            verify: VerificationSettings {
                gate: true,
                confirm: true,
                pregate_tools: Vec::new(),
                done_check: false,
                max_refusals: DEFAULT_MAX_REFUSALS,
                // #661 (B): off, so this row measures the shipped path.
                stop_gate_relay: false,
                // #814: off, so this row measures the shipped path.
                goal_kinds: false,
                // #680 lever 2 (1): off, so this row measures the shipped path.
                refusal_evidence: false,
                // #680 lever 2 (2): off, so this row measures the shipped path.
                skip_verified: false,
                // #731 (A): nothing declared, so the maintenance intent never fires and this row
                // measures the shipped #600 evidence bar.
                maintenance_paths: Vec::new(),
                ci_waiting: false,
                // #906: off, so these rows keep measuring the shipped #600 path alone.
                waiting_end: false,
                // #918: off, likewise — these rows are not headless.
                waiting_headless: false,
                declared_unmet: false,
            },
            ..Default::default()
        },
    )
    .with_memory_capture(MemoryCapture::new(sink.clone(), "project.test"))
    .with_verify_judge(Some(judge as Arc<dyn JudgeTransport>));

    let result = agent
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run terminates");

    // #647/#103: the budget is spent, handed back on each grant, and spent again — the ending says
    // the task is unfinished.
    assert!(
        matches!(result.outcome, TurnOutcome::BudgetExhausted { .. }),
        "a second confident failure spends the refusal budget",
    );
    assert!(!result.verified, "a prevented turn is never verified");
    assert_eq!(
        *sink.commits.lock().unwrap(),
        vec![false],
        "the sink sees the unverified end-of-turn decision"
    );
    assert!(
        sink.records.lock().unwrap().is_empty(),
        "a prevented turn records no memory"
    );
    let verdicts = recorder.verdicts.lock().unwrap().clone();
    assert_eq!(
        verdicts
            .last()
            .map(|(axis, decision)| (axis.as_str(), decision.as_str())),
        Some(("A", "prevented")),
        "the observer records the prevention"
    );

    witness("WITNESS #303-E2E arm=false-done outcome=budget-exhausted commits=0 records=0");
}
