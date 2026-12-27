//! #738 acceptance: a turn must finish doable work, ask plainly when it cannot, and never print
//! stop-gate jargon in the footer.
//!
//! The operator's report (2026-12-21, 0.2.4859): "I thought we already made it one of the main
//! agent's duties to make sure these limits are handled gracefully, and if it's really blocked on
//! something, to tell the user, not show these stupid warnings that mean nothing to a normal user
//! and don't say what can be done next."
//!
//! Seen: an answer ended with a "Left unverified: …" section — two checks the agent could have run
//! itself — and the footer then showed the `WaitingOn::Outstanding` sentence from
//! `crates/jack-core/src/stop.rs`: "the turn ended with work still outstanding; nothing was put to
//! anyone and no watcher is armed, so it resumes on the next prompt".
//!
//! Three rows, and they are the acceptance:
//!
//! * **(a) doable work must not end the turn** — a reply that leaves a runnable check unverified is
//!   continued so the turn runs it (#442: a budget never stops the job);
//! * **(b) a really blocked turn must say so plainly** — the assistant's own text names what is
//!   blocked, why, and the one thing the user can do;
//! * **(c) the footer never carries the stop-gate vocabulary** — no "nothing was put to anyone", no
//!   "watcher is armed", no "outstanding", no "no correction round was spent on it".
//!
//! All three drive the **real** agent loop through the [`StubProvider`] fixture model and the real
//! [`SpannedDeriver`], as #803's, #898's and #906's rows do. The fixture model is scripted so the
//! answers are not a model's reliability on the day — what is measured is the harness, not the
//! model.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use jack_core::testing::{SharedStub, StubProvider, StubToolRunner};
use jack_core::verify::{
    CriteriaDeriver, DerivedCriterion, SpannedDeriver, TaskStatement, ToolCall,
    DEFAULT_MAX_REFUSALS,
};
use jack_core::{
    Agent, AgentConfig, DispatchMode, DispatchSettings, ToolRunner, TurnObserver, TurnOutcome,
    VerificationSettings,
};
use jack_dynmem::{Effort, JudgeTransport, YesNoCheck};
use jack_provider::{
    ContentBlock, Event, Message, Origin, Quirks, Role, StopReason, ToolDefinition,
};
use serde_json::Value;

/// The task whose reply leaves a runnable check undone — the reported shape.
const CHECKS_REQUEST: &str = "run the two checks and tell me whether they pass";

/// The task that is really blocked on the operator: it needs credentials only they hold.
const BLOCKED_REQUEST: &str = "publish the release";

/// The reply the operator reported: an answer that ends by LISTING what it did not verify, where
/// the leftover items are checks the agent could have run itself. Deliberately free of any `?`, any
/// go-ahead phrase and any future-tense announcement, so no existing arm matches it — what is
/// missing is a continuation that sends the agent to run them.
const REPLY_WITH_RUNNABLE_UNVERIFIED: &str = "I read the crate layout and the check commands.\n\n\
     Left unverified: the unit test suite, and the lint pass. Both are commands this agent can run \
     here.";

/// The blocked turn's first reply: it names the blocker and stops without telling the user what to
/// do about it. Its LAST paragraph reports the failure, which is what lands the reported ending:
/// `is_waiting_turn` reads it (the failure arm), no ask is detected, and no watcher is live, so the
/// ending is `Waiting { on: Outstanding }` — the exact sentence the operator quoted.
const BLOCKED_REPLY_VAGUE: &str = "The publish step could not be completed here: the release \
     needs the registry credentials, and they are not in this environment.\n\n\
     Left unverified: the release could not be published because the registry credentials are not \
     in this environment.";

/// The same blocked turn, once the harness has asked the agent to state the blocker plainly. Names
/// what is blocked, why, and the one thing the user can do.
const BLOCKED_REPLY_PLAIN: &str = "The release is not published: the publish step needs the \
     registry credentials and they are not in this environment, so I cannot push the tag myself. \
     Paste the token here and I will run the publish step straight away.";

/// Row (c)'s reply: the check could not run, so the leftover item is NOT runnable and the turn
/// really is at an end. Named as a constant because the loop serves several rounds of it (see the
/// script below), and every one of them must be the same text.
const REPLY_WITH_FAILED_UNVERIFIED: &str =
    "The test host was unreachable, so no suite result came back.\n\n\
     Left unverified: the test suite could not pass because the test host is unavailable.";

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

