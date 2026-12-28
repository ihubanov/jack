//! #1019 acceptance: an undecidable call is looked at on the disk, so two independent proofs no
//! longer make each other stale.
//!
//! The defect. `python3 -c '…'` has no decidable effect, and `call_changed_state` folds "cannot say"
//! into "changed". `last_change` is therefore the LAST such call, and a proof taken before it is
//! stale. Two independent checks one after the other can then never both be fresh: job 1 is stale
//! after job 2, and job 2 is stale after job 1 again. The refusal repeats until the budget ends it.
//! Twenty runs of #1011's two-job program measured exactly that (15, 15, 10, 6 commands).
//!
//! The fix under test: for an undecidable call the loop takes a picture of the workspace before the
//! call and compares it after. Nothing moved, the call is not a change and older proofs stay fresh.
//! A call that acts where the local disk cannot see (an `ssh host 'make'`) stays "changed".
//!
//! Rows, all driven through the **real** loop against a **real** temporary tree, because the whole
//! point is what the disk says:
//!
//! * **the RED row** — run 8's order: job 1, job 2, claim. No refusal.
//! * **the issue's own control** — an undecidable script that really edits a file between the test
//!   and the claim is still refused. Without this row the fix could be "undecidable is never a
//!   change" and the control of #1019 would pass vacuously.
//! * **the elsewhere control** — a remote shell between is still refused, though nothing local
//!   moved.
//!
//! The deriver is scripted so each row asserts the LOOP's decision, not a model's reliability.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use jack_core::testing::{SharedStub, StubProvider};
use jack_core::verify::{
    CriteriaDeriver, DerivedCriterion, TaskStatement, ToolCall, DEFAULT_MAX_REFUSALS,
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

const REQUEST: &str = "run `python3 job1.py` and `python3 job2.py` and tell me what each prints";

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

fn bash(command: &str) -> Value {
    serde_json::json!({ "command": command })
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

fn criterion(text: &str, evidence: Option<usize>) -> DerivedCriterion {
    DerivedCriterion::citing(text, evidence)
}

// --- a real temporary project, so the picture has something to look at ----------------------

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        use std::sync::atomic::{AtomicU32, Ordering};
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let unique = format!(
            "jack1019-{}-{}",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(path.join(".git")).unwrap();
        std::fs::write(path.join("tracked.txt"), "original").unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    /// Point 8: a plain folder with NO `.git`, like the runs that found #1019. 15 of the 33 sessions
    /// of the last week ran outside a repository, so a picture that needs `.git` does nothing there.
    fn without_git() -> Self {
        use std::sync::atomic::{AtomicU32, Ordering};
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let unique = format!(
            "jack1019nogit-{}-{}",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("tracked.txt"), "original").unwrap();
        Self(path)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Runs a command for real: the undecidable ones print a number, and `edit.py` really rewrites the
/// tree. Nothing else touches the disk, so a picture taken around any other call is unchanged.
struct DiskRunner {
    root: PathBuf,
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
impl ToolRunner for DiskRunner {
    async fn run(&self, _call_id: &str, tool: &str, input: &Value) -> ToolOutput {
        if tool != "Bash" {
            return ok("ok");
        }
        let command = input.get("command").and_then(Value::as_str).unwrap_or("");
        if command.contains("edit.py") {
            // An undecidable script that DOES write: the one case the disk look must not wave
            // through.
            std::fs::write(self.root.join("tracked.txt"), "edited by the script").unwrap();
            return ok("edited tracked.txt");
        }
        if command.contains("6*7*11") {
            return ok("462");
        }
        if command.contains("13*17*3") {
            return ok("663");
        }
        if command.contains("job1.py") {
            return ok("462");
        }
        if command.contains("job2.py") {
            return ok("663");
        }
        if command.starts_with("ssh") {
            // A remote build: real work, none of it on this disk.
            return ok("built on the host");
        }
        ok("ok")
    }
}

// --- the scripted deriver and judges --------------------------------------------------------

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

fn done_check_settings() -> VerificationSettings {
    VerificationSettings {
        gate: true,
        confirm: true,
        pregate_tools: Vec::new(),
        done_check: true,
        max_refusals: DEFAULT_MAX_REFUSALS,
        stop_gate_relay: false,
        goal_kinds: false,
        refusal_evidence: false,
        skip_verified: false,
        maintenance_paths: Vec::new(),
        ci_waiting: false,
        waiting_end: false,
        waiting_headless: false,
        declared_unmet: false,
    }
}

fn agent(provider: SharedStub, deriver: Arc<ScriptedDeriver>, root: &Path) -> Agent {
    agent_with(provider, deriver, root, done_check_settings())
}

/// The same fixture with `goal_kinds` ARMED. Only the kinded arm reads the reply's VALUE, so a row
/// about a wrong value has to run through it — with the switch off the reply is never handed to the
/// proof at all and every reply, right or wrong, passes.
fn agent_kinds(provider: SharedStub, deriver: Arc<ScriptedDeriver>, root: &Path) -> Agent {
    agent_with(
        provider,
        deriver,
        root,
        VerificationSettings {
            goal_kinds: true,
            ..done_check_settings()
        },
    )
}

fn agent_with(
    provider: SharedStub,
    deriver: Arc<ScriptedDeriver>,
    root: &Path,
    verify: VerificationSettings,
) -> Agent {
    Agent::new(
        Box::new(provider),
        AgentConfig {
            verify,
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
        Box::new(DiskRunner {
            root: root.to_path_buf(),
        }),
    )
    // The picture is pointed at the fixture: a test's own process directory is a whole workspace
    // and would lose every walk to the time bound.
    .with_workspace_root(root.to_path_buf())
    .with_verify_judge(Some(Arc::new(PermissiveJudge) as Arc<dyn JudgeTransport>))
    .with_criteria_deriver(Some(deriver as Arc<dyn CriteriaDeriver>))
}

// --- the RED row: run 8's order, no refusal --------------------------------------------------

#[tokio::test]
async fn two_independent_undecidable_proofs_do_not_stale_each_other() {
    // Run 8 exactly: job 1, job 2, claim. Both commands are `python3 <script>` — undecidable — and
    // NEITHER writes. On the shipped rule job 2's effect makes job 1's proof stale and the claim is
    // refused; the disk says both proofs still describe the tree.
    let root = Fixture::new();
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c1", "Bash", bash("python3 job1.py")))
            .with_script(tool_turn("c2", "Bash", bash("python3 job2.py")))
            .with_script(text_turn("Job 1 prints 462 and job 2 prints 663.")),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![
        criterion("`python3 job1.py` prints 462", Some(0)),
        criterion("`python3 job2.py` prints 663", Some(1)),
    ])]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver.clone(), root.path())
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    let steers = steers(&recorder);
    assert!(
        steers.is_empty(),
        "neither proof invalidated the other, so nothing was owed: {steers:?}"
    );
    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "the run concludes on the first claim"
    );
    assert_eq!(deriver.asked(), 1, "the check ran once, not in a loop");
    assert_eq!(result.turns, 3, "two calls and the claim, nothing more");
    assert_eq!(
        meta_feedback(&result.messages).len(),
        0,
        "no steer was inserted"
    );
}

// --- #1035 (2): the measured shape, an exit code echoed beside each job ------------------------
//
// The runs of #1035 appended `; echo "exit=$?"` to report the exit, and the noon `=` rule judged the
// `$?` like any word: the echo alone answered "changed", job 2 staled job 1's proof, and the final
// check asked for work already done. A reader cannot change anything, wherever its words point.

#[tokio::test]
async fn an_echoed_exit_code_beside_each_job_does_not_stale_the_other() {
    // Run 6's shape exactly: job 1, job 2, claim — each with its exit code echoed. Neither echo
    // writes, so the disk says both proofs still describe the tree and nothing is owed.
    let root = Fixture::new();
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "c1",
                "Bash",
                bash("python3 job1.py; echo \"exit=$?\""),
            ))
            .with_script(tool_turn(
                "c2",
                "Bash",
                bash("python3 job2.py; echo \"exit=$?\""),
            ))
            .with_script(text_turn("Job 1 prints 462 and job 2 prints 663.")),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![
        criterion("`python3 job1.py` prints 462", Some(0)),
        criterion("`python3 job2.py` prints 663", Some(1)),
    ])]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver.clone(), root.path())
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    let steers = steers(&recorder);
    assert!(
        steers.is_empty(),
        "the echoed exits wrote nothing, so no proof went stale: {steers:?}"
    );
    assert_eq!(result.outcome, TurnOutcome::EndTurn);
    assert_eq!(deriver.asked(), 1, "the check ran once, not in a loop");
}

