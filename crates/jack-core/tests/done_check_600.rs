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
    CriteriaDeriver, DerivedCriterion, Evidence, EvidenceConfidence, EvidenceSource, TaskStatement,
    ToolCall, AXIS_A_CHECK, AXIS_B_CHECK, AXIS_C_CHECK, CONFIRM_CHECK, DEFAULT_MAX_REFUSALS,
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
    DerivedCriterion::citing(text, evidence)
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
        // #647: the shipped refusal budget, so these rows keep their one-correction shape.
        max_refusals: DEFAULT_MAX_REFUSALS,
        // #661 (B): off, so these rows measure #600's done-check and not the relay fix.
        stop_gate_relay: false,
        // #814: off, so these rows measure #600 itself and not the per-kind rules.
        goal_kinds: false,
        // #680 lever 2 (1): off — these rows are about the done-check, not the evidence rule.
        refusal_evidence: false,
        // #680 lever 2 (2): off, so this row measures the shipped path.
        skip_verified: false,
        // #731 (A): nothing declared, so the maintenance intent never fires and these rows measure
        // the shipped #600 evidence bar — a single Write is still refused.
        maintenance_paths: Vec::new(),
        ci_waiting: false,
        // #906: off, so these rows keep measuring #600 alone and not the waiting end.
        waiting_end: false,
        waiting_headless: false,
        declared_unmet: false,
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

/// The `prevented` observations: the axis and the reason the loop refused to conclude a second time.
/// This is the bound's own record, and nothing before the bound row below read it.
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

// --- row 1b (#768): every done-check round logs the goal-list hash ----------------------------

/// The ask this row uses. Deliberately its own text: every test in this binary shares ONE
/// process-wide debug sink (the seam is first-wins), so the lines are filtered by this task's key
/// and a neighbour's round cannot be mistaken for one of ours.
const TELEMETRY_REQUEST: &str = "sweep today's conversations into a digest";

#[derive(Default)]
struct LineSink(Mutex<Vec<String>>);

impl jack_provider::debug::DebugSink for LineSink {
    fn log(&self, message: &str) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(message.to_string());
    }
}

/// Install the recorder once and hand it to every row that reads it.
fn line_sink() -> Arc<LineSink> {
    static SINK: std::sync::OnceLock<Arc<LineSink>> = std::sync::OnceLock::new();
    SINK.get_or_init(|| {
        let sink = Arc::new(LineSink::default());
        assert!(
            jack_provider::debug::install(sink.clone()),
            "the first install in this test binary wins the process-wide sink"
        );
        sink
    })
    .clone()
}

/// `name=value` out of one debug line, for the fields this row compares.
fn field(line: &str, name: &str) -> Option<String> {
    let at = line.find(&format!("{name}="))? + name.len() + 1;
    line[at..]
        .split_whitespace()
        .next()
        .map(std::string::ToString::to_string)
}

