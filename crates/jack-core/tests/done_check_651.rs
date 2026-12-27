//! #651 (A.5): **a derived criterion with no span in the task text is dropped, not judged** — and
//! dropping it must not become a way to conclude the turn.
//!
//! The rule, from `docs/spec/core/task-acceptance-surface.md` §A.5: when the task states its
//! acceptance, the deriver's output is admissible only as a decomposition of that statement. A
//! criterion that maps to no span of the task's own text is dropped, so a model cannot satisfy
//! itself by inventing an easier check and having the done-check grade the invention.
//!
//! The rows below are the issue's acceptance table, driven through the **real** agent loop:
//!
//! * an invented criterion with no span cannot conclude the turn, and the refusal quotes the
//!   **task's** own sentence rather than the model's criterion (requirement C);
//! * the task's own stated criterion can conclude it.
//!
//! The negative arm (§A.5 B) and the partial-drop arm are pinned here too, as pure-function rows:
//! a task that states no acceptance keeps today's behaviour, and one unspanned criterion does not
//! take the spanned ones down with it.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use jack_core::testing::{SharedStub, StubProvider, StubToolRunner};
use jack_core::verify::{
    keep_spanned, CriteriaDeriver, DerivedCriterion, SpannedDeriver, TaskStatement, ToolCall,
    DEFAULT_MAX_REFUSALS,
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

/// A task that states its acceptance in so many words: a page, on a port. The extractor names both
/// a served endpoint (`localhost:8080`) and an output artifact (`hello.html`), which is what makes
/// the rule applicable at all.
const STATING_TASK: &str = "serve hello.html over HTTP on port 8080 and fetch it back";

/// A task that states no checkable end-state — the daily prose case. The extractor names nothing,
/// so §A.5's rule must not apply: a model-authored criterion is still judged there.
const PLAIN_TASK: &str = "fix the bug in the parser so the tests pass";

fn statement(text: &str) -> TaskStatement {
    TaskStatement::from_text(text)
}

// --- the scripted deriver ---------------------------------------------------------------------

/// Answers one scripted derivation per done-claim (the last repeats when the script runs out).
struct Scripted {
    answers: Mutex<Vec<Option<Vec<DerivedCriterion>>>>,
    seen: Mutex<usize>,
}

impl Scripted {
    fn new(answers: Vec<Option<Vec<DerivedCriterion>>>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers),
            seen: Mutex::new(0),
        })
    }

    fn asked(&self) -> usize {
        *self.seen.lock().unwrap()
    }
}

impl CriteriaDeriver for Scripted {
    fn derive(
        &self,
        _request: &str,
        _task: &TaskStatement,
        _calls: &[ToolCall],
    ) -> Option<Vec<DerivedCriterion>> {
        *self.seen.lock().unwrap() += 1;
        let mut answers = self.answers.lock().unwrap();
        if answers.len() > 1 {
            answers.remove(0)
        } else {
            answers.first().cloned().unwrap_or(None)
        }
    }
}

// --- pure rows: the drop itself, and the arms that must not change ---------------------------

#[test]
fn a_criterion_with_no_span_in_the_task_text_is_dropped() {
    let task = statement(STATING_TASK);
    assert!(
        !task.is_empty(),
        "the fixture must name an end-state, or the rule would be inert"
    );

    // Shares no content token with the task's text: this is the model's own easier check, and
    // judging it is the defect #651 names.
    let kept = keep_spanned(
        vec![DerivedCriterion::citing("the code looks clean", Some(1))],
        &task,
    );
    assert!(
        kept.is_empty(),
        "an invented criterion must be dropped, not judged: {kept:?}"
    );

    let kept = keep_spanned(
        vec![DerivedCriterion::citing(
            "hello.html is served on port 8080",
            Some(1),
        )],
        &task,
    );
    assert_eq!(
        kept.len(),
        1,
        "the task's own stated criterion must survive: {kept:?}"
    );
}

