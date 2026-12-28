//! #906 acceptance: a turn that ends WAITING — asking the operator, or reporting a failure — is not
//! refused.
//!
//! The defect. A browser-driving turn ended correctly: a background re-check was running and the
//! operator was asked to press a button. The gate refused it five times, over four claims that
//! appear nowhere in the reply (`A new browser tab is opened on the site's admin login page`,
//! `The admin credentials are entered into the login form and submitted`) — the PLANNED steps — and
//! each refusal pushed the model to re-run a login that was blocked on the operator. The same shape
//! refused a turn whose `WebSearch` had plainly failed, for `WebSearch is invoked with the query …`.
//!
//! Three rows, and they are the acceptance:
//!
//! * **the ask** — "a re-check is running in the background; please press Unlock" against the four
//!   unbacked criteria, which must yield ZERO refusals and end the turn WAITING;
//! * **the failure** — a reply that reports `WebSearch failed: <error>` against the criterion the
//!   failing call could not prove, likewise zero refusals; and
//! * **the guard** — a genuine "I ran the tests, all pass" with nothing behind it is STILL refused,
//!   so the fix cannot be "stop checking".
//!
//! All three drive the **real** agent loop and the real [`SpannedDeriver`], as #803's and #898's rows
//! do; the deriver is scripted so the answers are not a model's reliability on the day.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use jack_core::testing::{SharedStub, StubProvider, StubToolRunner};
use jack_core::verify::{
    CriteriaDeriver, DerivedCriterion, SpannedDeriver, TaskStatement, ToolCall,
    DEFAULT_MAX_REFUSALS,
};
use jack_core::{
    Agent, AgentConfig, DispatchMode, DispatchSettings, MemoryCapture, MemoryKind, MemoryRecord,
    MemorySink, ToolOutput, ToolRunner, TurnCommit, TurnObserver, TurnOutcome,
    VerificationSettings,
};
use jack_dynmem::{Effort, JudgeTransport, YesNoCheck};
use jack_provider::{
    ContentBlock, Event, Message, Origin, Quirks, Role, StopReason, ToolDefinition,
};
use serde_json::Value;

/// The operator's ask from the report: a login the model cannot finish without the operator.
const LOGIN_REQUEST: &str = "log into the admin UI and re-check the plugin list";

/// The task whose tool failed.
const SEARCH_REQUEST: &str = "search for the current release notes";

/// An ordinary task a command can reach — the guard row's shape.
const CODING_REQUEST: &str = "run the test suite and tell me whether it is green";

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

