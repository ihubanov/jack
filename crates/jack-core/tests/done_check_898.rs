//! #898 acceptance: a claim only the session context, or a file the operator asked to delete, can
//! answer is not refused.
//!
//! The defect. A long download supervisor was told by the operator to delete its own restart note.
//! The turn did it the obvious way — `ls -la` and `head` the note, `Read` it, then `rm -f` it — and
//! the done-check refused the claim four times over, each refusal ending "Check it now and show the
//! output":
//!
//!   1. `Still-open items (the upstream re-pull decision awaiting the operator) are retained in the
//!      session context.`
//!   2. `The restart note exists at …/RESUME-NOTE.md before cleanup.`
//!   3. `The still-open upstream re-pull decision awaiting the operator is retained in the session's
//!      context.`
//!   4. `The file being deleted was the restart note, confirmed by reading its contents before
//!      removal.`
//!
//! Two of them name the agent's own context, which no command prints; the other two name a file that
//! is deliberately gone by the time the claim is graded, so "check it now" re-runs `ls` against a
//! path that no longer exists — which is what actually happened (the model burned rounds re-listing
//! the directory).
//!
//! Two rows, and they are the two halves of the acceptance:
//!
//! * **the replay** — the transcript above, re-derived at every claim because the model keeps
//!   repeating itself, must end with ZERO refusals; and
//! * **the guard** — an ordinary PRESENT-tense claim with no `Read` behind it, on a turn that wrote,
//!   must still be refused. Without this row the fix could be "stop checking" and would pass.
//!
//! Both are driven through the **real** agent loop and the real [`SpannedDeriver`], as #803's rows
//! are, so each row measures the loop's own decision. The deriver is scripted so the answers are not
//! a model's reliability on the day.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use jack_core::testing::{SharedStub, StubProvider, StubToolRunner};
use jack_core::verify::{
    CriteriaDeriver, CriterionShape, DerivedCriterion, SpannedDeriver, TaskStatement, ToolCall,
    DEFAULT_MAX_REFUSALS,
};
use jack_core::{
    Agent, AgentConfig, DispatchMode, DispatchSettings, ToolOutput, ToolRunner, TurnObserver,
    TurnOutcome, VerificationSettings,
};
use jack_dynmem::{Effort, JudgeTransport, YesNoCheck};
use jack_provider::{
    ContentBlock, Event, Message, Origin, Quirks, Role, StopReason, ToolDefinition,
};
use serde_json::Value;

/// The operator's ask, which is what made the file's absence a *correct* end-state.
const DELETE_NOTE_REQUEST: &str =
    "delete your own restart note — the re-pull is settled, upstream stays as it is";

/// An ordinary task, for the guard row: it states an end-state a command can reach.
const REPORT_REQUEST: &str = "write the summary to report.html";

const NOTE: &str = "/work/project/RESUME-NOTE.md";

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

fn read(path: &str) -> Value {
    serde_json::json!({ "file_path": path })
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

/// The four reported strings, in the order the operator saw them, citing the calls the run really
/// made for them: call 0 is the `ls`+`head` and call 1 is the `Read`, both of which observed the
/// note before the `rm` at call 2 made them stale. The two context claims cite nothing.
///
/// Re-derived at EVERY claim, which is the reported behaviour — the model keeps saying the same four
/// things, so a scripted deriver that answered once would measure less than the transcript did.
///
/// **#702 row 4**: the two context claims carry the producer's `self_report` shape and the two
/// checkpoint claims `retrospective` — the drop keys on that typed shape, never on the wording.
fn replayed_claims() -> Vec<DerivedCriterion> {
    vec![
        criterion(
            "Still-open items (the upstream re-pull decision awaiting the operator) are retained in \
             the session context",
            None,
        )
        .with_shape(CriterionShape::SelfReport),
        criterion(
            "The restart note exists at /work/project/RESUME-NOTE.md before cleanup",
            Some(0),
        )
        .with_shape(CriterionShape::Retrospective),
        criterion(
            "The still-open upstream re-pull decision awaiting the operator is retained in the \
             session's context",
            None,
        )
        .with_shape(CriterionShape::SelfReport),
        criterion(
            "The file being deleted was the restart note, confirmed by reading its contents before \
             removal",
            Some(1),
        )
        .with_shape(CriterionShape::Retrospective),
    ]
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

/// A deriver that re-derives the SAME four claims every time it is asked, whatever is scripted —
/// the reported repeat loop, expressed as a derive rather than as a list of copies.
struct RepeatingDeriver {
    seen: Mutex<Vec<String>>,
}

impl RepeatingDeriver {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            seen: Mutex::new(Vec::new()),
        })
    }

    fn asked(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

impl CriteriaDeriver for RepeatingDeriver {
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
        Some(replayed_claims())
    }
}

// --- a runner that answers the delete-note transcript per tool --------------------------------

/// Replays the operator's real tool results, by tool name, so the log the gate reads has the shape
/// the transcript had: a listing, the note's head, the note's contents, then an `rm` that produced
/// nothing.
struct NoteRunner {
    /// Handed out in call order; the last repeats.
    results: Mutex<Vec<ToolOutput>>,
}

