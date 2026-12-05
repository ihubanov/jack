//! #803 acceptance: an acceptance criterion satisfied by an ABSENCE is never demanded as evidence.
//!
//! The defect. The goal/acceptance extractor read prose about how the *previous* run executed and
//! turned it into criteria no run can ever satisfy:
//!
//!   "The work was carried out in a single direct thread, with no graph subtasks spawned"
//!   "No background agents were launched during the run"
//!   "No TodoWrite fan-outs were issued"
//!   "Steps were executed sequentially rather than in parallel fan-out"
//!
//! No tool call can cite that a subtask was NOT spawned: the log of a run that spawned none looks,
//! call for call, exactly like a log that never looked. The deriver therefore answered `evidence:
//! null` on every one, [`check_citations`] refused every one with "no tool call was cited", the
//! refusal budget burned out, and the turn ended EMPTY on "a budget this run needed was spent".
//!
//! The fix under test has three halves, and these rows drive all three through the **real** agent
//! loop: [`is_self_evident`]'s keyword test, [`keep_provable`]'s output filter inside
//! [`SpannedDeriver`], and the `prove_goal` guard that forgives a cited-but-failed one. The
//! prompt half rides in [`DERIVE_INSTRUCTION`] and is asserted as text, because that is all it is.
//!
//! The deriver is scripted throughout, so each row asserts the *loop's* decision rather than a
//! model's reliability on the day — which is the whole point of the seam being provider-shaped.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use jack_core::testing::{SharedStub, StubProvider, StubToolRunner};
use jack_core::verify::{
    CriteriaDeriver, DerivedCriterion, SpannedDeriver, TaskStatement, ToolCall,
    DEFAULT_MAX_REFUSALS,
};
use jack_core::{
    Agent, AgentConfig, DispatchMode, DispatchSettings, TurnObserver, TurnOutcome,
    VerificationSettings,
};
use jack_dynmem::{Effort, JudgeTransport, YesNoCheck};
use jack_provider::{ContentBlock, Event, Message, Quirks, Role, StopReason, ToolDefinition};
use serde_json::Value;

/// The brief shape from the issue: prose that describes how the PRIOR run executed.
const EXECUTION_SHAPED_REQUEST: &str =
    "we ran this in a single thread with no subtasks and no fan-out; the parser fix is done";

/// An ordinary coding task with nothing to say about process.
const CODING_REQUEST: &str = "fix the bug in the parser so the tests pass";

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
        input_schema: serde_json::json!({ "type": "object" }),
    }
}

fn bash(command: &str) -> Value {
    serde_json::json!({ "command": command })
}

fn edit(path: &str) -> Value {
    serde_json::json!({ "file_path": path, "old_string": "a", "new_string": "b" })
}