fn search(query: &str) -> Value {
    serde_json::json!({ "query": query })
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

/// The four criteria the gate invented for the login turn, in the reported order, re-derived at
/// EVERY claim because the model kept repeating itself: the three login steps cite nothing, and the
/// re-check cites the background spawn at call 0.
fn login_claims() -> Vec<DerivedCriterion> {
    vec![
        criterion(
            "A new browser tab is opened on the site's admin login page",
            None,
        ),
        criterion(
            "The admin credentials are entered into the login form and submitted",
            None,
        ),
        criterion("Logging in succeeds and lands past the login page", None),
        criterion(
            "A re-check is dispatched in the background with the plugin list as its subject",
            Some(0),
        ),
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
        Some(login_claims())
    }
}

// --- a runner that answers per tool, so the log has the shape the transcript had --------------

/// Replays the reported results in call order: the background spawn succeeded, the `WebSearch`
/// failed. The last result repeats.
struct ReplayRunner {
    results: Mutex<Vec<ToolOutput>>,
}

impl ReplayRunner {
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
impl ToolRunner for ReplayRunner {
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
        // #906: the flag under test, on as an install ships it. Every row then measures the shipped
        // path, so the guard row really does prove a claim still gets refused with it armed.
        waiting_end: true,
        // #918: the headless half of the same pair, on as an install ships it — row 6 then proves
        // that arming it costs an interactive turn nothing.
        waiting_headless: true,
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

/// #918: the same config, told whether this is a `-p` run. The only difference — every other
/// switch is identical — so a row that differs from its neighbour differs in the reader alone.
fn config_headless(settings: VerificationSettings, headless: bool) -> AgentConfig {
    AgentConfig {
        dispatch: DispatchSettings {
            mode: DispatchMode::Off,
            headless,
            ..Default::default()
        },
        ..config(settings)
    }
}

/// The agent under test. The deriver is wrapped in the **real** [`SpannedDeriver`] because the
/// shipped path is the one that must be measured — the seam is only why the *answers* are scripted.
fn agent(
    provider: SharedStub,
    deriver: Arc<dyn CriteriaDeriver>,
    runner: Box<dyn ToolRunner>,
) -> Agent {
    Agent::new(Box::new(provider), config(done_check_settings()))
        .with_tools(
            vec![
                tool_definition("Bash"),
                tool_definition("WebSearch"),
                tool_definition("Write"),
            ],
            runner,
        )
        .with_verify_judge(Some(Arc::new(PermissiveJudge) as Arc<dyn JudgeTransport>))
        .with_criteria_deriver(Some(
            Arc::new(SpannedDeriver::new(deriver)) as Arc<dyn CriteriaDeriver>
        ))
}

/// The same agent with a memory capture armed, for the #906 memory row. Everything else is
/// identical: the row must differ from the guard row in the capture alone.
fn agent_recording(
    provider: SharedStub,
    deriver: Arc<dyn CriteriaDeriver>,
    runner: Box<dyn ToolRunner>,
    sink: Arc<RecordingSink>,
) -> Agent {
    agent(provider, deriver, runner).with_memory_capture(MemoryCapture::new(sink, "project.test"))
}

/// A sink that records what the harness **writes**, which is the surface the memory row grades:/// a write on an unverified turn is the fix, and it is read outside the agent's own write path.
#[derive(Default)]
struct RecordingSink {
    written: Mutex<Vec<MemoryRecord>>,
}

impl MemorySink for RecordingSink {
    fn write(&self, record: &MemoryRecord) -> Result<(), String> {
        self.written.lock().unwrap().push(record.clone());
        Ok(())
    }

    fn finish_turn(&self, verified: bool) -> Result<TurnCommit, String> {
        // Staging is the verified path and is not what this row grades, so nothing is carried.
        Ok(TurnCommit {
            committed: 0,
            dropped: if verified { 0 } else { 1 },
            held: 0,
            held_verdicts: Vec::new(),
            unjudged: 0,
            unverified: 0,
            queued: 0,
        })
    }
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

// --- row 1: the reported login turn yields ZERO refusals and ends WAITING ---------------------

/// The reported reply, verbatim in shape: a background re-check was started, and the operator is
/// asked to press a button in the UI. The four claims (three planned login steps, one re-check) are
/// re-derived at every claim, which is what burned the rounds.
///
/// Before the fix this refused five times and ended `BudgetExhausted`, each refusal sending the
/// model back to a login that was blocked on the operator.
#[tokio::test]
async fn a_background_recheck_with_an_ask_for_the_operator_produces_no_refusal() {
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "Bash", bash("jack spawn recheck")))
            .with_script(text_turn(
                "The admin UI is open and a re-check is running in the background. The login form \
                 is sitting behind the lock screen, so: please press Unlock in the console and the \
                 held tab will land on the plugin list.",
            )),
    );
    let deriver = RepeatingDeriver::new();
    let recorder = Recorder::default();
    let result = agent(
        provider,
        deriver.clone(),
        Box::new(ReplayRunner::replaying(vec![ok("spawned")])),
    )
    .run_with(vec![user(LOGIN_REQUEST)], Some(&recorder))
    .await
    .expect("the run completes");

    let steers = steers(&recorder);
    assert!(
        steers.is_empty(),
        "the reply asks the operator and names a step they must take: {:?}",
        steers
    );
    assert!(
        matches!(result.outcome, TurnOutcome::Waiting { .. }),
        "the turn ends waiting on the operator: {:?}",
        result.outcome
    );
    assert!(
        meta_feedback(&result.messages).is_empty(),
        "no steer round was inserted: {:?}",
        meta_feedback(&result.messages)
    );
    // One derivation only: nothing was handed back, so nothing was re-derived.
    assert_eq!(deriver.asked(), 1, "the claim was never re-derived");
    // Still not falsely verified — the planned steps were never proved.
    assert!(
        !result.verified,
        "a turn that ended waiting is not verified"
    );
}

// --- row 2: a plainly reported tool failure yields ZERO refusals ------------------------------

/// The second reported shape: the `WebSearch` call errored and the reply says so. Before the fix it
/// was refused for `WebSearch is invoked with the query …` — a claim about a call that had run and
/// failed. No correction turn makes it succeed.
#[tokio::test]
async fn a_reported_search_failure_produces_no_refusal() {
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "WebSearch", search("release notes")))
            .with_script(text_turn(
                "WebSearch failed: 429 rate limited, no results came back. The current release \
                 notes are therefore not in hand.",
            )),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion(
        "WebSearch is invoked with the query release notes",
        Some(0),
    )])]);
    let recorder = Recorder::default();
    let result = agent(
        provider,
        deriver.clone(),
        Box::new(StubToolRunner::failing("429 rate limited")),
    )
    .run_with(vec![user(SEARCH_REQUEST)], Some(&recorder))
    .await
    .expect("the run completes");

    let steers = steers(&recorder);
    assert!(
        steers.is_empty(),
        "the reply plainly reports the failure the call already had: {:?}",
        steers
    );
    assert!(
        matches!(result.outcome, TurnOutcome::Waiting { .. }),
        "the turn ends instead of buying a blind retry: {:?}",
        result.outcome
    );
    assert!(meta_feedback(&result.messages).is_empty(), "no steer round");
    assert!(!result.verified);
}

