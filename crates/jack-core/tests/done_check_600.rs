//! #600 acceptance, driven through the **real** agent loop.
//!
//! The defect: a run fixed a real sshd bug, verified *that*, and declared the task done without
//! ever standing up the web server or fetching the page the task named. The prior gate judged only
//! *this turn's* claim and never saw what the run was opened with.
//!
//! The fix under test: before the final turn may claim completion, a bounded model side-call
//! ([`jack_core::verify::CriteriaDeriver`]) reads the original request and the run's call log and
//! returns the acceptance criteria the request implies, each citing a call id as evidence. **Code**
//! then checks each citation ([`jack_core::verify::check_citations`]): the call exists, it
//! succeeded, and it is not older than the run's last state-changing call. Any criterion without
//! valid evidence means not done, and the run gets exactly one bounded steer.
//!
//! The deriver here is scripted, which is the point of the seam being provider-shaped: the criteria
//! a model would answer are supplied per done-claim, so each row asserts the *loop's* decision —
//! steered, concluded, or left alone — rather than a model's reliability.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use jack_core::testing::{SharedStub, StubProvider, StubToolRunner};
use jack_core::verify::{
    CriteriaDeriver, DerivedCriterion, TaskStatement, ToolCall, AXIS_A_CHECK, AXIS_B_CHECK,
    AXIS_C_CHECK, CONFIRM_CHECK,
};
use jack_core::{
    Agent, AgentConfig, DispatchMode, DispatchSettings, TurnObserver, TurnOutcome,
    VerificationSettings,
};
use jack_dynmem::{Effort, JudgeTransport, YesNoCheck};
use jack_provider::{ContentBlock, Event, Message, Quirks, Role, StopReason, ToolDefinition};
use serde_json::Value;

/// The issue's own reproduction, in miniature: the request names a served page, and the run's
/// sub-goal was a completely different fix.
const REQUEST: &str = "configure the git web server so it serves hello.html over HTTP on port 8080";

/// A plain coding task: no endpoint, no artifact — the daily case the regex extractor cannot see.
const CODING_REQUEST: &str = "fix the bug in the parser so the tests pass";

/// A research task: it asks for an answer, not for a change to the tree.
const RESEARCH_REQUEST: &str = "explain why the release gate rejects the archive";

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

/// A `Bash` call. The command text is what the runner's `wrote` classification reads, so the
/// read/write distinction in these rows is real rather than declared by the test.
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
    DerivedCriterion {
        text: text.to_string(),
        evidence,
    }
}

// --- the two judges the gate needs, scripted so they never decide any of these rows -----------

/// A judge that always passes every axis. The rows below are about the **done-check**, which runs
/// before the judge and needs none: if a row steers, it steered on the call log, not a probability.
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

/// Answers one scripted derivation per done-claim (the last repeats when the script runs out), and
/// records the request it was shown so a row can prove the *opening* request reached it.
///
/// Re-asked on purpose: the check runs at every done-claim, so after the steer the run claims done
/// again and the deriver answers against the *new* log. That is how a satisfied criterion clears.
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

    /// The number of times the check asked for a derivation.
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
        // The flag under test. Everything else is the shipped default.
        done_check: true,
    }
}

