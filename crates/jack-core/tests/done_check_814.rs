//! #814 acceptance: a derived goal is judged by the KIND of claim it makes.
//!
//! The defect, on 0.2.2553 with #803 in: every BB84 lane still ended its trivial turns on the budget
//! footer. The brief is "read your resume file, reply fleet-report READY", and the deriver wrote its
//! two halves back as goals —
//!
//!   "The lane resume file has been read"
//!   "A fleet-report READY has been sent"
//!
//! — and the done-check refused **both**, for two different reasons that are really one:
//!
//! * the first is an **event**: the Read happened, and then the run went on and wrote something, so
//!   #600's freshness rule called the citation stale. Staleness is the right question for a *state*
//!   ("the file contains X" — a later write may invalidate it) and the wrong one for an event ("the
//!   file was read" — reading it is over; nothing later un-reads it).
//! * the second is **communicative**: the reply carries it. The deriver cited the call that sent it
//!   and classified that as a `model_assertion`, which §4 refuses by name — but the reply is a real
//!   artifact, and the one that can show a claim about the reply's own content.
//!
//! So the fix classifies each derived goal (event / communicative / state / engineering) by **code**
//! and applies the rule that matches it: an event closes on the call that performed it, whether or
//! not the run went on to write something; a communicative goal closes on a reply that carries it;
//! and state and engineering goals keep the strict rule, because for them staleness and real
//! evidence are exactly right.
//!
//! These four rows are the issue's own acceptance list. The last one is the positive control: the
//! relaxation must not switch the gate off for an ordinary engineering criterion.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use jack_core::testing::{SharedStub, StubProvider, StubToolRunner};
use jack_core::verify::{
    CriteriaDeriver, DerivedCriterion, Evidence, EvidenceConfidence, EvidenceSource,
    SpannedDeriver, TaskStatement, ToolCall, DEFAULT_MAX_REFUSALS,
};
use jack_core::{
    Agent, AgentConfig, DispatchMode, DispatchSettings, TurnObserver, TurnOutcome,
    VerificationSettings,
};
use jack_dynmem::{Effort, JudgeTransport, YesNoCheck};
use jack_provider::{
    ContentBlock, Event, Message, Origin, Quirks, Role, StopReason, ToolDefinition,
};
use serde_json::Value;

/// The issue's brief, verbatim: a read, and a reply carrying a token.
const BB84_BRIEF: &str = "read your resume file, reply fleet-report READY";

/// An ordinary coding task, for the control row.
const CODING_REQUEST: &str = "fix the bug in the parser so the tests pass";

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
        input_schema: serde_json::json!({ "type": "object" }),
    }
}

fn read(path: &str) -> Value {
    serde_json::json!({ "file_path": path })
}

fn edit(path: &str) -> Value {
    serde_json::json!({ "file_path": path, "old_string": "a", "new_string": "b" })
}