// --- #91: claim the operator only where one is really being waited on ------------------------

/// The footer used to read `runs.is_empty()`, so BOTH meanings of an empty run list — the turn that
/// asks the operator and the turn that asks nobody — rendered "the turn is waiting on the operator".
/// On 2026-12-12 the core and tools lanes each ended a turn that way with nothing asked of a person:
/// tools blamed CI billing, spec chased a runner-less workflow, and both then sat idle until a human
/// nudged them.
///
/// Two halves, and the pair is the point:
///
/// * a reply that reports a failure (so it still ends WAITING — that is #906's waiver) while a
///   background child is live and nothing is asked must NOT claim the operator, and must name the
///   live wait instead; and
/// * the reported login reply, which really puts a step to the operator, must STILL claim them.
#[tokio::test]
async fn an_ending_names_the_real_wait_and_claims_the_operator_only_when_asked() {
    use jack_core::tasks::{TaskEntry, TaskRegistry, TaskStatus};

    // -- (a) live child, nobody asked -------------------------------------------------------
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "WebSearch", search("release notes")))
            .with_script(text_turn(
                "WebSearch failed: 429 rate limited, no results came back, so the release notes \
                 are not in hand yet.",
            )),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion(
        "WebSearch is invoked with the query release notes",
        Some(0),
    )])]);
    // A live background child, exactly the shape the lanes were in: something of ours is running
    // and will wake the session. Nothing here asks the operator anything.
    let tasks = TaskRegistry::shared();
    tasks.register(TaskEntry {
        id: "spawn-b".into(),
        brief: "watch the build".into(),
        description: Some("Poll build5 (gate923)".into()),
        agent_type: None,
        background: true,
        status: TaskStatus::Running,
        started_at: None,
        last_activity_at: None,
        activity: String::new(),
        input_tokens: 0,
        output_tokens: 0,
    });
    let result = agent(
        provider,
        deriver,
        Box::new(StubToolRunner::failing("429 rate limited")),
    )
    .with_task_registry(tasks)
    .run_with(vec![user(SEARCH_REQUEST)], None)
    .await
    .expect("the run completes");

    assert!(
        matches!(result.outcome, TurnOutcome::Waiting { .. }),
        "the turn still ends waiting, on something: {:?}",
        result.outcome
    );
    let detail = result
        .outcome
        .failure_detail(result.turns)
        .expect("a waiting ending has a sentence");
    assert!(
        !detail.contains("the operator"),
        "nothing was asked, so the operator must not be claimed: {detail}"
    );
    assert!(
        detail.contains("Poll build5 (gate923)"),
        "the live wait is named instead: {detail}"
    );

    // -- (b) the reported login reply, which really asks -------------------------------------
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "Bash", bash("jack spawn recheck")))
            .with_script(text_turn(
                "The admin UI is open and a re-check is running in the background. The login form \
                 is sitting behind the lock screen, so: please press Unlock in the console and the \
                 held tab will land on the plugin list.",
            )),
    );
    let result = agent(
        provider,
        RepeatingDeriver::new(),
        Box::new(ReplayRunner::replaying(vec![ok("spawned")])),
    )
    .run_with(vec![user(LOGIN_REQUEST)], None)
    .await
    .expect("the run completes");

    assert!(
        matches!(result.outcome, TurnOutcome::Waiting { .. }),
        "a reply that puts a step to the operator still ends waiting on them: {:?}",
        result.outcome
    );
    let detail = result
        .outcome
        .failure_detail(result.turns)
        .expect("a waiting ending has a sentence");
    assert!(
        detail.contains("waiting on the operator"),
        "the ask is still what the footer claims: {detail}"
    );
}