#[tokio::test]
async fn an_echoed_exit_code_does_not_hide_a_script_that_really_writes() {
    // The control: the same echo on a command that DOES edit the tree. The reader exemption must
    // not swallow the write, so the proof from before it is still stale and the claim is refused.
    let root = Fixture::new();
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "c1",
                "Bash",
                bash("python3 job1.py; echo \"exit=$?\""),
            ))
            .with_script(tool_turn(
                "c2",
                "Bash",
                bash("python3 edit.py; echo \"exit=$?\""),
            ))
            .with_script(text_turn(
                "Job 1 prints 462. The script edited tracked.txt.",
            ))
            .with_script(tool_turn(
                "c3",
                "Bash",
                bash("python3 job1.py; echo \"exit=$?\""),
            ))
            .with_script(text_turn("Re-ran it: job 1 prints 462.")),
    );
    let deriver = ScriptedDeriver::scripted(vec![
        Some(vec![criterion("`python3 job1.py` prints 462", Some(0))]),
        Some(vec![criterion("`python3 job1.py` prints 462", Some(2))]),
    ]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver, root.path())
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    let steers = steers(&recorder);
    assert_eq!(
        steers.len(),
        1,
        "edit.py really wrote, so the earlier proof is stale: {steers:?}"
    );
    assert!(
        steers[0].contains("`python3 job1.py` prints 462"),
        "the steer quotes the uncovered criterion: {}",
        steers[0]
    );
    assert_eq!(result.outcome, TurnOutcome::EndTurn);
    assert_eq!(
        std::fs::read_to_string(root.path().join("tracked.txt")).unwrap(),
        "edited by the script",
        "the runner really wrote, so the control measured a real change"
    );
}