fn text_of(message: &Message) -> String {
    message
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The harness feedback turns this run inserted — never the user's own words.
fn meta_feedback(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter(|message| message.is_meta && message.role == Role::User)
        .map(text_of)
        .collect()
}

fn criterion(text: &str, evidence: Option<usize>) -> DerivedCriterion {
    DerivedCriterion::citing(text, evidence)
}

// --- a judge that never decides any of these rows --------------------------------------------

/// The rows are about the done-check, which runs **before** the judge and needs none: if a row
/// passes, it passed on the call log, not on a probability.
struct PermissiveJudge;

impl JudgeTransport for PermissiveJudge {
    fn judge(
        &self,
        _context: &Value,
        checks: &BTreeMap<String, YesNoCheck>,
        _effort: Option<Effort>,
        _timeout_ms: u64,
    ) -> Option<BTreeMap<String, f64>> {
        Some(checks.keys().map(|key| (key.clone(), 0.95)).collect())
    }
}

// --- the scripted deriver: what a model would answer, per done-claim -------------------------

/// Answers one scripted derivation per done-claim (the last repeats when the script runs out).
///
/// The #803 shapes are re-derived at every claim on purpose: the brief keeps saying "no fan-out",
/// so a model keeps reading it back, which is exactly the loop the issue reports.
struct ScriptedDeriver {
    answers: Mutex<Vec<Option<Vec<DerivedCriterion>>>>,
    seen: Mutex<Vec<String>>,
}

impl ScriptedDeriver {
    fn scripted(answers: Vec<Option<Vec<DerivedCriterion>>>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers),
            seen: Mutex::new(Vec::new()),
        })
    }

    fn asked(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

impl CriteriaDeriver for ScriptedDeriver {
    fn derive(
        &self,
        request: &str,
        _task: &TaskStatement,
        calls: &[ToolCall],
    ) -> Option<Vec<DerivedCriterion>> {
        self.seen
            .lock()
            .unwrap()
            .push(format!("{request}|{}calls", calls.len()));
        let mut answers = self.answers.lock().unwrap();
        if answers.len() > 1 {
            answers.remove(0)
        } else {
            answers.first().cloned().unwrap_or(None)
        }
    }
}

// --- harness ---------------------------------------------------------------------------------

#[derive(Default)]
struct Recorder {
    verdicts: Mutex<Vec<(String, String, String)>>,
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

    fn stop_gate_verdict(&self, axis: &str, decision: &str, _score: Option<f64>, reason: &str) {
        self.verdicts.lock().unwrap().push((
            axis.to_string(),
            decision.to_string(),
            reason.to_string(),
        ));
    }
}

fn done_check_settings() -> VerificationSettings {
    VerificationSettings {
        gate: true,
        confirm: true,
        pregate_tools: Vec::new(),
        done_check: true,
        // #647: the shipped refusal budget, so these rows keep the real escape shape.
        max_refusals: DEFAULT_MAX_REFUSALS,
        // #661 (B), #680 and #814 off: these rows measure the #600/#609 done-check alone.
        stop_gate_relay: false,
        goal_kinds: false,
        refusal_evidence: false,
        skip_verified: false,
        maintenance_paths: Vec::new(),
    }
}

fn config(settings: VerificationSettings) -> AgentConfig {
    AgentConfig {
        verify: settings,
        // #600's reason, unchanged: stand auto-dispatch down so a tool call executes here and the
        // row measures the done-check rather than the dispatcher.
        dispatch: DispatchSettings {
            mode: DispatchMode::Off,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// The agent under test. The deriver is wrapped in the **real** [`SpannedDeriver`], unlike #600's
/// rows, because the filter this issue adds lives inside it and must be exercised on the shipped
/// path — the seam is only why the *answers* are scripted.
fn agent(provider: SharedStub, deriver: Arc<ScriptedDeriver>) -> Agent {
    Agent::new(Box::new(provider), config(done_check_settings()))
        .with_tools(
            vec![
                tool_definition("Bash"),
                tool_definition("Edit"),
                tool_definition("Read"),
            ],
            Box::new(StubToolRunner::returning("ok")),
        )
        .with_verify_judge(Some(Arc::new(PermissiveJudge) as Arc<dyn JudgeTransport>))
        .with_criteria_deriver(Some(Arc::new(SpannedDeriver::new(
            deriver as Arc<dyn CriteriaDeriver>,
        )) as Arc<dyn CriteriaDeriver>))
}

/// The reasons the done-check gave for steering this run.
fn steers(recorder: &Recorder) -> Vec<String> {
    recorder
        .verdicts
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, decision, _)| decision == "block")
        .map(|(_, _, reason)| reason.clone())
        .collect()
}

/// The `prevented` observations: the axis and the reason the loop refused to conclude.
fn prevented(recorder: &Recorder) -> Vec<(String, String)> {
    recorder
        .verdicts
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, decision, _)| decision == "prevented")
        .map(|(axis, _, reason)| (axis.clone(), reason.clone()))
        .collect()
}

// --- row 1: a brief about execution shape does not spawn unprovable criteria -----------------