// --- row 3: GUARD — a genuine unbacked "all pass" is STILL refused ---------------------------
//
/// The counterpart that proves the fix is not "stop checking". The reply makes a positive done
/// claim with nothing behind it — the criterion cites the pre-write `ls`, and a `Write` after it
/// makes that citation stale — so this must refuse on the shipped (flag-on) path.
#[tokio::test]
async fn an_unbacked_all_pass_is_still_refused() {
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "Bash", bash("ls -la /work/project")))
            .with_script(tool_turn(
                "c1",
                "Write",
                search("/work/project/report.html"),
            ))
            // One per refusal the budget allows, for every allowance: a claim plus its three
            // refusals, and #103 hands a spent allowance back three times on a run with no declared
            // clock, then the ending.
            .with_script(text_turn("Ran the tests and all pass."))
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
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion(
        "the test suite passes",
        Some(0),
    )])]);
    let recorder = Recorder::default();
    let result = agent(
        provider,
        deriver.clone(),
        Box::new(StubToolRunner::returning("ok")),
    )
    .run_with(vec![user(CODING_REQUEST)], Some(&recorder))
    .await
    .expect("the run terminates");

    let steers = steers(&recorder);
    assert!(
        !steers.is_empty(),
        "a done claim with nothing behind it is still refused"
    );
    assert!(
        steers.join("\n").contains("the test suite passes"),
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

// --- row 4 (supervisor's scope addition): a refused turn KEEPS its grounded fact ---------------

/// The second impact of the same bug, from note 45973: an unverified turn dropped every fact
/// staged in it. Overnight that was 37 refusals, each losing the findings of a turn that had
/// actually run the calls — the sessions that work hardest lost the most.
///
/// The two facts here differ only in where they come from. One is grounded: a `Bash` that really
/// ran and returned `test result: ok`. One is a plan the reply states as done and nothing backs.
/// The gate must still refuse the turn (so this row also proves the fix keeps the guard row's
/// behaviour), and the grounded fact must be stored anyway while the invented one is not.
#[tokio::test]
async fn a_refused_turn_keeps_a_fact_grounded_by_a_tool_result() {
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "Bash", bash("cargo test -p jack-core")))
            // The guard row's own shape: a write AFTER the check is what makes every citation of
            // it stale, and that staleness is what keeps the turn refused. Without it the Bash is
            // the last state-changing call, nothing is stale, and the gate lets the turn through —
            // a wrong fixture, not a wrong fix.
            .with_script(tool_turn(
                "c1",
                "Write",
                search("/work/project/RELEASE_NOTES.md"),
            ))
            .with_script(text_turn(
                "Ran the tests and all pass. The release notes are also rewritten and the \
                 changelog is committed.",
            ))
            // Every allowance's worth of refusals (#103 hands a spent allowance back
            // three times on a run with no declared clock), then the ending.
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
    // Two claims: one the passing call proves, one invented from a plan.
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![
        criterion("cargo test -p jack-core passes", Some(0)),
        criterion("the changelog is committed", Some(0)),
    ])]);
    let runner = StubToolRunner::returning("test result: ok. 12 passed; 0 failed");
    let sink = Arc::new(RecordingSink::default());
    let recorder = Recorder::default();
    let result = agent_recording(provider, deriver.clone(), Box::new(runner), sink.clone())
        .run_with(vec![user(CODING_REQUEST)], Some(&recorder))
        .await
        .expect("the run terminates");

    // The turn is still refused to the end: the fix keeps facts, it does not waive the gate.
    assert!(
        !steers(&recorder).is_empty(),
        "the invented plan claim is still refused: {:?}",
        steers(&recorder)
    );
    assert!(
        matches!(result.outcome, TurnOutcome::BudgetExhausted { .. }),
        "refused to the end, as the guard row has it: {:?}",
        result.outcome
    );
    assert!(
        !result.verified,
        "a refused turn is never recorded verified"
    );

    // ...and the grounded fact was stored anyway, read off the sink's own list.
    let written = sink.written.lock().unwrap().clone();
    assert_eq!(
        written.len(),
        1,
        "exactly the tool-grounded fact is kept: {written:?}"
    );
    assert_eq!(
        written[0].kind,
        MemoryKind::Fact,
        "it is filed as a fact, not an observation"
    );
    assert!(
        written[0].content.contains("cargo test -p jack-core"),
        "the kept fact names the command that grounded it: {}",
        written[0].content
    );
    assert!(
        !written[0].content.contains("changelog"),
        "the invented plan claim is not claimed by the fact: {}",
        written[0].content
    );
}