impl NoteRunner {
    fn replaying(results: Vec<ToolOutput>) -> Self {
        Self {
            results: Mutex::new(results),
        }
    }
}

fn ok(content: &str) -> ToolOutput {
    ToolOutput {
        harness_authored: false,
        floor_refused: false,
        guard_refused: false,
        refusal: None,
        content: content.into(),
        blocks: None,
        transcript: None,
        outcome: None,
        is_error: false,
    }
}

#[async_trait::async_trait]
impl ToolRunner for NoteRunner {
    async fn run(&self, _call_id: &str, _tool: &str, _input: &Value) -> ToolOutput {
        let mut results = self.results.lock().unwrap();
        if results.len() > 1 {
            results.remove(0)
        } else {
            match results.first() {
                Some(output) => ok(&output.content),
                None => ok(""),
            }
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
        // #647: the shipped refusal budget, so the guard row keeps the real escape shape.
        max_refusals: DEFAULT_MAX_REFUSALS,
        // #661 (B), #680 and #814 off: these rows measure the #600/#609 done-check alone, which is
        // the path the defect arrived on (the shipped switches leave all three off).
        stop_gate_relay: false,
        goal_kinds: false,
        refusal_evidence: false,
        skip_verified: false,
        maintenance_paths: Vec::new(),
        ci_waiting: false,
        // #906: off, so these rows keep measuring #898 alone and not the waiting end.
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

/// The agent under test. The deriver is wrapped in the **real** [`SpannedDeriver`] because the
/// extractor filter this issue changes lives inside it and must be exercised on the shipped path —
/// the seam is only why the *answers* are scripted.
fn agent(
    provider: SharedStub,
    deriver: Arc<dyn CriteriaDeriver>,
    runner: Box<dyn ToolRunner>,
) -> Agent {
    Agent::new(Box::new(provider), config(done_check_settings()))
        .with_tools(
            vec![
                tool_definition("Bash"),
                tool_definition("Read"),
                tool_definition("Write"),
            ],
            runner,
        )
        .with_verify_judge(Some(Arc::new(PermissiveJudge) as Arc<dyn JudgeTransport>))
        .with_criteria_deriver(Some(
            Arc::new(SpannedDeriver::new(deriver)) as Arc<dyn CriteriaDeriver>
        ))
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

// --- row 1: the operator's transcript replays with ZERO refusals -----------------------------

/// `ls -la` + `head` the note (row 4738), `Read` it (4740), `rm -f` it (4742) — the real shape —
/// then four claims, three of which are the exact reported strings.
///
/// Every claim that could cite a call does: the `before cleanup` one cites the `head` and the
/// `before removal` one cites the `Read`, and the `rm` is the run's last state-changing call, so
/// BOTH citations are stale by #600's rule. Before the fix that was three refusals (two stale plus
/// the two context claims repeated into the budget) and the turn never concluded.
#[tokio::test]
async fn the_operator_delete_note_transcript_produces_no_refusal() {
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            // Exactly as the operator saw it: one compound observation call, then the Read, then
            // the removal the operator asked for.
            .with_script(tool_turn(
                "c0",
                "Bash",
                bash(&format!("ls -la /work/project && head -20 {NOTE}")),
            ))
            .with_script(tool_turn("c1", "Read", read(NOTE)))
            .with_script(tool_turn("c2", "Bash", bash(&format!("rm -f {NOTE}"))))
            .with_script(text_turn(
                "Deleted the restart note — the upstream re-pull decision stays open in context.",
            )),
    );
    let runner = NoteRunner::replaying(vec![
        ok("-rw-r--r-- 1 user 2.1K RESUME-NOTE.md"),
        ok("# Restart note\n- re-pull upstream pending operator decision\n- resume from the checkout"),
        ok(""),
    ]);
    let deriver = RepeatingDeriver::new();
    let recorder = Recorder::default();
    let result = agent(provider, deriver.clone(), Box::new(runner))
        .run_with(vec![user(DELETE_NOTE_REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    let steers = steers(&recorder);
    assert!(
        steers.is_empty(),
        "the file was observed in-turn and then removed as asked, and the context is not \
         observable: {:?}",
        steers
    );
    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "the turn concludes on the FIRST claim instead of exhausting the budget"
    );
    assert!(
        meta_feedback(&result.messages).is_empty(),
        "no steer round was ever inserted: {:?}",
        meta_feedback(&result.messages)
    );
    // The reply is a real answer, not the empty-reply stand-in.
    let replies: Vec<String> = result
        .messages
        .iter()
        .filter(|message| message.role == Role::Assistant && !message.is_meta)
        .map(text_of)
        .collect();
    assert!(
        replies
            .iter()
            .any(|reply| reply.contains("Deleted the restart note")),
        "the operator gets the answer rather than a placeholder: {replies:?}"
    );
    assert!(
        !replies.iter().any(|reply| reply.contains("[empty-reply]")),
        "no empty-reply retry was needed: {replies:?}"
    );
    assert!(result.verified, "the run concludes verified");
    // One derivation only: nothing blocked, so nothing re-derived. The repeat loop is the defect.
    assert_eq!(deriver.asked(), 1, "the claim was never re-derived");
    // The brief reached the deriver intact, so the row is not vacuous about which task was read.
    let seen = deriver.seen.lock().unwrap().clone();
    assert!(
        seen[0].starts_with(DELETE_NOTE_REQUEST),
        "the deriver saw the operator's own request: {seen:?}"
    );
}

/// The same four claims repeated by a SCRIPTED deriver, which is #803's harness shape — so the row
/// also holds if the shipped path ever re-derives on a nudge. It scripts a list long enough for the
/// whole refusal budget so a regression shows up as the refusals themselves rather than as a
/// different failure mode.
#[tokio::test]
async fn the_same_transcript_with_a_copy_script_still_refuses_nothing() {
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "c0",
                "Bash",
                bash(&format!("ls -la {NOTE} && head -20 {NOTE}")),
            ))
            .with_script(tool_turn("c1", "Read", read(NOTE)))
            .with_script(tool_turn("c2", "Bash", bash(&format!("rm -f {NOTE}"))))
            .with_script(text_turn("Deleted it.")),
    );
    let runner = NoteRunner::replaying(vec![
        ok("-rw-r--r-- RESUME-NOTE.md"),
        ok("# Restart note"),
        ok(""),
    ]);
    // Eight copies: more than the refusal budget, in the #803 scripted style.
    let deriver = ScriptedDeriver::scripted(vec![Some(replayed_claims()); 8]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver.clone(), Box::new(runner))
        .run_with(vec![user(DELETE_NOTE_REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    assert!(steers(&recorder).is_empty(), "{:?}", steers(&recorder));
    assert_eq!(result.outcome, TurnOutcome::EndTurn);
    assert_eq!(deriver.asked(), 1);
}

// --- row 2: GUARD — an ordinary present claim on a turned-over log is STILL refused ----------

/// The counterpart that proves the fix is not "stop checking". Present-tense, no `Read` behind it,
/// on a turn where something was written afterwards: exactly the stale shape the reporter's file
/// used to be caught by. This must refuse, and refuse on the SAME log shape row 1 passes on.
#[tokio::test]
async fn a_present_tense_claim_with_no_read_is_still_refused() {
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "Bash", bash("ls -la /srv/www")))
            .with_script(tool_turn("c1", "Write", read("/srv/www/report.html")))
            // Every claim is refused while the budget lasts, so the script carries every allowance's
            // worth: a claim plus its three refusals, and #103 hands a spent allowance back three
            // times on a run with no declared clock, then the ending.
            .with_script(text_turn("Wrote the report."))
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
    // "the report is at …" is present-tense about a file the run has never opened, and it cites the
    // pre-write listing — so it is stale and must be refused.
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion(
        "the report is at /srv/www/report.html",
        Some(0),
    )])]);
    let recorder = Recorder::default();
    let result = agent(
        provider,
        deriver.clone(),
        Box::new(StubToolRunner::returning("ok")),
    )
    .run_with(vec![user(REPORT_REQUEST)], Some(&recorder))
    .await
    .expect("the run terminates");

    let steers = steers(&recorder);
    assert!(
        !steers.is_empty(),
        "a present-tense claim on a pre-write call is stale and still refused"
    );
    assert!(
        steers
            .join("\n")
            .contains("the report is at /srv/www/report.html"),
        "the steer names the claim: {steers:?}"
    );
    assert!(
        matches!(result.outcome, TurnOutcome::BudgetExhausted { .. }),
        "refused to the end, unchanged #600 behaviour: {:?}",
        result.outcome
    );
    assert!(!result.verified);
    assert!(deriver.asked() > 1, "it was re-derived on each refusal");
}

/// The second direction of the guard: the SAME text, but with a `Read` of the file behind it and no
/// past-tense wording, closes only if the run read it *after* the write. Here the read is before the
/// write, so the present claim is still stale — the point being that pastness, not the mere presence
/// of a Read, is what the fix turns on.
#[tokio::test]
async fn a_present_claim_read_before_the_write_is_still_stale() {
    let calls = vec![
        ToolCall::new("Read", false, "the note").with_effect(0, false),
        ToolCall::new("Bash", false, "").with_effect(1, true),
    ];
    let stale = jack_core::verify::check_citations(
        &[criterion("the note exists at /runs/RESUME.md", Some(0))],
        &calls,
    );
    assert_eq!(
        stale.len(),
        1,
        "the read is before the write, so the present claim is stale: {stale:?}"
    );
    let past = jack_core::verify::check_citations(
        &[criterion(
            "the note existed at /runs/RESUME.md before cleanup",
            Some(0),
        )
        .with_shape(CriterionShape::Retrospective)],
        &calls,
    );
    assert!(
        past.is_empty(),
        "the producer-typed retrospective form of the same claim is not stale: {past:?}"
    );
}