fn config(settings: VerificationSettings) -> AgentConfig {
    AgentConfig {
        verify: settings,
        // These rows are about #600, not §11.5: stand auto-dispatch down so a tool call executes
        // here and the row measures the done-check alone.
        dispatch: DispatchSettings {
            mode: DispatchMode::Off,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn agent(
    provider: SharedStub,
    deriver: Arc<ScriptedDeriver>,
    settings: VerificationSettings,
) -> Agent {
    Agent::new(Box::new(provider), config(settings))
        .with_tools(
            vec![
                tool_definition("Bash"),
                tool_definition("Edit"),
                tool_definition("Read"),
            ],
            Box::new(StubToolRunner::returning("ok")),
        )
        .with_verify_judge(Some(Arc::new(PermissiveJudge) as Arc<dyn JudgeTransport>))
        .with_criteria_deriver(Some(deriver as Arc<dyn CriteriaDeriver>))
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

// --- row 1: a run that verifies only its sub-goal is continued -------------------------------

#[tokio::test]
async fn a_run_that_verifies_only_its_sub_goal_is_continued() {
    // The #600 shape, exactly. The run does real work and inspects it: it edits sshd's config,
    // restarts the service and reads the service state back. What it never does is stand up the
    // web server or fetch the page the request named.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c1", "Edit", edit("/etc/ssh/sshd_config")))
            .with_script(tool_turn(
                "c2",
                "Bash",
                bash("service ssh restart && service ssh status"),
            ))
            .with_script(text_turn(
                "Done — the sshd config is fixed and the service is running.",
            ))
            // The steer lands, and the run then does the task's own check.
            .with_script(tool_turn(
                "c3",
                "Bash",
                bash("curl -s localhost:8080/hello.html"),
            ))
            .with_script(text_turn("hello.html is served over HTTP on :8080.")),
    );
    // First claim: the criterion the request implies, citing nothing — the log has no fetch of the
    // endpoint, and a model citing the sshd read would be citing a sub-goal. After the steer the
    // deriver answers against the new log, where call 2 is the fetch.
    let deriver = ScriptedDeriver::scripted(vec![
        Some(vec![criterion(
            "hello.html is served over HTTP on port 8080",
            None,
        )]),
        Some(vec![criterion(
            "hello.html is served over HTTP on port 8080",
            Some(2),
        )]),
    ]);
    let recorder = Recorder::default();
    let result = agent(provider.clone(), deriver.clone(), done_check_settings())
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    let steers = steers(&recorder);
    assert_eq!(steers.len(), 1, "exactly one steer: {steers:?}");
    assert!(
        steers[0].contains("hello.html is served over HTTP on port 8080"),
        "the steer quotes the criterion the request implies, not the sub-goal: {}",
        steers[0]
    );
    assert!(
        steers[0].contains("Not verified yet"),
        "the steer uses the note's wording: {}",
        steers[0]
    );

    // The steer is harness feedback, and it did resume the run into the task's own check.
    let feedback = meta_feedback(&result.messages);
    assert_eq!(feedback.len(), 1, "one bounded steer: {feedback:?}");
    assert!(
        result.turns >= 4,
        "the run continued past the sub-goal instead of ending: {} turns",
        result.turns
    );
    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "the satisfied criterion lets the run conclude"
    );

    // The request reached the deriver intact — a truncated request is a derivation about the wrong
    // task, which would make every row here vacuous.
    let seen = deriver.seen.lock().unwrap().clone();
    assert!(
        seen[0].starts_with(REQUEST),
        "the deriver saw the run's opening request: {seen:?}"
    );
    assert_eq!(deriver.asked(), 2, "asked again after the steer");
}

// --- row 2: evidence older than the run's last edit is stale ---------------------------------

#[tokio::test]
async fn evidence_that_predates_the_last_edit_is_continued() {
    // The run checks the page, and THEN edits the config — so the successful fetch no longer
    // describes the final state. This is the freshness rule, which is the general form of "it
    // verified a state that its own later work invalidated".
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "c1",
                "Bash",
                bash("curl -s localhost:8080/hello.html"),
            ))
            .with_script(tool_turn("c2", "Bash", bash("service apache2 restart")))
            .with_script(tool_turn(
                "c3",
                "Edit",
                edit("/etc/apache2/sites-enabled/site.conf"),
            ))
            .with_script(text_turn("Done — the site config is fixed."))
            // After the steer, it re-fetches, which is now the current evidence (call 3).
            .with_script(tool_turn(
                "c4",
                "Bash",
                bash("curl -s localhost:8080/hello.html"),
            ))
            .with_script(text_turn(
                "Re-checked after the edit; hello.html is served.",
            )),
    );
    let deriver = ScriptedDeriver::scripted(vec![
        // Call 0 is the fetch that ran BEFORE the last edit.
        Some(vec![criterion(
            "hello.html is served over HTTP on port 8080",
            Some(0),
        )]),
        Some(vec![criterion(
            "hello.html is served over HTTP on port 8080",
            Some(3),
        )]),
    ]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver, done_check_settings())
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    let steers = steers(&recorder);
    // The proof this row exists for: the criterion DID carry a citation (call 0, a successful
    // fetch) and the run was steered anyway. A criterion with no evidence is row 1; only staleness
    // can reject a criterion that cited a real, successful call — so one steer here IS the rule
    // firing. The steer deliberately quotes only the criterion ("Not verified yet: …"), while the
    // why-distinction lives in `Unverified::explain()` for the visible final report; the staleness
    // wording itself is asserted at the unit level (verify.rs).
    assert_eq!(
        steers.len(),
        1,
        "the stale citation steered once: {steers:?}"
    );
    assert!(
        steers[0].contains("hello.html is served over HTTP on port 8080"),
        "the steer quotes the uncovered criterion: {}",
        steers[0]
    );
    assert!(
        steers[0].contains("Not verified yet"),
        "the steer uses the note's wording: {}",
        steers[0]
    );
    assert!(
        result.turns >= 5,
        "the run continued and re-checked: {} turns",
        result.turns
    );
    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "the re-fetch after the last edit clears the criterion"
    );
}