#[tokio::test]
async fn a_brief_about_execution_shape_does_not_spawn_negative_criteria() {
    // The issue's report, in miniature. The deriver answers the four absence/process criteria and
    // NOTHING else — every one of them is prose the brief itself contains, and no call in the log
    // could ever show any of them. Before the fix this was four `NoEvidence` items per claim, the
    // budget burned out, and the turn ended EMPTY.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "Bash", bash("cat src/parser.rs")))
            .with_script(tool_turn("c1", "Edit", edit("src/parser.rs")))
            .with_script(text_turn("Done — the parser fix is in."))
            .with_script(text_turn("Done.")),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![
        criterion(
            "The work was carried out in a single direct thread, with no graph subtasks spawned",
            None,
        ),
        criterion("No background agents were launched during the run", None),
        criterion("No TodoWrite fan-outs were issued", None),
        criterion(
            "Steps were executed sequentially rather than in parallel fan-out",
            None,
        ),
    ])]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver.clone())
        .run_with(vec![user(EXECUTION_SHAPED_REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    assert!(
        steers(&recorder).is_empty(),
        "nothing in these criteria can be cited, so nothing is refused: {:?}",
        steers(&recorder)
    );
    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "the turn concludes instead of exhausting the budget"
    );
    assert!(
        meta_feedback(&result.messages).is_empty(),
        "no steer was ever inserted"
    );
    // The brief reached the deriver intact, so the row is not vacuous about which task was read.
    let seen = deriver.seen.lock().unwrap().clone();
    assert!(
        seen[0].starts_with(EXECUTION_SHAPED_REQUEST),
        "the deriver saw the run's opening request: {seen:?}"
    );
}

// --- row 2: a cited absence criterion that fails is forgiven, a real one is not ----------------

#[tokio::test]
async fn a_cited_absence_criterion_does_not_burn_the_budget() {
    // The subtler shape. The model DOES cite a call for "no fan-out" — an arbitrary one, which is
    // the usual behaviour — and that call then goes stale or fails. Because the deriver cites, the
    // uncited filter leaves it alone, so it survives to the checker and must be forgiven there.
    //
    // The log is two real actions; the second writes, so the first is stale the moment it is
    // written. Citing call 0 is therefore a stale citation by construction.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "Bash", bash("git log --oneline -5")))
            .with_script(tool_turn("c1", "Edit", edit("src/parser.rs")))
            .with_script(text_turn("Done — the parser fix is in."))
            .with_script(text_turn("Done.")),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion(
        "No fan-out was used; the run was sequential",
        Some(0),
    )])]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver.clone())
        .run_with(vec![user(EXECUTION_SHAPED_REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    assert!(
        steers(&recorder).is_empty(),
        "a stale citation on an absence criterion is not a fault: {:?}",
        steers(&recorder)
    );
    assert_eq!(result.outcome, TurnOutcome::EndTurn);
    assert_eq!(
        deriver.asked(),
        1,
        "one derivation was enough — the criterion never blocked"
    );
}

// --- row 3: POSITIVE CONTROL — an uncited real end-state criterion still refuses ---------------

#[tokio::test]
async fn an_uncited_real_criterion_still_refuses_alongside_the_absence_ones() {
    // The conservative direction that matters most: dropping an absence criterion must not switch
    // the gate off for a real one beside it. "the tests pass" is a measurable end-state and is
    // demanded exactly as before — it steers.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "Bash", bash("cat src/parser.rs")))
            .with_script(tool_turn("c1", "Edit", edit("src/parser.rs")))
            .with_script(text_turn("Done — the parser fix is in."))
            // The steer lands and the run claims done again, still never running the suite.
            .with_script(text_turn("Done.")),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![
        criterion("No background agents were launched", None),
        criterion("the tests pass", None),
    ])]);
    let recorder = Recorder::default();
    // The `SpannedDeriver` filters on the task's own text, and `CODING_REQUEST` states "the tests
    // pass" verbatim, so the real criterion survives to the checker — which is the point.
    let result = agent(provider, deriver.clone())
        .run_with(vec![user(CODING_REQUEST)], Some(&recorder))
        .await
        .expect("the run terminates");

    let steers = steers(&recorder);
    assert!(!steers.is_empty(), "the real criterion still refuses");
    let joined = steers.join("\n");
    assert!(
        joined.contains("the tests pass"),
        "the steer names the real criterion: {joined}"
    );
    assert!(
        !joined.contains("background agents"),
        "the absence criterion is not demanded: {joined}"
    );
    // It is refused at each claim and the budget is spent at the end — unchanged #600 behaviour
    // for a criterion that really is unverified.
    assert_eq!(result.outcome, TurnOutcome::BudgetExhausted);
    assert!(!result.verified);
}

// --- row 4: POSITIVE CONTROL — a spent budget on a genuinely unprovable item ends honestly -----

#[tokio::test]
async fn a_spent_budget_still_reports_rather_than_passing() {
    // The second direction of the same control. A derivation of ONLY absence criteria retires the
    // #651 end-state arm (it answered `Some(vec![])`, not `None`), so nothing refuses it — but the
    // turn must still be recorded honestly and must not be given a steer it never needed.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "Bash", bash("cat src/parser.rs")))
            .with_script(tool_turn("c1", "Edit", edit("src/parser.rs")))
            .with_script(text_turn("Done — done in one thread, no fan-out.")),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion(
        "Steps were executed sequentially rather than in parallel fan-out",
        None,
    )])]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver.clone())
        .run_with(vec![user(CODING_REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    assert!(steers(&recorder).is_empty(), "{:?}", steers(&recorder));
    assert!(
        prevented(&recorder).is_empty(),
        "nothing was prevented, so no budget was spent: {:?}",
        prevented(&recorder)
    );
    assert_eq!(result.outcome, TurnOutcome::EndTurn);
}