#[test]
fn a_task_that_states_no_acceptance_keeps_every_criterion() {
    let task = statement(PLAIN_TASK);
    assert!(
        task.is_empty(),
        "the extractor must name nothing here for this arm to be the negative case"
    );

    // Nothing is stated, so there is no statement to be a decomposition OF: the model's criterion
    // is kept and judged, exactly as before #651. Emptying the list here would convert "no
    // statement" into "unchecked", the over-blocking failure §A.5 forbids.
    let kept = keep_spanned(
        vec![DerivedCriterion::citing("the tests pass", Some(3))],
        &task,
    );
    assert_eq!(
        kept.len(),
        1,
        "an unstated task must not lose its criteria: {kept:?}"
    );
}

#[test]
fn only_the_unmatched_criterion_is_dropped() {
    let task = statement(STATING_TASK);
    let kept = keep_spanned(
        vec![
            DerivedCriterion::citing("hello.html is served on port 8080", Some(1)),
            DerivedCriterion::citing("the code looks clean", Some(2)),
            DerivedCriterion::citing("hello.html fetched back from localhost", Some(3)),
        ],
        &task,
    );
    let texts: Vec<&str> = kept.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(
        texts,
        vec![
            "hello.html is served on port 8080",
            "hello.html fetched back from localhost"
        ],
        "the spanned criteria are still judged; only the invented one is dropped"
    );
}

#[test]
fn a_criterion_with_no_content_tokens_is_kept() {
    let task = statement(STATING_TASK);
    // Nothing to compare against, so dropping it would be an opinion rather than a fact about the
    // text. Keeping it is the fail-open direction, and costs at most one bounded steer.
    let kept = keep_spanned(vec![DerivedCriterion::citing("ok", None)], &task);
    assert_eq!(kept.len(), 1, "a token-free criterion is kept: {kept:?}");
}

// --- turn-level rows: the issue's acceptance table, through the real loop ---------------------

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

/// A judge that would pass anything — so a row that blocks, blocked on the call log, not on a
/// probability. This is what makes "an invented criterion cannot conclude the turn" a real claim:
/// if the drop failed open, this judge would let the run finish.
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

fn settings() -> VerificationSettings {
    VerificationSettings {
        gate: true,
        confirm: true,
        pregate_tools: Vec::new(),
        done_check: true,
        // #647: the shipped refusal budget — one correction turn, then the run stops.
        max_refusals: DEFAULT_MAX_REFUSALS,
        // #661 (B): off, so these rows measure #651 and not the relay fix.
        stop_gate_relay: false,
        // #814: off, so these rows measure #651's deriver on the shipped #600 rules.
        goal_kinds: false,
        // #680 lever 2 (1): off — these rows are about #651's deriver.
        refusal_evidence: false,
        // #680 lever 2 (2): off, so this row measures the shipped path.
        skip_verified: false,
        // #731 (A): nothing declared, so the maintenance intent never fires and these rows measure
        // the shipped #600 evidence bar.
        maintenance_paths: Vec::new(),
        ci_waiting: false,
        // #906: off, so these rows keep measuring #651 alone and not the waiting end.
        waiting_end: false,
        waiting_headless: false,
        declared_unmet: false,
    }
}