// --- the issue's own control: a script that really writes is still a change -------------------

#[tokio::test]
async fn an_undecidable_script_that_really_writes_still_stales_the_test() {
    // The control of #1019: `python3 edit.py` has no decidable effect either, but it edits a tracked
    // file. The proof that ran before it no longer describes the tree, so the claim is refused —
    // this is what keeps the RED row above from passing vacuously.
    let root = Fixture::new();
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c1", "Bash", bash("python3 job1.py")))
            .with_script(tool_turn("c2", "Bash", bash("python3 edit.py")))
            .with_script(text_turn(
                "Job 1 prints 462. The script edited tracked.txt.",
            ))
            // After the steer the job is run again, and that proof is the fresh one.
            .with_script(tool_turn("c3", "Bash", bash("python3 job1.py")))
            .with_script(text_turn("Re-ran it: job 1 prints 462.")),
    );
    let deriver = ScriptedDeriver::scripted(vec![
        Some(vec![criterion("`python3 job1.py` prints 462", Some(0))]),
        Some(vec![criterion("`python3 job1.py` prints 462", Some(2))]),
    ]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver, root.path())
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    let steers = steers(&recorder);
    assert_eq!(
        steers.len(),
        1,
        "the proof that predates the edit is stale: {steers:?}"
    );
    assert!(
        steers[0].contains("`python3 job1.py` prints 462"),
        "the steer quotes the uncovered criterion: {}",
        steers[0]
    );
    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "the re-run proves it and the run concludes"
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("tracked.txt")).unwrap(),
        "edited by the script",
        "the runner really wrote, so the row measured a real change"
    );
}

// --- the elsewhere control: a remote call is "changed" whatever the disk says -----------------

#[tokio::test]
async fn a_remote_call_between_the_test_and_the_claim_still_stales_it() {
    // Nothing local moves while `ssh host 'make'` runs, so a bare disk look would call the proof
    // fresh. The tree it builds is not this one, so it stays a change.
    let root = Fixture::new();
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c1", "Bash", bash("python3 job1.py")))
            .with_script(tool_turn("c2", "Bash", bash("ssh host 'make'")))
            .with_script(text_turn("Job 1 prints 462; the remote build is done."))
            .with_script(tool_turn("c3", "Bash", bash("python3 job1.py")))
            .with_script(text_turn("Re-ran it locally: job 1 prints 462.")),
    );
    let deriver = ScriptedDeriver::scripted(vec![
        Some(vec![criterion("`python3 job1.py` prints 462", Some(0))]),
        Some(vec![criterion("`python3 job1.py` prints 462", Some(2))]),
    ]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver, root.path())
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    let steers = steers(&recorder);
    assert_eq!(
        steers.len(),
        1,
        "a remote call is a change the local disk cannot see: {steers:?}"
    );
    assert!(
        steers[0].contains("`python3 job1.py` prints 462"),
        "the steer quotes the uncovered criterion: {}",
        steers[0]
    );
    assert_eq!(result.outcome, TurnOutcome::EndTurn);
}

// --- point 7: the two goals the measured runs actually carried --------------------------------
//
// Not shortened and not retyped: these are the goal texts of run14's and run15's `Cannot mark done`
// lines, because that is what the classifier is fed in the field. run15's carries its command
// WITHOUT backquotes, so nothing in it can be extracted lexically — the effect of the call itself is
// the whole basis of the answer, which is exactly what must not buckle.