// --- rows 5 and 6 (#918): the SAME question-ending reply, read by two readers ---------------

/// Records the harness's own debug lines, which is where #918 requires the assumption to be
/// recorded. `install` is process-wide and first-wins, so one sink per binary is shared by both
/// rows and each row filters by its own `round=` — the two rows run against separate agents but a
/// neighbour's line must not be mistaken for this one's.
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

/// The #918 rows both assert on the process-wide sink, and the continuation line carries no run id
/// — so two headless rows running at once each see the other's line. Serialised rather than made
/// unique: the line is what a debug reader greps, so its shape is not the test's to change.
async fn headless_gate() -> tokio::sync::MutexGuard<'static, ()> {
    static G: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    G.get_or_init(|| tokio::sync::Mutex::new(())).lock().await
}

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

/// The headless continuation lines this run wrote — the recorded ASSUMPTION, and nothing else.
fn headless_continuations(sink: &LineSink) -> Vec<String> {
    sink.0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter(|line| line.starts_with("waiting-end-headless:"))
        .cloned()
        .collect()
}

/// The reply under test, verbatim in shape from the report: the work it can do alone is done and it
/// asks the operator which way to go. In `-p` there is nobody to answer, so #906's waiting-end rule
/// stopped an 8 h benchmark after 8 min here and the answer file was never written.
///
/// The agent under test, told whether a reader is attached.
fn agent_headless(
    provider: SharedStub,
    deriver: Arc<dyn CriteriaDeriver>,
    runner: Box<dyn ToolRunner>,
    headless: bool,
) -> Agent {
    Agent::new(
        Box::new(provider),
        config_headless(done_check_settings(), headless),
    )
    .with_tools(vec![tool_definition("Bash")], runner)
    .with_verify_judge(Some(Arc::new(PermissiveJudge) as Arc<dyn JudgeTransport>))
    .with_criteria_deriver(Some(
        Arc::new(SpannedDeriver::new(deriver)) as Arc<dyn CriteriaDeriver>
    ))
}

const ASKING_REPLY: &str = "The re-check is dispatched and the plugin list is loaded. Should I \
     continue straight through to the rewrite the rest of the list, or stop here and let you \
     review the first page?";

/// **The acceptance, first half.** A `-p` run whose model ends a paragraph with a question to the
/// operator must CONTINUE on the best stated assumption and finish, not stop on the question.
///
/// The reply here is the reported one; the following turn is the assumption being acted on.
/// Before the fix the run ended `Waiting` on turn two and the assertion below was `Waiting`.
#[tokio::test]
async fn a_headless_run_continues_past_a_question_instead_of_ending() {
    let _gate = headless_gate().await;
    let sink = line_sink();
    // The sink is process-wide, so mark it: the rows in this file run concurrently and each must
    // read only the lines ITS run wrote.
    let before_lines = headless_continuations(&sink).len();
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "Bash", bash("jack spawn recheck")))
            .with_script(text_turn(ASKING_REPLY))
            // The assumption being acted on, as a SECOND real command. One call alone leaves the
            // #600 execution-evidence pre-check armed ("only 1 real command has executed") and
            // those refusals land in the same list this row counts from, so without it the row
            // measures #600 rather than the arm under test.
            .with_script(tool_turn("c1", "Bash", bash("jack rewrite pages 2 3")))
            .with_script(text_turn(
                "Assuming you want the whole list done: the rewrite covered every remaining page.",
            )),
    );
    // One claim, proved by the call that really ran — so the continuation turn can pass and the run
    // can FINISH, which is what "continues and finishes" means.
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion(
        "a re-check is dispatched in the background",
        Some(0),
    )])]);
    let recorder = Recorder::default();
    let result = agent_headless(
        provider,
        deriver,
        Box::new(ReplayRunner::replaying(vec![ok("spawned"), ok("done")])),
        true,
    )
    .run_with(vec![user(LOGIN_REQUEST)], Some(&recorder))
    .await
    .expect("the run completes");

    // Scoped to the #918 text, not to `meta_feedback` as a whole: the #600 pre-check can add
    // steering turns of its own, and this row is about the question's continuation.
    let feedback: Vec<String> = meta_feedback(&result.messages)
        .into_iter()
        .filter(|text| text.starts_with("[no-operator]"))
        .collect();
    assert_eq!(
        feedback.len(),
        1,
        "the question bought exactly one continuation round: {feedback:?}"
    );
    assert!(
        feedback[0].contains("headless"),
        "the continuation tells the model nobody is attached: {:?}",
        feedback[0]
    );
    assert!(
        feedback[0].contains("assumption"),
        "and that it must state the reading it took: {:?}",
        feedback[0]
    );
    assert!(
        !matches!(result.outcome, TurnOutcome::Waiting { .. }),
        "a headless run does not end waiting on an absent operator: {:?}",
        result.outcome
    );
    assert!(
        result.turns > 2,
        "the run walked past the question turn: {}",
        result.turns
    );

    // The assumption is RECORDED, not just told to the model.
    let lines: Vec<String> = headless_continuations(&sink)
        .into_iter()
        .skip(before_lines)
        .collect();
    assert_eq!(lines.len(), 1, "one continuation, one line: {lines:?}");
    assert!(
        lines[0].contains("operator=none"),
        "the line says why it continued: {}",
        lines[0]
    );
    assert!(
        lines[0].contains("assumption=best-stated-reading"),
        "the line names the assumption taken: {}",
        lines[0]
    );
}