/// **The telemetry the issue asks for.** #768's operator could not see WHY the goal list moved
/// eight times in fifteen minutes: the trace showed a re-derivation, never the list's identity
/// across rounds. One line per done-check round now carries the goal-list hash, so two rounds
/// judging the SAME list — the fix working — and two rounds judging different ones — the drift —
/// are different facts in the log.
///
/// The two runs here are the monitor wake in miniature: the same `Agent`, the same ask, two `run`s.
/// The second run must inherit the goal list (a `source=cached` line, no second side-call) and its
/// hash must equal the first's. A wake cannot change the ask, so it must not change the hash.
///
/// Deliberately asserts only what the fix GUARANTEES. Whether the second run ends `passed` or on a
/// spent budget is #768's other half and is pinned in `verify.rs`; here the subject is the trace.
#[tokio::test]
async fn every_done_check_round_logs_its_goal_list_hash() {
    let sink = line_sink();
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            // The first run: it does the work and claims done.
            .with_script(tool_turn(
                "c1",
                "Bash",
                bash("curl -s localhost:8080/hello.html"),
            ))
            .with_script(text_turn("Done — hello.html is served."))
            // The wake: a fresh `run` over the same ask, with its own log. Scripted twice because
            // a reused goal list drops its run-local citation, so the wake is owed a correction
            // turn and can claim done again.
            .with_script(tool_turn(
                "c2",
                "Bash",
                bash("curl -s localhost:8080/hello.html"),
            ))
            .with_script(text_turn("Done — hello.html is served."))
            .with_script(tool_turn(
                "c3",
                "Bash",
                bash("curl -s localhost:8080/hello.html"),
            ))
            .with_script(text_turn("Done — hello.html is served.")),
    );
    // Position 0 is the fetch, and each run rebuilds its log from empty, so the same citation is
    // call 0 in both runs.
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion(
        "hello.html is served over HTTP on port 8080",
        Some(0),
    )])]);
    // ONE agent for both runs: the ledger that holds the goal list is per agent, and a fresh
    // `Agent` would of course have nothing to reuse — which is the trap this row must not fall in.
    let agent = agent(provider, deriver.clone(), done_check_settings());
    let _ = agent.run_with(vec![user(TELEMETRY_REQUEST)], None).await;
    let _ = agent.run_with(vec![user(TELEMETRY_REQUEST)], None).await;

    let key = jack_core::verify::task_key(TELEMETRY_REQUEST);
    let prefix = format!("done-check: task={key} ");
    let lines: Vec<String> = sink
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter(|line| line.starts_with(&prefix))
        .cloned()
        .collect();

    let derived: Vec<&String> = lines
        .iter()
        .filter(|line| line.contains("source=derived"))
        .collect();
    let cached: Vec<&String> = lines
        .iter()
        .filter(|line| line.contains("source=cached"))
        .collect();
    assert_eq!(
        derived.len(),
        1,
        "one derivation for the whole task, not one per wake: {lines:#?}"
    );
    // The wake reuses the list, so it logs `source=cached` on **every done-check round it runs** —
    // not once. This row's own doc says the subject is the trace and that "whether the second run
    // ends `passed` or on a spent budget is #768's other half"; a round count is that other half,
    // so pinning `len() == 1` asserted a number this test does not own. What the fix guarantees is
    // that a cached line EXISTS for the wake (the side-call was not repeated) and that it names the
    // same list — both asserted below and in the hash check.
    assert!(
        !cached.is_empty(),
        "the wake reuses the derived list and says so with a source=cached line: {lines:#?}"
    );
    assert_eq!(
        deriver.asked(),
        1,
        "and the side-call really did not run again: {lines:#?}"
    );

    // The property the line exists to expose: the hash is the SAME across the wake.
    let hash = field(derived[0], "goal_list").expect("the derivation line states the hash");
    assert!(
        !hash.is_empty() && hash != "0",
        "the line carries a real digest, not the empty-list placeholder: {}",
        derived[0]
    );
    assert_eq!(
        field(cached[0], "goal_list").as_deref(),
        Some(hash.as_str()),
        "a wake cannot change the ask, so it must not change the goal-list hash"
    );

    // And every ROUND line names the list it judged. This is the issue's actual ask — a reader
    // must be able to see, round by round, whether the goal posts moved — so a round line without
    // the hash, or with a different one under the same task, is the defect.
    let rounds: Vec<&String> = lines
        .iter()
        .filter(|line| line.contains("round="))
        .collect();
    assert!(
        !rounds.is_empty(),
        "the done-check ran, so at least one round line exists: {lines:#?}"
    );
    for line in &rounds {
        assert_eq!(
            field(line, "goal_list").as_deref(),
            Some(hash.as_str()),
            "a round line must name the list it judged: {line}"
        );
        assert!(
            line.contains("round=block") || line.contains("round=passed"),
            "and say what came of it: {line}"
        );
    }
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
    // #600: the run reads the file before editing it. That is ordinary work AND it matters here —
    // the four execution-evidence pre-checks run ahead of the criteria gate, and a log holding a
    // single `Edit` is refused by check (4) before this row's own criterion could ever be scored.
    // Two real actions clears it, so the row still pins the criterion gate it was written for.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "Bash", bash("cat src/parser.rs")))
            .with_script(tool_turn("c1", "Edit", edit("src/parser.rs")))
            .with_script(text_turn("Done — the parser bug is fixed."))
            // The steer lands and it runs the suite (call 2).
            .with_script(tool_turn("c2", "Bash", bash("cargo test -p jack-core")))
            .with_script(text_turn("The suite passes.")),
    );
    let deriver = ScriptedDeriver::scripted(vec![
        Some(vec![criterion("the tests pass", None)]),
        // Call 2 is the suite run — the id shifted by one when the leading read was added.
        Some(vec![criterion("the tests pass", Some(2))]),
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
                bash("grep -n 'archive' scripts/release.sh"),
            ))
            .with_script(text_turn(
                "The gate rejects it because the archive is unsigned; scripts/release.sh:41 requires a \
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

// --- row 5: the BOUND — a criterion still unsatisfied at the bound is REPORTED, never passed ---

#[tokio::test]
async fn a_criterion_still_unverified_at_the_bound_is_reported_not_passed() {
    // Every row above clears after ONE steer, so none of them can tell "the gate steered, then the
    // criterion was satisfied" from "the gate steers forever, and a run that never satisfies it is
    // somehow still recorded as done". This row is the only one that keeps the criterion
    // unsatisfied: the deriver returns the SAME `evidence: None` criterion at every done-claim, so
    // the second claim cannot clear it.
    //
    // The shape it pins is the gate's BOUND, not its steer: every claim is refused, the run keeps
    // being told what is unsatisfied, and it ends `BudgetExhausted` with `verified: false` after
    // recording `stop_gate_verdict(axis, "prevented", score, reason)`. #821/#103 makes the bound
    // four allowances rather than one, because a spent allowance hands itself back — three times, on
    // a run with no declared clock — so this run is read, edit, then sixteen claims, and still
    // ends refused.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            // #600: read before edit, for the same reason as row 3 — a single-`Edit` log is refused
            // by the execution-evidence check (4) ahead of the criteria gate, and this row is about
            // the gate's BOUND, so it has to reach the gate. Two real actions clears check (4).
            .with_script(tool_turn("c0", "Bash", bash("cat src/parser.rs")))
            .with_script(tool_turn("c1", "Edit", edit("src/parser.rs")))
            .with_script(text_turn("Done — the parser bug is fixed."))
            // The steer lands, and the model claims done AGAIN without running the suite.
            //
            // #821/#103: enough further claims for EVERY allowance. The shipped budget is three
            // refusals; at the end of each three the spent budget hands the allowance back (a spent
            // budget may not end the job by itself) and #103 does that three times on a run with no
            // declared clock, so four allowances of three are refused before the last claim finds
            // the fourth spent — sixteen claims in all, four per allowance. A run that stops here would end
            // on an empty stream instead of a spent budget, which is what this row is about.
            .with_script(text_turn("Done — I am confident the parser bug is fixed."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident."))
            .with_script(text_turn("Done — still confident.")),
    );
    // The same criterion, unsatisfied, both times. The `ScriptedDeriver` repeats its last answer
    // once the script runs out, so this is the honest shape: nothing in the log ever covers it.
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion("the tests pass", None)])]);
    let recorder = Recorder::default();
    let result = agent(provider.clone(), deriver.clone(), done_check_settings())
        .run_with(vec![user(CODING_REQUEST)], Some(&recorder))
        .await
        .expect("the run terminates");

    // The never-silent-pass invariant, which is the whole point of this row. #647: at the bound the
    // run says its refusal budget is spent (`BudgetExhausted`), never that the check passed.
    assert!(
        matches!(result.outcome, TurnOutcome::BudgetExhausted { .. }),
        "a criterion still unsatisfied at the bound is refused, not passed",
    );
    assert!(
        !result.verified,
        "a prevented turn is never recorded as verified"
    );

    // The bound: one refusal per claim right up to the allowance, and the block re-reported at
    // every one. #103 makes the bound four allowances on a run with no declared clock (each spent
    // one hands itself back, three times), so SIXTEEN refusals is the shape — three refusals and the
    // trigger that spends an allowance, four times over, with the last block ending the run — and
    // the reason must be the SAME criterion every time, because it was never once silently passed.
    let steers = steers(&recorder);
    assert_eq!(
        steers.len(),
        16,
        "the criterion blocked at every claim, and was never silently passed: {steers:?}"
    );
    assert!(
        steers.windows(2).all(|pair| pair[0] == pair[1]),
        "the same criterion, still unverified at the bound: {steers:?}"
    );
    assert!(
        steers[0].contains("the tests pass"),
        "the steer quotes the criterion it could not verify: {}",
        steers[0]
    );
    let feedback = meta_feedback(&result.messages);
    // FIFTEEN meta messages for sixteen blocks: a steer per blocked claim except the last, which
    // ENDS the run rather than steering again — and each of the three blocks that spent an allowance
    // in between is rewritten as a regrant notice carrying its reason.
    assert_eq!(
        feedback.len(),
        15,
        "a steer per handed-back refusal, the regrant notice, and none for the ending block: \
         {feedback:?}"
    );
    assert_eq!(
        provider.requests().len(),
        18,
        "read, edit, the claim, then every refusal until all four allowances were spent"
    );
    assert_eq!(
        result.turns, 18,
        "the loop asked eighteen times and then stopped"
    );

    // The bound is REPORTED: the observer carries a `prevented` verdict on the done-check's axis,
    // and the reason names the criterion — so the operator can see what was never checked rather
    // than reading a silent success.
    // ONE prevention per spent allowance, so FOUR in all (#821/#103) — the three blocks that spend
    // an allowance and the one that ends the run on the last. Each is reported rather than
    // swallowed, which is what this row is about; the count is four because the job kept working
    // between them instead of dying at the first.
    let prevented = prevented(&recorder);
    assert_eq!(
        prevented.len(),
        4,
        "each spend is reported, not swallowed: {prevented:?}"
    );
    assert_eq!(
        prevented[0].0, "A",
        "the prevention rides the verification axis (AXIS_VERIFICATION)"
    );
    assert!(
        prevented[0].1.contains("the tests pass"),
        "the reported reason names the criterion still unverified: {}",
        prevented[0].1
    );
    assert!(
        deriver.asked() >= 2,
        "the criterion was re-derived at the second done-claim (asked {} times)",
        deriver.asked()
    );
}