/// The LAST thing the assistant said, which is the reply the operator reads.
fn final_assistant_text(messages: &[Message]) -> String {
    messages
        .iter()
        .rev()
        .find(|message| message.role == Role::Assistant)
        .map(text_of)
        .unwrap_or_default()
}

fn criterion(text: &str, evidence: Option<usize>) -> DerivedCriterion {
    DerivedCriterion::citing(text, evidence)
}

/// Does the reply itself ask the user, in the user's own terms?
///
/// The issue's bar for (b): "the agent itself must say so in its reply, in plain words: what is
/// blocked, why, and the one thing the user can do (e.g. \"say 'go' and I'll run the two checks\",
/// or \"I need X from you\")". A `?` or one of the ask shapes is exactly that — and no stop-gate
/// word is accepted here, because the point is that a reader who knows nothing about stop gates can
/// act on the sentence.
fn asks_plainly(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    text.trim_end().ends_with('?')
        || [
            "say go",
            "say \"go\"",
            "tell me",
            "let me know",
            "reply with",
            "paste ",
            "send me",
            "i need ",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
}

/// The stop-gate wording the issue names as forbidden in any footer: the `WaitingOn::Outstanding`
/// sentence at `crates/jack-core/src/stop.rs`, and the harness's own "no correction round was spent
/// on it" clause in the ending line.
fn contains_stop_gate_jargon(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    [
        "nothing was put to anyone",
        "watcher is armed",
        "no watcher",
        "outstanding",
        "no correction round was spent",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

// --- a judge that never decides any of these rows --------------------------------------------

/// The rows are about the ending and the footer, which the judge does not settle: a row that passes
/// passed on the call log and the reply, not on a probability.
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

// --- the scripted deriver ---------------------------------------------------------------------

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

/// The shipped switches, so every row measures the path an install really runs (#906's settings,
/// reused unchanged: the defect reported in #738 arrived on this configuration).
fn done_check_settings() -> VerificationSettings {
    VerificationSettings {
        gate: true,
        confirm: true,
        pregate_tools: Vec::new(),
        done_check: true,
        max_refusals: DEFAULT_MAX_REFUSALS,
        // #661 (B), #680 and #814 off: these rows measure the ending and the footer alone, which is
        // the path the defect arrived on.
        stop_gate_relay: false,
        goal_kinds: false,
        refusal_evidence: false,
        skip_verified: false,
        maintenance_paths: Vec::new(),
        ci_waiting: false,
        // #906/#918: on as an install ships them, so the reported ending really is the one reached.
        waiting_end: true,
        waiting_headless: true,
        declared_unmet: false,
    }
}

fn config() -> AgentConfig {
    AgentConfig {
        verify: done_check_settings(),
        // #600's reason, unchanged: stand auto-dispatch down so a tool call executes here and the
        // row measures the ending rather than the dispatcher.
        dispatch: DispatchSettings {
            mode: DispatchMode::Off,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// The agent under test, built the way an install builds it: the real [`SpannedDeriver`] over a
/// scripted one, and the permissive judge so no row turns on a probability.
fn agent(
    provider: SharedStub,
    deriver: Arc<dyn CriteriaDeriver>,
    runner: Box<dyn ToolRunner>,
) -> Agent {
    Agent::new(Box::new(provider), config())
        .with_tools(
            vec![tool_definition("Bash"), tool_definition("Write")],
            runner,
        )
        .with_verify_judge(Some(Arc::new(PermissiveJudge) as Arc<dyn JudgeTransport>))
        .with_criteria_deriver(Some(
            Arc::new(SpannedDeriver::new(deriver)) as Arc<dyn CriteriaDeriver>
        ))
}

/// The reasons the done-check gave for steering this run — a gate refusal, which is NOT the
/// continuation row (a) asks for.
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

// --- (a) doable work must not end the turn -----------------------------------------------------

/// The reported shape: the reply ENDS by listing what it did not verify, and the leftover items are
/// checks the agent can run with the tools it already has. #442's standing rule is that a budget
/// never stops the job — so the turn must not end with doable work outstanding: the harness has to
/// hand the model a continuation that sends it to run the checks.
///
/// The first Bash really ran and the criterion cites it, so the gate has a citation to grade and
/// there is no refusal round here: what today ends the run is simply the reply. RED because nothing
/// reads a "Left unverified" list — the turn ends with the check undone, and only then does the
/// footer have to explain the gap in stop-gate words.
#[tokio::test]
async fn a_reply_listing_runnable_unverified_items_is_continued() {
    let provider = StubProvider::new(Quirks::VANILLA)
        // 1: a check that really ran, so the criterion has a fresh citation.
        .with_script(tool_turn("c0", "Bash", bash("cargo test -p jack-core")))
        // 2: the reported reply — doable work named, then left undone.
        .with_script(text_turn(REPLY_WITH_RUNNABLE_UNVERIFIED))
        // 3: what the continuation should buy: the agent runs the leftover check.
        .with_script(tool_turn("c1", "Bash", bash("cargo clippy -p jack-core")))
        // 4: and then says so.
        .with_script(text_turn(
            "Both checks ran: the unit suite is green and the linter is clean.",
        ))
        .with_script(text_turn("Done."))
        .with_script(text_turn("Done."));
    let shared = SharedStub::new(provider);
    let probe = shared.clone();
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion(
        "the unit test suite passes",
        Some(0),
    )])]);
    let recorder = Recorder::default();
    let result = agent(
        shared,
        deriver.clone(),
        Box::new(StubToolRunner::returning(
            "test result: ok. 583 passed; 0 failed; 0 ignored",
        )),
    )
    .run_with(vec![user(CHECKS_REQUEST)], Some(&recorder))
    .await
    .expect("the run terminates");

    let feedback = meta_feedback(&result.messages);
    assert!(
        !feedback.is_empty(),
        "a reply that leaves a runnable check unverified must be continued, not ended: \
         outcome={:?} turns={} feedback={:?}",
        result.outcome,
        result.turns,
        feedback
    );
    // Not a gate refusal: a refusal round is the old pressure, not the continuation this asks for.
    assert!(
        steers(&recorder).is_empty(),
        "the continuation is about the leftover checks, not a done-check refusal: {:?}",
        steers(&recorder)
    );
    assert!(
        feedback
            .iter()
            .any(|line| line.contains("check") || line.contains("verif")),
        "the continuation names the leftover checks: {feedback:?}"
    );
    assert!(
        !feedback
            .iter()
            .any(|line| line.contains("of=") || line.contains("refusal")),
        "the continuation is not the refusal tail: {feedback:?}"
    );
    // The continuation bought a real round: the model was asked again after the reply.
    assert!(
        probe.requests().len() >= 3,
        "the continuation re-asked the model (requests={}): the turn ended on the reply that \
         named doable work as unverified",
        probe.requests().len()
    );
    assert!(deriver.asked() >= 1, "the derivation ran for this reply");
    // And the turn did not end saying the work is outstanding — it did the work.
    assert!(
        !matches!(
            result.outcome,
            TurnOutcome::Waiting {
                on: jack_core::WaitingOn::Outstanding,
                ..
            }
        ),
        "the turn ran the leftover check instead of ending outstanding: {:?}",
        result.outcome
    );
}

// --- (b) a really blocked turn says so plainly --------------------------------------------------

/// The other half of the operator's ask. This turn really cannot continue: the step needs
/// credentials only the operator holds. The scripted first reply names the blocker and stops — it
/// does not tell the user what to do, which is the sentence he complained was missing. Its last
/// paragraph reports the failure, so the harness lands on the reported ending (`Waiting { on:
/// Outstanding }`) instead of spending refusal rounds on a claim no answer of the model's can prove.
///
/// What is required: the run must not settle on that reply. It continues so the agent says, in its
/// own words, what is blocked, why, and the one thing the user can do — and that plain ask is what
/// the operator reads as the answer.
#[tokio::test]
async fn a_blocked_turn_ends_with_a_plain_ask_in_the_assistant_text() {
    let provider = StubProvider::new(Quirks::VANILLA)
        .with_script(text_turn(BLOCKED_REPLY_VAGUE))
        // Reached only once the harness asks the agent to state the blocker plainly.
        .with_script(text_turn(BLOCKED_REPLY_PLAIN))
        .with_script(text_turn(BLOCKED_REPLY_PLAIN))
        .with_script(text_turn(BLOCKED_REPLY_PLAIN));
    let shared = SharedStub::new(provider);
    let probe = shared.clone();
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion(
        "the release was published",
        None,
    )])]);
    let result = agent(shared, deriver, Box::new(StubToolRunner::returning("ok")))
        .run_with(vec![user(BLOCKED_REQUEST)], None)
        .await
        .expect("the run terminates");

    let said = final_assistant_text(&result.messages);
    assert!(
        asks_plainly(&said),
        "a blocked turn must end with a plain ask in the assistant text — what is blocked, why, \
         and the one thing the user can do. The reply the operator reads was: {said:?} \
         (outcome={:?})",
        result.outcome
    );
    assert!(
        probe.requests().len() >= 2,
        "the run gave the agent a chance to state the blocker plainly (requests={}): it settled \
         on a reply that named no next move",
        probe.requests().len()
    );
    // The ask the user can act on names the blocker, not a gate word.
    let lower = said.to_ascii_lowercase();
    assert!(
        lower.contains("credential") || lower.contains("token"),
        "the ask names what is actually missing: {said:?}"
    );
    assert!(
        !lower.contains("nothing was put to anyone") && !lower.contains("watcher"),
        "the reply is in the user's words, not the stop gate's: {said:?}"
    );
}