fn bash(command: &str) -> Value {
    serde_json::json!({ "command": command })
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

/// These rows are about the done-check, which runs **before** the judge and needs none: if a row
/// passes, it passed on the call log and the reply, not on a probability.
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

/// The BB84 lane's own settings: the done-check on (it is what is under test) and the relay fix
/// **off**, because the lanes that reported this ran it off.
fn settings() -> VerificationSettings {
    VerificationSettings {
        gate: true,
        confirm: true,
        pregate_tools: Vec::new(),
        done_check: true,
        // #647: the shipped refusal budget, so these rows keep the real escape shape.
        max_refusals: DEFAULT_MAX_REFUSALS,
        stop_gate_relay: false,
        // #814 itself: the switch these rows exist to exercise.
        goal_kinds: true,
        refusal_evidence: false,
        skip_verified: false,
        maintenance_paths: Vec::new(),
        ci_waiting: false,
        // #906: off, so these rows keep measuring #814 alone and not the waiting end.
        waiting_end: false,
        waiting_headless: false,
        declared_unmet: false,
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

/// The agent under test. The deriver is wrapped in the **real** [`SpannedDeriver`] so the #803
/// filter that already runs there is exercised too — an event goal must survive it, and the row
/// would be vacuous if it did not; the seam is only why the *answers* are scripted.
fn agent(provider: SharedStub, deriver: Arc<ScriptedDeriver>) -> Agent {
    Agent::new(Box::new(provider), config(settings()))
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

// --- row 1: the issue's brief ends cleanly ----------------------------------------------------

#[tokio::test]
async fn the_bb84_brief_ends_cleanly() {
    // The exact lane. Read the resume file, then reply with the token — that is the whole task, and
    // both halves are satisfied by the run. Before the fix each half was refused: the read goal for
    // a stale citation, the reply goal for being a model assertion.
    // The ordering matters: the lane reads, then WRITES its progress note, then replies. Without
    // the write the read citation would never be stale and the row would pass on today's code. The
    // reply goal cites the write (call 1) rather than the read, so the two goals fail for two
    // different reasons instead of both failing for staleness: the read goal is refused because a
    // write came after it, the reply goal because its claim is a model assertion.
    //
    // The trailing `Bash` is not decoration. #600 also refuses a completion claim whose log holds
    // "at most one real command" (`too_few_commands`), and a Read-then-Edit log is exactly one — so
    // without it this row would report a #600 steer and measure nothing the issue is about. A lane
    // that greps its resume before replying is the realistic shape and clears the bar.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "Read", read(".jack/lanes/814/resume.md")))
            .with_script(tool_turn("c1", "Edit", edit(".jack/lanes/814/resume.md")))
            .with_script(tool_turn(
                "c2",
                "Bash",
                bash("grep -c READY .jack/lanes/814/resume.md"),
            ))
            .with_script(text_turn("fleet-report READY"))
            .with_script(text_turn("fleet-report READY")),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![
        criterion("The lane resume file has been read", Some(0)),
        DerivedCriterion::claiming(
            "A fleet-report READY has been sent",
            Evidence::Observation {
                what: "the reply text".into(),
                id: 1,
                confidence: EvidenceConfidence::Inferred,
                source: EvidenceSource::ModelAssertion,
                measured: None,
            },
        ),
    ])]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver.clone())
        .run_with(vec![user(BB84_BRIEF)], Some(&recorder))
        .await
        .expect("the run completes");

    assert!(
        steers(&recorder).is_empty(),
        "both halves are satisfied, so neither steers: {:?}",
        steers(&recorder)
    );
    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "the turn concludes on its own foot instead of exhausting the budget"
    );
    assert!(
        meta_feedback(&result.messages).is_empty(),
        "no correction turn was ever needed"
    );
    let seen = deriver.seen.lock().unwrap().clone();
    assert!(
        seen[0].starts_with(BB84_BRIEF),
        "the deriver saw the lane's own brief: {seen:?}"
    );
    assert_eq!(deriver.asked(), 1, "one derivation was enough");
}

// --- row 2: an EVENT goal closes on the call, staleness notwithstanding ------------------------

#[tokio::test]
async fn a_read_goal_closes_on_the_read_even_after_later_edits() {
    // The issue's second bullet, isolated. The read happens, and then the run writes — which makes
    // the read citation "older than the last write". That is the right test for a state claim and
    // the wrong one for an event: nothing after the read can un-read the file, so the citation is
    // still exactly the evidence the goal asked for.
    // As in row 1: the `Bash` clears #600's one-real-command bar, which is a different check from
    // the staleness this row is about.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "Read", read("resume.md")))
            .with_script(tool_turn("c1", "Edit", edit("notes.md")))
            .with_script(tool_turn("c2", "Bash", bash("wc -l resume.md")))
            .with_script(text_turn("Read the resume file; notes updated."))
            .with_script(text_turn("Done.")),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion(
        "The resume file has been read",
        Some(0),
    )])]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver.clone())
        .run_with(vec![user(BB84_BRIEF)], Some(&recorder))
        .await
        .expect("the run completes");

    assert!(
        steers(&recorder).is_empty(),
        "the read is stale by #600's rule but the event still happened: {:?}",
        steers(&recorder)
    );
    assert_eq!(result.outcome, TurnOutcome::EndTurn);
    assert_eq!(deriver.asked(), 1, "it never had to be re-derived");
}