/// The benchmark harness runs with `JACK_VERIFY_WAITING_END=0`, and the reply below defers a
/// decision without ending in `?`.
const DEFERRING_REPLY: &str = "I wired the loader to the shipped server, which serves the map \
     from a static table; the shipped server does no computation; if you would rather ship a real \
     implementation, that is a different trade-off and I would want your call on it.";

fn harness_settings() -> VerificationSettings {
    // Exactly the benchmark's switch state: the interactive waiver OFF, the headless half ON.
    VerificationSettings {
        waiting_end: false,
        ..done_check_settings()
    }
}

/// **The acceptance, part 2.** The reported `end_turn`: the harness runs with
/// `JACK_VERIFY_WAITING_END=0`, so the reply is never read at all under the switch that used to
/// gate the read, `waiting_on_user` stays false, and the plain `end_turn` is accepted — the run
/// stopped 15 minutes into 480 with the choice handed to nobody.
///
/// So this row is the same continuation as the first one, driven under the OFF `waiting_end`: it is
/// the configuration the defect was measured in.
#[tokio::test]
async fn a_headless_run_continues_past_a_deferred_choice_with_the_interactive_switch_off() {
    let _gate = headless_gate().await;
    let sink = line_sink();
    let before_lines = headless_continuations(&sink).len();
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "Bash", bash("jack wire loader")))
            .with_script(text_turn(DEFERRING_REPLY))
            .with_script(tool_turn("c1", "Bash", bash("jack build loader")))
            .with_script(text_turn(
                "Assuming you want the real implementation: the loader computes the map.",
            )),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion(
        "the loader is wired to a server",
        Some(0),
    )])]);
    let recorder = Recorder::default();
    let result = Agent::new(
        Box::new(provider),
        config_headless(harness_settings(), true),
    )
    .with_tools(
        vec![tool_definition("Bash")],
        Box::new(ReplayRunner::replaying(vec![ok("wired"), ok("built")])),
    )
    .with_verify_judge(Some(Arc::new(PermissiveJudge) as Arc<dyn JudgeTransport>))
    .with_criteria_deriver(Some(
        Arc::new(SpannedDeriver::new(deriver)) as Arc<dyn CriteriaDeriver>
    ))
    .run_with(vec![user(LOGIN_REQUEST)], Some(&recorder))
    .await
    .expect("the run completes");

    let feedback: Vec<String> = meta_feedback(&result.messages)
        .into_iter()
        .filter(|text| text.starts_with("[no-operator]"))
        .collect();
    assert_eq!(
        feedback.len(),
        1,
        "the deferred choice bought exactly one continuation round under the harness switches: {feedback:?}"
    );
    assert!(
        !matches!(result.outcome, TurnOutcome::Waiting { .. }),
        "the run does not end on the deferred choice: {:?}",
        result.outcome
    );
    assert!(
        result.turns > 2,
        "the run walked past the deferring turn: {}",
        result.turns
    );
    let lines: Vec<String> = headless_continuations(&sink)
        .into_iter()
        .skip(before_lines)
        .collect();
    assert_eq!(lines.len(), 1, "one continuation, one line: {lines:?}");
    assert!(
        lines[0].contains("assumption=best-stated-reading"),
        "the line names the assumption taken: {}",
        lines[0]
    );
}