// --- (c) the footer never shows the stop-gate vocabulary ---------------------------------------

/// The exact ending the operator saw: a turn that ends reporting a failure while nothing is asked of
/// a person and no watcher of ours is armed. Today that is `TurnOutcome::Waiting { on: Outstanding }`,
/// which renders the sentence at `crates/jack-core/src/stop.rs` — "the turn ended with work still
/// outstanding; nothing was put to anyone and no watcher is armed, so it resumes on the next
/// prompt" — and the ending line adds its own "no correction round was spent on it".
///
/// The bar: the footer string never contains that vocabulary. Either it says nothing, or it is a
/// short user-facing hint ("Reply to continue: 2 checks left").
#[tokio::test]
async fn the_footer_never_carries_the_stop_gate_vocabulary() {
    let provider = StubProvider::new(Quirks::VANILLA)
        .with_script(tool_turn("c0", "Bash", bash("cargo test -p jack-core")))
        // Every later round serves the same reply. The loop does not accept it as a clean end: the
        // claim is that a check could not run, so it re-asks until the refusal budget
        // (`DEFAULT_MAX_REFUSALS`) is spent — the shape `done_check_906` scripts the same way. Each
        // of those rounds must be SCRIPTED: an unscripted round is an EMPTY stream, which the agent
        // reads as a gateway blip and pays the whole real empty-reply ladder for
        // (5+15+30+60 s of `retry_sleep_default`) before it gives up. Unsent, the ladder starts
        // before the refusal budget is exhausted and the run takes 110 s of wall clock to reach a
        // footer this row measures in milliseconds.
        .with_script(text_turn(REPLY_WITH_FAILED_UNVERIFIED))
        .with_script(text_turn(REPLY_WITH_FAILED_UNVERIFIED))
        .with_script(text_turn(REPLY_WITH_FAILED_UNVERIFIED))
        .with_script(text_turn(REPLY_WITH_FAILED_UNVERIFIED))
        .with_script(text_turn(REPLY_WITH_FAILED_UNVERIFIED))
        .with_script(text_turn(REPLY_WITH_FAILED_UNVERIFIED))
        .with_script(text_turn("Done."))
        .with_script(text_turn("Done."));
    let shared = SharedStub::new(provider);
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion(
        "the test suite passes",
        Some(0),
    )])]);
    let result = agent(
        shared,
        deriver,
        Box::new(StubToolRunner::failing("the test host is unavailable")),
    )
    .run_with(vec![user(CHECKS_REQUEST)], None)
    .await
    .expect("the run terminates");

    let footer = result
        .outcome
        .failure_detail(result.turns)
        .unwrap_or_default();
    assert!(
        !contains_stop_gate_jargon(&footer),
        "the footer must not show internal stop-gate wording — the operator read this and it \
         meant nothing to him: {footer:?}"
    );
    // Not a pass dressed up: the check never produced a result, so the turn is not verified.
    assert!(
        !result.verified,
        "a turn whose only check failed is not verified: {:?}",
        result.outcome
    );
}