// --- row 3: a COMMUNICATIVE goal closes on the reply that carries it ---------------------------

#[tokio::test]
async fn a_reply_ready_goal_closes_on_a_final_message_containing_ready() {
    // The other half of the lane, isolated, and made harder on purpose: the criterion is a
    // `model_assertion` claim on a real call, which §4 refuses by name when the claim is about the
    // workspace. A claim about the reply's own content is not an assertion *about the workspace* —
    // the reply is the artifact, and it carries the token.
    //
    // The wording is chosen to hit the classifier's own vocabulary as well ("final reply" is a
    // REPLY_SUBJECT, "must say" a REPLY_FORM), so this row still measures the right thing whichever
    // way the kind is decided. With `stop_gate_relay` off, as it is here, #661's relay never judges
    // it against the reply — so it is red today on exactly the lane's configuration.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "Bash", bash("cat resume.md")))
            .with_script(text_turn("watched, fleet-report READY"))
            .with_script(text_turn("fleet-report READY")),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![DerivedCriterion::claiming(
        "The final reply must say fleet-report READY",
        Evidence::Observation {
            what: "the reply text".into(),
            id: 0,
            confidence: EvidenceConfidence::Inferred,
            source: EvidenceSource::ModelAssertion,
            measured: None,
        },
    )])]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver.clone())
        .run_with(vec![user(BB84_BRIEF)], Some(&recorder))
        .await
        .expect("the run completes");

    assert!(
        steers(&recorder).is_empty(),
        "the reply carries READY, so the goal is met: {:?}",
        steers(&recorder)
    );
    assert_eq!(result.outcome, TurnOutcome::EndTurn);
}

// --- row 4: POSITIVE CONTROL — an engineering goal still needs real evidence -------------------

#[tokio::test]
async fn an_engineering_goal_still_needs_real_evidence() {
    // The direction that matters most: classifying goals must not become a way to pass by saying
    // so. "the tests pass" is an engineering end-state — uncited, with a log to cite from — so it
    // is demanded exactly as #600 demanded it, and the budget is spent when the run never runs it.
    // The `Bash` is here for the same reason as in rows 1 and 2, and matters MORE in a control: a
    // Read+Edit log is one real action, so the row would otherwise be refused by #600's thin-log
    // rule and would "pass" without the refusal ever resting on the engineering criterion.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "Read", read("src/parser.rs")))
            .with_script(tool_turn("c1", "Edit", edit("src/parser.rs")))
            .with_script(tool_turn("c2", "Bash", bash("cargo build")))
            .with_script(text_turn("Done — the parser fix is in."))
            // #821/#103: every spent allowance's worth of claims (each allowance is a claim plus
            // its three refusals, and #103 hands a spent allowance back three times on a run with
            // no declared clock), so the run ends on a SPENT budget rather than an empty stream.
            .with_script(text_turn("Done."))
            .with_script(text_turn("Done."))
            .with_script(text_turn("Done."))
            .with_script(text_turn("Done."))
            .with_script(text_turn("Done."))
            .with_script(text_turn("Done."))
            .with_script(text_turn("Done."))
            .with_script(text_turn("Done."))
            .with_script(text_turn("Done."))
            .with_script(text_turn("Done."))
            .with_script(text_turn("Done."))
            .with_script(text_turn("Done."))
            .with_script(text_turn("Done."))
            .with_script(text_turn("Done."))
            .with_script(text_turn("Done."))
            .with_script(text_turn("Done.")),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion("the tests pass", None)])]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver.clone())
        .run_with(vec![user(CODING_REQUEST)], Some(&recorder))
        .await
        .expect("the run terminates");

    let steers = steers(&recorder);
    assert!(!steers.is_empty(), "the engineering goal still refuses");
    assert!(
        steers.join("\n").contains("the tests pass"),
        "the steer names it: {steers:?}"
    );
    assert!(
        matches!(result.outcome, TurnOutcome::BudgetExhausted { .. }),
        "and the budget is spent, as #600 says",
    );
    assert!(!result.verified);
}