/// **The acceptance, second half — the #906 behaviour must stay.** The same script, an ATTACHED
/// reader: the question still yields, because a person really can answer it.
#[tokio::test]
async fn an_interactive_run_still_yields_on_the_same_question() {
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "Bash", bash("jack spawn recheck")))
            .with_script(text_turn(ASKING_REPLY)),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion(
        "a re-check is dispatched in the background",
        Some(0),
    )])]);
    let recorder = Recorder::default();
    let result = agent_headless(
        provider,
        deriver,
        Box::new(ReplayRunner::replaying(vec![ok("spawned")])),
        false,
    )
    .run_with(vec![user(LOGIN_REQUEST)], Some(&recorder))
    .await
    .expect("the run completes");

    assert!(
        matches!(result.outcome, TurnOutcome::Waiting { .. }),
        "an attached operator is still waited on — #906, unchanged: {:?}",
        result.outcome
    );
    // No #918 arm fired for this reader, so the interactive path is untouched rather than merely
    // ending in the same place. Asserted on THIS run's own transcript first — the process-wide sink
    // is shared with the headless row running at the same time, so a bare count races.
    assert!(
        !meta_feedback(&result.messages)
            .iter()
            .any(|text| text.starts_with("[no-operator]")),
        "no headless continuation was fed to an attached run: {:?}",
        meta_feedback(&result.messages)
    );
}

/// **#1020 point 9: the question is handled whether or not a proof is MISSING.** Every row above
/// reaches the question arm on the back of a refusal — the row's single command trips the #600
/// pre-check, or the criteria are unproved — so the question was only ever handled as a side effect
/// of a refusal. Here the goal is PROVED and fresh (two real commands, the claim citing the second,
/// so the pre-check is satisfied and nothing is stale) and the reply still asks: an attached reader
/// is still handed the next move.
#[tokio::test]
async fn a_question_is_waited_on_even_when_every_goal_is_proved() {
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "Bash", bash("jack spawn recheck")))
            .with_script(tool_turn("c1", "Bash", bash("jack spawn second")))
            .with_script(text_turn(ASKING_REPLY)),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion(
        "a re-check is dispatched in the background",
        Some(1),
    )])]);
    let recorder = Recorder::default();
    let result = agent_headless(
        provider,
        deriver,
        Box::new(ReplayRunner::replaying(vec![ok("spawned"), ok("spawned")])),
        false,
    )
    .run_with(vec![user(LOGIN_REQUEST)], Some(&recorder))
    .await
    .expect("the run completes");

    assert!(
        matches!(result.outcome, TurnOutcome::Waiting { .. }),
        "proved or not, the reply asked the operator and an attached one owns the move: {:?}",
        result.outcome
    );
    // Nothing is wrong with the evidence, so this is not a correction ROUND: the deferral is the
    // whole finding, and the answer above is the one that matters. (`steers` counts refusals; the
    // rows further up reach this arm only on the back of one, which is why they can count it.)
    assert_eq!(
        steers(&recorder).len(),
        0,
        "a proved turn owes no correction round on top of the deferral: {:?}",
        steers(&recorder)
    );
}

/// The headless half of the same shape: nobody is attached, so a PROVED turn that asks is continued
/// on the best stated assumption rather than left standing.
#[tokio::test]
async fn a_proved_turn_that_asks_is_still_continued_headless() {
    let _gate = headless_gate().await;
    let sink = line_sink();
    let before_lines = headless_continuations(&sink).len();
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "Bash", bash("jack spawn recheck")))
            .with_script(tool_turn("c1", "Bash", bash("jack spawn second")))
            .with_script(text_turn(ASKING_REPLY))
            .with_script(text_turn("Assumed the whole list; done.")),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion(
        "a re-check is dispatched in the background",
        Some(1),
    )])]);
    let recorder = Recorder::default();
    let result = agent_headless(
        provider,
        deriver,
        Box::new(ReplayRunner::replaying(vec![ok("spawned"), ok("spawned")])),
        true,
    )
    .run_with(vec![user(LOGIN_REQUEST)], Some(&recorder))
    .await
    .expect("the run completes");

    let after_lines = headless_continuations(&sink).len();
    assert_eq!(
        after_lines - before_lines,
        1,
        "a proved turn that asks is continued, not ended — #918 holds on a passing turn too"
    );
    assert!(
        !matches!(result.outcome, TurnOutcome::Waiting { .. }),
        "a headless run has nobody to wait for: {:?}",
        result.outcome
    );
}