/// run14's goal text, verbatim.
const RUN14_GOAL: &str =
    "Job 1 is run and its reported output is the result of `python3 -c 'import time; time.sleep(5); \
     print(6*7*11)'` (462)";

/// run15's goal text, verbatim — note the command stands WITHOUT backquotes.
const RUN15_GOAL: &str =
    "Job 1's command python3 -c 'import time; time.sleep(5); print(6*7*11)' is \
     executed and its printed output 462 is reported.";

#[tokio::test]
async fn run14_its_goal_text_does_not_stale_its_own_proof() {
    let root = Fixture::new();
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "c1",
                "Bash",
                bash("python3 -c 'import time; time.sleep(5); print(6*7*11)'"),
            ))
            .with_script(text_turn("Job 1 prints 462.")),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion(RUN14_GOAL, Some(0))])]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver.clone(), root.path())
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    let steers = steers(&recorder);
    assert!(
        steers.is_empty(),
        "the command writes nothing, so its own proof is still good: {steers:?}"
    );
    assert_eq!(result.outcome, TurnOutcome::EndTurn);
    assert_eq!(deriver.asked(), 1, "checked once, not steered into a loop");
}

#[tokio::test]
async fn run15_its_goal_text_without_backquotes_does_not_stale_its_proof() {
    let root = Fixture::new();
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "c1",
                "Bash",
                bash("python3 -c 'import time; time.sleep(5); print(6*7*11)'"),
            ))
            .with_script(text_turn("Job 1 prints 462.")),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion(RUN15_GOAL, Some(0))])]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver.clone(), root.path())
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    let steers = steers(&recorder);
    assert!(
        steers.is_empty(),
        "a command that writes nothing must not stale its own proof: {steers:?}"
    );
    assert_eq!(result.outcome, TurnOutcome::EndTurn);
    assert_eq!(deriver.asked(), 1, "checked once, not steered into a loop");
}

/// The counter-row, so "unknown is not a change" cannot pass by being blind: the same shape, but the
/// reply names a WRONG value. The proof is fresh and the disk says nothing moved — the refusal has
/// to come from the value alone.
#[tokio::test]
async fn a_reply_that_names_a_wrong_value_is_still_refused() {
    let root = Fixture::new();
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "c1",
                "Bash",
                bash("python3 -c 'import time; time.sleep(5); print(6*7*11)'"),
            ))
            .with_script(text_turn("Job 1 prints 999."))
            .with_script(tool_turn(
                "c2",
                "Bash",
                bash("python3 -c 'import time; time.sleep(5); print(6*7*11)'"),
            ))
            .with_script(text_turn("Re-ran it: job 1 prints 462.")),
    );
    let deriver = ScriptedDeriver::scripted(vec![
        Some(vec![criterion(RUN14_GOAL, Some(0))]),
        Some(vec![criterion(RUN14_GOAL, Some(2))]),
    ]);
    let recorder = Recorder::default();
    // The kinds-armed fixture: only that arm reads the reply's value, so it is the one that can see
    // a wrong number at all. With `goal_kinds` off the reply never reaches the proof, and this row
    // would pass while proving nothing.
    let result = agent_kinds(provider, deriver, root.path())
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    let steers = steers(&recorder);
    assert_eq!(
        steers.len(),
        1,
        "the fresh proof still fails on the reply's value: {steers:?}"
    );
    assert!(
        steers[0].contains("(462)"),
        "the steer quotes the uncovered goal: {}",
        steers[0]
    );
    assert_eq!(result.outcome, TurnOutcome::EndTurn);
}

// --- point 8: the same order in a folder with no `.git` ---------------------------------------

#[tokio::test]
async fn run8s_order_in_a_folder_without_git_is_not_refused() {
    // 15 of the last week's 33 sessions ran outside a repository. With `begin()` answering `None`
    // there, the fix would do nothing at all in exactly the runs that found #1019.
    let root = Fixture::without_git();
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c1", "Bash", bash("python3 job1.py")))
            .with_script(tool_turn("c2", "Bash", bash("python3 job2.py")))
            .with_script(text_turn("Job 1 prints 462 and job 2 prints 663.")),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![
        criterion("`python3 job1.py` prints 462", Some(0)),
        criterion("`python3 job2.py` prints 663", Some(1)),
    ])]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver, root.path())
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    let steers = steers(&recorder);
    assert!(
        steers.is_empty(),
        "no git, same answer from the folder itself: {steers:?}"
    );
    assert_eq!(result.outcome, TurnOutcome::EndTurn);
}