// --- row 3: a plain coding task needs its test run after the last edit ------------------------

#[tokio::test]
async fn a_coding_task_needs_a_test_run_after_the_last_edit() {
    // No endpoint, no artifact — the case the regex extractor cannot see at all. The run edits the
    // parser and claims done without ever running the suite.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c1", "Edit", edit("src/parser.rs")))
            .with_script(text_turn("Done — the parser bug is fixed."))
            // The steer lands and it runs the suite (call 1).
            .with_script(tool_turn("c2", "Bash", bash("cargo test -p jack-core")))
            .with_script(text_turn("The suite passes.")),
    );
    let deriver = ScriptedDeriver::scripted(vec![
        Some(vec![criterion("the tests pass", None)]),
        Some(vec![criterion("the tests pass", Some(1))]),
    ]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver, done_check_settings())
        .run_with(vec![user(CODING_REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    let steers = steers(&recorder);
    assert_eq!(
        steers.len(),
        1,
        "a coding task is held to its own check: {steers:?}"
    );
    assert!(
        steers[0].contains("the tests pass"),
        "the criterion is the request's own: {}",
        steers[0]
    );
    assert!(
        result.turns >= 3,
        "the run continued to run the suite: {} turns",
        result.turns
    );
}

// --- row 4: a research / no-change answer is NOT blocked ------------------------------------

#[tokio::test]
async fn a_research_answer_with_no_change_is_not_blocked() {
    // The usability guard, and the row that decides whether this is shippable: a run that changed
    // nothing has no freshness boundary, so a successful read is valid evidence and the answer
    // concludes on the first turn.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "c1",
                "Bash",
                bash("grep -n 'archive' ops/release.sh"),
            ))
            .with_script(text_turn(
                "The gate rejects it because the archive is unsigned; ops/release.sh:41 requires a \
                 signature.",
            )),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion(
        "the reason the gate rejects the archive is stated and cites the code",
        Some(0),
    )])]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver, done_check_settings())
        .run_with(vec![user(RESEARCH_REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    let steers = steers(&recorder);
    assert!(
        steers.is_empty(),
        "a read-only research answer must not be steered: {steers:?}"
    );
    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "the answer concludes on the first turn"
    );
    assert!(result.verified, "a gate-passed turn is verified");
    assert!(
        meta_feedback(&result.messages).is_empty(),
        "no steer was inserted into a research run"
    );
}

// --- the flag stays off ---------------------------------------------------------------------

#[tokio::test]
async fn the_check_is_inert_with_its_flag_off() {
    // The shipped default. The request is a coding one on purpose: it names no endpoint and no
    // artifact, so the OLDER regex end-state check cannot fire on it either, and the only thing
    // left that could steer this run is the done-check under test. That isolates one variable.
    //
    // (With a `hello.html`/`port 8080` request this row could not be read: that extractor blocks
    // independently of `done_check`, so a steer here would prove nothing about the flag.)
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c1", "Edit", edit("src/parser.rs")))
            .with_script(text_turn("Done — the parser bug is fixed.")),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion("the tests pass", None)])]);
    let recorder = Recorder::default();
    let result = agent(
        provider,
        deriver.clone(),
        VerificationSettings {
            done_check: false,
            ..done_check_settings()
        },
    )
    .run_with(vec![user(CODING_REQUEST)], Some(&recorder))
    .await
    .expect("the run completes");

    assert!(
        steers(&recorder).is_empty(),
        "the flag being off must not change the turn path"
    );
    assert_eq!(
        deriver.asked(),
        0,
        "the deriver is never called when the flag is off — no wasted side-call"
    );
    assert_eq!(result.outcome, TurnOutcome::EndTurn);
    assert_eq!(result.turns, 2, "the claim concluded without a steer");
}

// --- the axes CONST the rows reference are the live ones ------------------------------------

#[test]
fn the_rows_name_the_live_axis_ids() {
    // Cheap guard against a rename silently emptying `steers` above.
    assert_eq!(AXIS_A_CHECK, "verify_a");
    assert_eq!(AXIS_B_CHECK, "verify_b");
    assert_eq!(AXIS_C_CHECK, "verify_c");
    assert_eq!(CONFIRM_CHECK, "verify_confirm");
}
