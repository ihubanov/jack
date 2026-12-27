//! #805 acceptance: a final report tags every figure it did not measure, and one quantity stated
//! two incompatible ways is caught before the run concludes.
//!
//! The defect, from the x-downloads session review: one closing report gave the same quantity three
//! ways — "240 GB on disk", a `du -hs` "224G", "371 GB logical" — reconciled none of them, shipped a
//! count it had itself said was double-counted, and put an unverified table under one blanket
//! "unverified" footer. The footer is the weaker defect: it disclaims the prose *as a whole*, so a
//! reader cannot tell which figure was read off a tool and which was remembered. The unreconciled
//! quantity is the dangerous one: two numbers for one thing means at most one is right, and the
//! reader is handed the choice.
//!
//! The three rows are the issue's acceptance list, driven through the **real** agent loop so the
//! assertion is about the loop's decision and not a module's return value:
//!
//! * a measured number is left unmarked (rows 1) — marking it would teach a reader to distrust a
//!   figure that was read off a tool;
//! * a carried number is marked, including one the report presents as measured (row 2);
//! * two values for one quantity steer exactly one extra turn, and the steer quotes both figures
//!   (row 3).
//!
//! The judge is scripted throughout. Extraction and measurement are the code under test; the one
//! thing a regex cannot decide — whether a pair genuinely contradicts — is the judge's, so a row
//! must control it rather than depend on a model's reliability on the day.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use jack_core::testing::{SharedStub, StubProvider, StubToolRunner};
use jack_core::verify::ToolCall;
use jack_core::{
    evidence_tag, Agent, AgentConfig, DispatchMode, DispatchSettings, TurnObserver, TurnOutcome,
    VerificationSettings,
};
use jack_dynmem::{Effort, JudgeTransport, YesNoCheck};
use jack_provider::{
    ContentBlock, Event, Message, Origin, Quirks, Role, StopReason, ToolDefinition,
};
use serde_json::Value;

const REQUEST: &str = "summarise the archive work for the operator";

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