// --- row 6: a ZERO-TOOL answer — the usability gate row (iv) never reached ---------------------
//
// Row 4 above scripts a `Bash` grep, so `used` is NOT empty and the read-only classification is
// what makes it a read. The genuinely uncovered path is the one with no tool call AT ALL: the model
// answers in plain text, `used` is empty, `pregate_runs` still returns true (it returns true when
// `pregate_tools` is empty, which is the shipped default), and `stop_verify` still runs with an
// empty log. That path is the usability gate — a text-only answer is the most common shape in the
// product and the cheapest to over-block.

#[tokio::test]
async fn a_zero_tool_answer_with_no_criteria_concludes_unsteered() {
    // THE CONTRACT. With no tool call the log is empty, so there is no evidence to cite and nothing
    // a criterion could be grounded in. The deriver's legitimate answer for a request that names
    // nothing checkable is `{"criteria":[]}` — [`jack_core::verify::parse_derived`] documents the
    // empty array as "this request names nothing checkable", not as a failure — and code must then
    // conclude. Asserted here because no row reached the zero-tool path before this one.
    let provider = SharedStub::new(StubProvider::new(Quirks::VANILLA).with_script(text_turn(
        "The gate rejects the archive because it is unsigned; see scripts/release.sh:41.",
    )));
    let deriver = ScriptedDeriver::scripted(vec![Some(Vec::new())]);
    let recorder = Recorder::default();
    let result = agent(provider.clone(), deriver.clone(), done_check_settings())
        .run_with(vec![user(RESEARCH_REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    assert!(
        steers(&recorder).is_empty(),
        "a zero-tool answer with no criteria must not be steered: {:?}",
        steers(&recorder)
    );
    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "the answer concludes on the first turn"
    );
    assert!(result.verified, "a gate-passed zero-tool turn is verified");
    assert!(
        meta_feedback(&result.messages).is_empty(),
        "no steer was inserted into a text-only run"
    );
    assert_eq!(result.turns, 1, "one model call, no continuation");
    assert_eq!(provider.requests().len(), 1, "the loop did not ask again");
    // The zero-tool path really was the one exercised: the deriver was handed an EMPTY call log,
    // which is what distinguishes this row from row 4 (`…|1calls`).
    let seen = deriver.seen.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![format!("{RESEARCH_REQUEST}|0calls")],
        "the deriver ran with no tool call to cite: {seen:?}"
    );
}

#[tokio::test]
async fn a_zero_tool_answer_with_an_uncitable_criterion_now_concludes() {
    // #800: the same zero-tool path, and this time the deriver DOES return a criterion — one with
    // `evidence: None`. On an empty log there is no call it could ever have cited, so the criterion
    // is "not checkable here" rather than unverified, and the answer concludes on the first turn.
    //
    // The reply carries a world-claim word ("fails") on purpose: that keeps the #800 conversational
    // SKIP from firing, so this row pins the verify.rs half on its own. A reply without one would be
    // skipped before the criteria were ever judged and would prove nothing about `NoEvidence`.
    //
    // Before the fix this run was `BudgetExhausted` / `!verified` after one steer and one re-block:
    // a text-only answer was blocked forever by an evidence bar it had no means to reach. That is
    // the over-blocking failure row (iv) exists to forbid, not the conservative direction of #600's
    // rule — the live `ProviderDeriver` is asked to return `null` when no call shows a criterion,
    // which on a zero-tool answer is every criterion.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(text_turn(
                "The gate rejects the archive because the signature check fails.",
            ))
            // Never requested now: the criterion no longer blocks, so there is no correction turn.
            // Kept so a regression to the old behaviour fails on the OUTCOME, not the stub.
            .with_script(text_turn(
                "It is unsigned, so the gate rejects it. I cannot show you a command for that.",
            )),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion(
        "the reason the gate rejects the archive is stated and cites the code",
        None,
    )])]);
    let recorder = Recorder::default();
    let result = agent(provider.clone(), deriver, done_check_settings())
        .run_with(vec![user(RESEARCH_REQUEST)], Some(&recorder))
        .await
        .expect("the run terminates");

    assert!(
        steers(&recorder).is_empty(),
        "an uncitable criterion on an empty log must not be steered: {:?}",
        steers(&recorder)
    );
    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "the answer concludes on the first turn instead of being refused to the bound"
    );
    assert!(
        meta_feedback(&result.messages).is_empty(),
        "no steer was inserted, so no correction turn was paid for"
    );
    assert_eq!(result.turns, 1, "one model call, no continuation");
    assert_eq!(provider.requests().len(), 1, "the loop did not ask again");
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
            ci_waiting: false,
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