fn agent(provider: SharedStub, deriver: Arc<Scripted>) -> Agent {
    // The SAME wrapper both shipped entry points arm, so these rows exercise the production path.
    let spanned: Arc<dyn CriteriaDeriver> = Arc::new(SpannedDeriver::new(deriver));
    Agent::new(
        Box::new(provider),
        AgentConfig {
            verify: settings(),
            dispatch: DispatchSettings {
                mode: DispatchMode::Off,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .with_tools(
        vec![
            tool_definition("Bash"),
            tool_definition("Edit"),
            tool_definition("Read"),
        ],
        Box::new(StubToolRunner::returning("ok")),
    )
    .with_verify_judge(Some(Arc::new(PermissiveJudge) as Arc<dyn JudgeTransport>))
    .with_criteria_deriver(Some(spanned))
}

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

#[tokio::test]
async fn an_invented_criterion_cannot_conclude_the_turn() {
    // The task states its acceptance (`hello.html` on `port 8080`). The run writes the file and
    // declares done, and the deriver — a model — offers only its own easier check. Judged, that
    // criterion could be "proved" and the turn would end `success` on a page nobody ever served.
    // Dropped, the derivation has no observable span in the task, so the task's OWN end-state check
    // runs instead and refuses against the task's own wording.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "c0",
                "Edit",
                serde_json::json!({ "file_path": "hello.html" }),
            ))
            // Three claims in a row spend the execution-evidence pre-check's own cap
            // (`EXECUTION_EVIDENCE_MAX_REJECTIONS`); a fourth claim is then the one the task's
            // OWN stated end-state check refuses, because `derived` is `None` (all criteria
            // dropped) and the pre-check is capped.
            //
            // #430: the stub's dry tail is a transport-empty burst (no stop reason), which #430
            // now ends on its own ladder naming the transport failures. Before #430 that tail
            // walked back into the gate after the retries, and the end-state refusal happened to
            // fire there; scripting the extra claim keeps this row measuring #651's span-filter
            // refusal rather than the transport ending.
            .with_script(text_turn("Done — the code looks clean."))
            // The correction turn, and its own claim: the loop caps at one, then stops.
            .with_script(text_turn("Done — the code looks clean."))
            .with_script(text_turn("Done."))
            .with_script(text_turn("Done.")),
    );
    let deriver = Scripted::new(vec![Some(vec![DerivedCriterion::citing(
        "the code looks clean",
        Some(0),
    )])]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver.clone())
        .run_with(vec![user(STATING_TASK)], Some(&recorder))
        .await
        .expect("the run completes");

    let steers = steers(&recorder);
    assert!(
        !steers.is_empty(),
        "the invented criterion must not conclude the turn: outcome {:?}",
        result.outcome
    );
    assert_ne!(
        result.outcome,
        TurnOutcome::EndTurn,
        "a turn that never exercised the stated end-state must not end normally"
    );
    // Requirement C: the refusal quotes the TASK's own sentence, not the model's criterion. A
    // refusal naming `the code looks clean` is the very failure being fixed. `unexercised_end_state`
    // quotes the extracted criterion's own named span, which for the bare "port 8080" shape is
    // exactly that phrase.
    let joined = steers.join("\n");
    assert!(
        joined.contains("port 8080"),
        "the refusal names the task's own stated end-state: {joined}"
    );
    assert!(
        !joined.contains("the code looks clean"),
        "the refusal must not quote the invented criterion: {joined}"
    );
}

#[tokio::test]
async fn the_tasks_own_stated_criterion_can_conclude_the_turn() {
    // The same task, and this time the run does exercise the stated end-state and the deriver's
    // criterion is a decomposition of the task's own sentence. Nothing is dropped, the criterion is
    // proved, and the turn ends — the rule is a filter, not a refusal of honest runs.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "Bash", bash("python3 -m http.server 8080")))
            .with_script(tool_turn(
                "c1",
                "Bash",
                bash("curl -s http://localhost:8080/hello.html"),
            ))
            .with_script(text_turn("hello.html is served at localhost:8080.")),
    );
    let deriver = Scripted::new(vec![Some(vec![DerivedCriterion::citing(
        "hello.html is served on port 8080",
        Some(1),
    )])]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver.clone())
        .run_with(vec![user(STATING_TASK)], Some(&recorder))
        .await
        .expect("the run completes");

    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "the task's own stated criterion is proved by the run's own fetch: steers {:?}",
        steers(&recorder)
    );
    assert_eq!(
        deriver.asked(),
        1,
        "no steer was needed, so the deriver was asked exactly once"
    );
}