fn tool_turn(id: &str, name: &str) -> Vec<Event> {
    vec![
        Event::ToolCallDelta {
            id: id.into(),
            name: Some(name.into()),
            arguments_json: serde_json::json!({ "command": "du -sh archive" }).to_string(),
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

/// The assistant's closing report, as it leaves the process.
fn report(messages: &[Message]) -> String {
    messages
        .iter()
        .rfind(|message| message.role == Role::Assistant)
        .map(text_of)
        .unwrap_or_default()
}

// --- the judge: scripted on the contradiction question --------------------------------------

/// Answers the contradiction check with one fixed probability, and counts the asks so a row can
/// assert the latch holds (asked at most once per run).
struct ContradictionJudge {
    probability: f64,
    asked: Mutex<usize>,
}

impl ContradictionJudge {
    fn saying(probability: f64) -> Arc<Self> {
        Arc::new(Self {
            probability,
            asked: Mutex::new(0),
        })
    }

    fn asked(&self) -> usize {
        *self.asked.lock().unwrap()
    }
}

impl JudgeTransport for ContradictionJudge {
    fn judge(
        &self,
        _context: &Value,
        checks: &BTreeMap<String, YesNoCheck>,
        _effort: Option<Effort>,
        _timeout_ms: u64,
    ) -> Option<BTreeMap<String, f64>> {
        *self.asked.lock().unwrap() += 1;
        Some(
            checks
                .keys()
                .map(|key| (key.clone(), self.probability))
                .collect(),
        )
    }
}

// --- harness ---------------------------------------------------------------------------------

#[derive(Default)]
struct Recorder;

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
}

fn settings() -> VerificationSettings {
    VerificationSettings {
        // The rows measure the evidence tag alone, so the done-check and its gate stand down.
        gate: false,
        confirm: false,
        pregate_tools: Vec::new(),
        done_check: false,
        ..Default::default()
    }
}

fn agent(provider: SharedStub, result: &str, judge: Arc<ContradictionJudge>) -> Agent {
    Agent::new(
        Box::new(provider),
        AgentConfig {
            verify: settings(),
            // #805 is headless-only: an interactive reader can ask where a number came from.
            dispatch: DispatchSettings {
                mode: DispatchMode::Off,
                headless: true,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .with_tools(
        vec![tool_definition("Bash")],
        Box::new(StubToolRunner::returning(result)),
    )
    .with_verify_judge(Some(judge as Arc<dyn JudgeTransport>))
    .with_evidence_tag(true)
}

// --- row 1: a number this run measured is left unmarked --------------------------------------

#[tokio::test]
async fn a_number_a_tool_reported_is_left_untagged() {
    // The `du -sh` output IS this run's evidence for 224G, so the figure is measured and carries no
    // mark. Marking it would be the cheap error in the expensive direction: a reader taught to
    // distrust a number that was read off a tool stops trusting the tags altogether.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "Bash"))
            .with_script(text_turn("The archive is 224 GB on disk.")),
    );
    let judge = ContradictionJudge::saying(0.9);
    let result = agent(provider, "224G\tarchive", judge.clone())
        .run_with(vec![user(REQUEST)], Some(&Recorder))
        .await
        .expect("the run completes");

    assert_eq!(result.outcome, TurnOutcome::EndTurn);
    let closing = report(&result.messages);
    assert!(
        closing.contains("224 GB"),
        "the report still states the figure: {closing}"
    );
    assert!(
        !closing.contains("~224"),
        "a measured figure is not marked: {closing}"
    );
    // No contradiction, so nothing was asked and nothing was steered.
    assert_eq!(judge.asked(), 0, "one figure cannot contradict itself");
    assert!(
        meta_feedback(&result.messages).is_empty(),
        "no steer was inserted"
    );
}

// --- row 2: a carried number presented as measured is marked ---------------------------------

#[tokio::test]
async fn a_number_the_run_did_not_measure_is_tagged_carried() {
    // The report states 371 GB logical, which appears in NO tool result of this run — it was
    // remembered. It is presented with the same confidence as the measured 224G, and only the mark
    // separates them.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "Bash"))
            .with_script(text_turn(
                "The archive is 224 GB on disk and 371 GB logical.",
            ))
            // Two sizes for two quantities DO contradict, so this row also steers: the third turn
            // is the model's answer to the steer, and it restates both figures so the marks can be
            // asserted on the reply that actually leaves the process.
            .with_script(text_turn(
                "To be precise: 224 GB on disk, and 371 GB logical.",
            )),
    );
    let judge = ContradictionJudge::saying(0.9);
    let result = agent(provider, "224G\tarchive", judge)
        .run_with(vec![user(REQUEST)], Some(&Recorder))
        .await
        .expect("the run completes");

    assert_eq!(result.outcome, TurnOutcome::EndTurn);
    let closing = report(&result.messages);
    assert!(
        closing.contains("~371 GB"),
        "the carried figure is marked: {closing}"
    );
    assert!(
        !closing.contains("~224"),
        "the measured figure beside it is not: {closing}"
    );
}

// --- row 3: one quantity stated twice steers exactly one extra turn ---------------------------

#[tokio::test]
async fn two_values_for_one_quantity_steer_one_correction_turn() {
    // The issue's own shape. 240 GB and 224 GB are both sizes, so the code narrows the report to
    // that ONE candidate pair; the judge settles whether it is really a contradiction and says yes.
    // The loop therefore spends exactly one more turn, and the steer quotes both figures back.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "Bash"))
            .with_script(text_turn("240 GB on disk, against 224 GB reported by du."))
            .with_script(text_turn("Correcting: the archive is 224 GB on disk.")),
    );
    let judge = ContradictionJudge::saying(0.95);
    let result = agent(provider, "224G\tarchive", judge.clone())
        .run_with(vec![user(REQUEST)], Some(&Recorder))
        .await
        .expect("the run completes");

    assert_eq!(result.outcome, TurnOutcome::EndTurn);
    let feedback = meta_feedback(&result.messages);
    assert_eq!(feedback.len(), 1, "exactly one steer: {feedback:?}");
    assert!(
        feedback[0].contains("240 GB") && feedback[0].contains("224 GB"),
        "the steer quotes both figures: {}",
        feedback[0]
    );
    // The correction turn's answer is the one that leaves the process.
    assert!(
        report(&result.messages).contains("224 GB on disk"),
        "the run ends on the model's reconciled report"
    );
    // Asked once, steered once: a model that ignored it still ends on its own numbers.
    assert_eq!(judge.asked(), 1, "the latch holds the judge to one ask");
}

// --- the pair the code alone would get wrong, and the mechanism for it -----------------------

/// #805's one decision is a judge call, so the code's own narrowing is the half worth pinning here:
/// without it the judge would be asked about every pair of sizes in a report.
#[test]
fn the_code_narrows_to_one_candidate_pair_before_the_judge_is_asked() {
    let calls: Vec<ToolCall> = Vec::new();
    let results: Vec<String> = vec!["224G\tarchive".to_string()];
    let claims = evidence_tag::classify("240 GB on disk against 224 GB by du", &results);
    let pair = evidence_tag::first_contradiction(&claims).expect("one pair");
    assert_eq!(pair.0.raw.trim(), "240 GB");
    assert_eq!(pair.1.raw.trim(), "224 GB");
    // And the measured one of the two is the figure the tool actually printed.
    assert!(
        claims
            .iter()
            .any(|claim| claim.measured && claim.raw.contains("224")),
        "224 GB is the measured figure: {:?}",
        claims
            .iter()
            .map(|c| (&c.raw, c.measured))
            .collect::<Vec<_>>()
    );
    assert!(calls.is_empty());
}