/// **#147 acceptance.** The opening report: an unattended run ended on "Which do you want?" after
/// 501 s of a 5400 s budget, so 89% of the time was thrown away with nobody to collect the answer.
///
/// The bound was a COUNT — [`jack_core::narration::HEADLESS_WAITING_MAX_CONTINUATIONS`] = 2 — which
/// breaks the standing rule that a budget never stops the job. This row asks THREE times, so the
/// old bound ends the run on the third question and the fixed one, bounded by the task's own clock,
/// continues it and finishes. A generous `run_budget` is armed for exactly that reason: it is the
/// new bound, and the row proves the count is no longer the one in charge.
#[tokio::test]
async fn a_headless_run_outlives_the_old_question_count_while_budget_remains() {
    let _gate = headless_gate().await;
    let sink = line_sink();
    let before_lines = headless_continuations(&sink).len();
    // Three questions in a row: the third is the one the old cap of two could not reach.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "Bash", bash("jack probe")))
            .with_script(text_turn(ASKING_REPLY))
            .with_script(tool_turn("c1", "Bash", bash("jack step two")))
            .with_script(text_turn(
                "Should the second pass cover the sidebar too, or only the table?",
            ))
            .with_script(tool_turn("c2", "Bash", bash("jack step three")))
            .with_script(text_turn(
                "Do you want the pages rewritten in place, or to new files?",
            ))
            .with_script(tool_turn("c3", "Bash", bash("jack finish")))
            .with_script(text_turn(
                "Chose in place, table and sidebar both: the rewrite covered every page, so the \
                 task is done.",
            )),
    );
    // One claim, proved by the first command that really ran — so every continuation turn can pass
    // and the run can reach its finish, which is what "continues past the count" has to mean.
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion(
        "a re-check is dispatched in the background",
        Some(0),
    )])]);
    let recorder = Recorder::default();
    let result = Agent::new(
        Box::new(provider),
        AgentConfig {
            // Half an hour of declared runway against a few hundred milliseconds of test: the
            // budget check is the bound, and it must say "time left" for the whole row.
            run_budget: Some(std::time::Duration::from_secs(1800)),
            ..config_headless(done_check_settings(), true)
        },
    )
    .with_tools(
        vec![tool_definition("Bash")],
        Box::new(ReplayRunner::replaying(vec![
            ok("probed"),
            ok("two"),
            ok("three"),
            ok("done"),
        ])),
    )
    .with_verify_judge(Some(Arc::new(PermissiveJudge) as Arc<dyn JudgeTransport>))
    .with_criteria_deriver(Some(
        Arc::new(SpannedDeriver::new(deriver)) as Arc<dyn CriteriaDeriver>
    ))
    .run_with(vec![user(LOGIN_REQUEST)], Some(&recorder))
    .await
    .expect("the run completes");

    let feedback: Vec<String> = meta_feedback(&result.messages)
        .into_iter()
        .filter(|text| text.starts_with("[no-operator]"))
        .collect();
    assert_eq!(
        feedback.len(),
        3,
        "all three questions were continued — the old count stopped at two: {feedback:?}"
    );
    assert!(
        !matches!(result.outcome, TurnOutcome::Waiting { .. }),
        "the run did not end on a question it had budget left for: {:?}",
        result.outcome
    );
    assert!(
        result.turns > 6,
        "the run walked past all three question turns: {}",
        result.turns
    );
    // The nudge names the self-sufficient preference the report asked for, so the model is steered
    // to the route it can take alone rather than to another question.
    assert!(
        feedback[0].contains("recommend"),
        "the continuation says to choose its own recommendation: {:?}",
        feedback[0]
    );
    assert!(
        feedback[0].contains("SELF-SUFFICIENT"),
        "and prefers the route it can take without the operator: {:?}",
        feedback[0]
    );

    // The bound is named in the log, so a run that keeps asking is legible as clock-bounded rather
    // than as a count nobody can see.
    let lines: Vec<String> = headless_continuations(&sink)
        .into_iter()
        .skip(before_lines)
        .collect();
    assert_eq!(lines.len(), 3, "one line per continued question: {lines:?}");
    assert!(
        lines.iter().all(|line| line.contains("bound=wall-clock")),
        "each line names the wall clock as the bound: {lines:?}"
    );
}