// --- #609 Stage 0: a model assertion can no longer close a goal ------------------------------

#[tokio::test]
async fn a_done_that_rests_on_a_model_assertion_is_now_blocked() {
    // **The Stage 0 regression.** This is the false "done" §1 of #609 describes, driven through
    // the real loop.
    //
    // The run edits the parser and then claims the bug is fixed. Its only "evidence" for that
    // claim is its own say-so — the criterion cites a real, successful, fresh call (#600 accepts
    // all three of those), and classifies it honestly as `model_assertion`. Before Stage 0 that
    // combination closed the goal and the run ended `EndTurn` on an unverified claim; a `claim` with
    // no evidence bar was a pass. Now the gate refuses it.
    //
    // The log is shaped so NOTHING else can block this run, which is what makes the row prove the
    // §4 gate specifically:
    //   * two *real actions* (`Edit` + `Bash`), because #600's `too_few_commands` check refuses a
    //     claim resting on at most one — with only the `Edit` it would have fired first and this
    //     row would have passed with the evidence gate removed entirely, i.e. vacuously;
    //   * the last call succeeds, so `terminal_error` cannot fire;
    //   * the cited call is the newest one, so it is fresh.
    // Everything #600 checks is satisfied; only "is this evidence?" is not.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c1", "Edit", edit("src/parser.rs")))
            .with_script(tool_turn(
                "c2",
                "Bash",
                bash("git diff --stat src/parser.rs"),
            ))
            .with_script(text_turn("Done — the parser bug is fixed."))
            // The steer is refused, the model claims done again with the same bare assertion, and
            // the run is ended by the loop rather than concluding.
            //
            // #821/#103: enough further claims for EVERY allowance (four of three on a run with no
            // declared clock: three, the trigger, three, the trigger, three, the trigger, three, and
            // the claim that finds the last spent). A run that stopped claiming would end on an
            // empty stream rather than on the refusal that is being measured.
            .with_script(text_turn("Done — the parser bug is fixed."))
            .with_script(text_turn("Done — the parser bug is fixed."))
            .with_script(text_turn("Done — the parser bug is fixed."))
            .with_script(text_turn("Done — the parser bug is fixed."))
            .with_script(text_turn("Done — the parser bug is fixed."))
            .with_script(text_turn("Done — the parser bug is fixed."))
            .with_script(text_turn("Done — the parser bug is fixed."))
            .with_script(text_turn("Done — the parser bug is fixed."))
            .with_script(text_turn("Done — the parser bug is fixed."))
            .with_script(text_turn("Done — the parser bug is fixed."))
            .with_script(text_turn("Done — the parser bug is fixed."))
            .with_script(text_turn("Done — the parser bug is fixed."))
            .with_script(text_turn("Done — the parser bug is fixed."))
            .with_script(text_turn("Done — the parser bug is fixed."))
            .with_script(text_turn("Done — the parser bug is fixed.")),
    );
    // Both claims classify their evidence as the model's own assertion: the log shows the edit and
    // the diff, i.e. the *work*, and nothing that MEASURED the fix. It cites call #1 (the `Bash`),
    // which is real, successful and fresh — so #600 accepts the citation and ONLY the §4 evidence
    // bar refuses it. Citing a call that is not in the log would make this row pass for the wrong
    // reason (a `Missing` citation), which is why the id is #1 and not something absent.
    let assertion = || {
        DerivedCriterion::claiming(
            "the parser bug is fixed",
            Evidence::Observation {
                what: "the parser bug is fixed".into(),
                id: 1,
                confidence: EvidenceConfidence::Observed,
                source: EvidenceSource::ModelAssertion,
                measured: None,
            },
        )
    };
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![assertion()]), Some(vec![assertion()])]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver.clone(), done_check_settings())
        .run_with(vec![user(CODING_REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    let steers = steers(&recorder);
    assert!(
        !steers.is_empty(),
        "the model-assertion close is REFUSED: {steers:?}"
    );
    assert!(
        steers[0].contains("the parser bug is fixed"),
        "the steer quotes the goal it will not close: {}",
        steers[0]
    );
    assert!(
        steers[0].contains("acceptance script"),
        "the steer names the four sources that WOULD count: {}",
        steers[0]
    );
    assert!(
        !steers[0].contains("Not verified yet"),
        "this is the §4 refusal, not the #600 steer — the model has to RUN a check, not do more \
         of the task: {}",
        steers[0]
    );
    assert_ne!(
        result.outcome,
        TurnOutcome::EndTurn,
        "the run must NOT conclude on an unmeasured claim (got {:?})",
        result.outcome
    );
    assert_eq!(
        deriver.asked(),
        16,
        "re-asked at every claim across all four allowances, so a satisfied criterion could still \
         clear"
    );
}

#[tokio::test]
async fn a_done_that_rests_on_a_test_runner_observation_still_closes() {
    // **The positive control for the row above.** Same task, same call log, same fresh citation —
    // the only difference is that the evidence was MEASURED by a test runner instead of asserted.
    // Without this row, `a_done_that_rests_on_a_model_assertion_is_now_blocked` would also pass if
    // the gate simply refused everything, so the pair is what pins the gate's direction.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c1", "Edit", edit("src/parser.rs")))
            .with_script(tool_turn(
                "c2",
                "Bash",
                bash("cargo test -p parser 2>&1 | tail -5"),
            ))
            .with_script(text_turn(
                "Done — the parser bug is fixed; the suite is green.",
            )),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![DerivedCriterion::claiming(
        "the parser bug is fixed",
        Evidence::Observation {
            what: "the parser bug is fixed".into(),
            id: 1,
            confidence: EvidenceConfidence::Observed,
            source: EvidenceSource::TestRunner,
            measured: None,
        },
    )])]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver, done_check_settings())
        .run_with(vec![user(CODING_REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    let steers = steers(&recorder);
    assert!(
        steers.is_empty(),
        "an observed test-runner result closes the goal, so nothing steers: {steers:?}"
    );
    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "the measured claim concludes"
    );
    assert_eq!(result.turns, 3, "no steer, so no correction turn");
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
