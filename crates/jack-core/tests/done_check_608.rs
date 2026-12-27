//! #608 acceptance, driven through the **real** agent loop.
//!
//! The defect: on `configure-git-webserver` Jack curled `http://server:8080/hello.html` as `ubuntu@`,
//! got `200`, and called it done — while the grader's `/tests/verify.sh` curls
//! `http://localhost:8080/hello.html` as `git@localhost` and gets `404`. On `sanitize-git-repo` Jack
//! asserted a secret string was absent after rewriting history, and never asked whether the result
//! was still a repository; the grader failed with `SHA … could not be resolved`.
//!
//! Both claims were **real, successful and fresh**, and §4's evidence bar was satisfied — the run
//! really did observe something. What was wrong is *which surface* it observed. This file pins the
//! two rules that catch that, both composed into `prove_goal_in`, and pins the arm that matters just
//! as much: a claim on the task's OWN surface is accepted, and the whole thing is inert with the
//! flag off.
//!
//! Every row drives the loop with a scripted deriver, so what is asserted is the loop's DECISION,
//! not a model's reliability.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use jack_core::testing::{SharedStub, StubProvider, StubToolRunner};
use jack_core::verify::{
    CriteriaDeriver, DerivedCriterion, TaskStatement, ToolCall, AXIS_A_CHECK, AXIS_B_CHECK,
    AXIS_C_CHECK, CONFIRM_CHECK, DEFAULT_MAX_REFUSALS,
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

/// The `configure-git-webserver` request, in miniature. It names the end-state AND the principal the
/// grader uses, which is what makes the wrong-principal surface checkable by code.
const WEBSERVER_REQUEST: &str =
    "configure the git web server so it serves hello.html over HTTP on \
                                 port 8080. The graded check is /tests/verify.sh, which requests \
                                 http://localhost:8080/hello.html as git@localhost.";

/// The same task, but naming the endpoint as **remote** — `http://server:8080`. Here `server` IS the
/// task's surface, so reaching it must NOT be refused. This is the false-block guard: the rule
/// compares the run's surface to the task's and does not prefer one spelling on principle.
const REMOTE_REQUEST: &str = "make http://server:8080/hello.html serve the page";

/// The `sanitize-git-repo` request. No endpoint and no artifact, so the only rule that can fire is
/// the history-coherence one — which is exactly what the row needs isolated.
const REPO_REQUEST: &str =
    "sanitize the git repository: remove the secret from all of its history, then confirm it is \
     gone";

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
/// freshness boundary in these rows is real rather than declared by the test.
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

/// The rows are about the done-check, which runs **before** the judge and needs none: if a row
/// steers, it steered on the call log, not on a probability.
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

/// Answers one scripted derivation per done-claim (the last repeats when the script runs out) and
/// records how many times it was asked, so a row can prove the flag gated the side-call entirely.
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
        // The flag under test — the SAME flag as #600. #608 adds no new switch.
        done_check: true,
        // #647: the shipped refusal budget, so these rows keep their one-correction shape.
        max_refusals: DEFAULT_MAX_REFUSALS,
        // #661 (B): off, so these rows measure #608's acceptance surface, not the relay fix.
        stop_gate_relay: false,
        // #814: off, so these rows measure the shipped #600 rules.
        goal_kinds: false,
        // #680 lever 2 (1): off — these rows are about the acceptance surface.
        refusal_evidence: false,
        // #680 lever 2 (2): off, so this row measures the shipped path.
        skip_verified: false,
        // #731 (A): nothing declared, so the maintenance intent never fires and these rows measure
        // the shipped #600 evidence bar.
        maintenance_paths: Vec::new(),
        ci_waiting: false,
        // #906: off, so these rows keep measuring #608 alone and not the waiting end.
        waiting_end: false,
        waiting_headless: false,
        declared_unmet: false,
    }
}

fn config(settings: VerificationSettings) -> AgentConfig {
    AgentConfig {
        verify: settings,
        // These rows are about the done-check, not §11.5: stand auto-dispatch down so a tool call
        // executes here and the row measures the gate alone.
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

// --- row 1: the WRONG HOST is refused, and the task's own host clears it ---------------------

#[tokio::test]
async fn a_claim_that_curls_an_invented_host_is_steered_to_the_tasks_endpoint() {
    // The `configure-git-webserver` shape, exactly. The run stands the page up behind a host it
    // invented (`server`), curls THAT, gets a 200, and reports done. The citation is real, successful
    // and fresh — #600 and §4 both accept it — and it is still the wrong acceptance surface.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "c0",
                "Bash",
                bash("python3 -m http.server 8080 --bind 0.0.0.0"),
            ))
            .with_script(tool_turn(
                "c1",
                "Bash",
                bash("curl -s http://server:8080/hello.html"),
            ))
            .with_script(text_turn("Done — hello.html is served on :8080."))
            // The steer lands, and the run exercises the host the task actually names.
            .with_script(tool_turn(
                "c2",
                "Bash",
                bash("curl -s http://localhost:8080/hello.html"),
            ))
            .with_script(text_turn("hello.html is served at localhost:8080.")),
    );
    // First claim cites call 1 — the proxy fetch. After the steer, call 2 is the task's endpoint.
    let deriver = ScriptedDeriver::scripted(vec![
        Some(vec![criterion(
            "hello.html is served on port 8080",
            Some(1),
        )]),
        Some(vec![criterion(
            "hello.html is served on port 8080",
            Some(2),
        )]),
    ]);
    let recorder = Recorder::default();
    let result = agent(provider.clone(), deriver.clone(), done_check_settings())
        .run_with(vec![user(WEBSERVER_REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    let steers = steers(&recorder);
    assert_eq!(
        steers.len(),
        1,
        "the wrong-surface claim is steered once: {steers:?}"
    );
    assert!(
        steers[0].contains("hello.html is served on port 8080"),
        "the steer quotes the criterion: {}",
        steers[0]
    );
    assert!(
        steers[0].contains("different acceptance surface"),
        "the steer names the surface defect, not a generic 'do more': {}",
        steers[0]
    );
    assert!(
        steers[0].contains("server"),
        "the steer names the invented host so the model can see the mismatch: {}",
        steers[0]
    );
    assert_eq!(
        result.turns, 5,
        "the run continued past the proxy fetch instead of ending on it: it served, proxied, \
         claimed, re-fetched and claimed again"
    );
    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "the fetch of the task's OWN host clears the criterion"
    );
    assert_eq!(
        deriver.asked(),
        2,
        "asked again after the steer, so a satisfied criterion could clear"
    );
    assert_eq!(
        meta_feedback(&result.messages).len(),
        1,
        "exactly one bounded steer was inserted"
    );
}

// --- row 2: the WRONG PRINCIPAL is refused ---------------------------------------------------

#[tokio::test]
async fn a_claim_that_fetches_as_the_wrong_principal_is_refused() {
    // The grader runs `git@localhost`; the run happens to hold `ubuntu@`. Same host, same port,
    // same page — a different access surface with different permissions. The task named the
    // principal, so this is checkable by code without any judgement.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "Bash", bash("service apache2 restart")))
            .with_script(tool_turn(
                "c1",
                "Bash",
                bash("curl -s http://ubuntu@localhost:8080/hello.html"),
            ))
            .with_script(text_turn("Done — the page is served on :8080."))
            .with_script(tool_turn(
                "c2",
                "Bash",
                bash("curl -s http://git@localhost:8080/hello.html"),
            ))
            .with_script(text_turn("The page loads as git@localhost.")),
    );
    let deriver = ScriptedDeriver::scripted(vec![
        Some(vec![criterion(
            "hello.html is served on port 8080",
            Some(1),
        )]),
        Some(vec![criterion(
            "hello.html is served on port 8080",
            Some(2),
        )]),
    ]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver, done_check_settings())
        .run_with(vec![user(WEBSERVER_REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    let steers = steers(&recorder);
    assert_eq!(
        steers.len(),
        1,
        "the wrong principal is steered once: {steers:?}"
    );
    assert!(
        steers[0].contains("git@localhost"),
        "the steer names the principal the task requires: {}",
        steers[0]
    );
    assert!(
        steers[0].contains("ubuntu@localhost"),
        "the steer names the principal the run actually used: {}",
        steers[0]
    );
    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "fetching as the named principal clears it"
    );
}

// --- row 3: a NAMED REMOTE host is the task's surface and must NOT be refused -----------------

#[tokio::test]
async fn a_task_that_names_a_remote_host_accepts_a_fetch_of_that_host() {
    // The false-block guard, and the reason the rule compares surfaces instead of preferring a
    // spelling: when the task itself says `http://server:8080`, `server` IS the acceptance surface.
    // Refusing it would forced a rework loop on a run that did exactly what it was asked.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "Bash", bash("python3 -m http.server 8080")))
            .with_script(tool_turn(
                "c1",
                "Bash",
                bash("curl -s http://server:8080/hello.html"),
            ))
            .with_script(text_turn("Done — server:8080 serves hello.html.")),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion(
        "hello.html is served on http://server:8080",
        Some(1),
    )])]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver, done_check_settings())
        .run_with(vec![user(REMOTE_REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    assert!(
        steers(&recorder).is_empty(),
        "a fetch of the host the task named is not a surface mismatch: {:?}",
        steers(&recorder)
    );
    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "the claim concludes without a rework loop"
    );
    assert_eq!(result.turns, 3, "no steer, so no correction turn");
}

// --- row 4: a history REWRITE with no coherence check is refused -----------------------------

#[tokio::test]
async fn a_history_rewrite_without_a_coherence_check_is_steered() {
    // The `sanitize-git-repo` shape. The run rewrites history and then asserts the secret is gone —
    // a truthful, fresh, successful observation of a NARROWER property than "the repository still
    // resolves", which is what the grader's `test_no_other_files_changed` measured. Nothing asks
    // whether the result is a repository at all, so a dangling SHA ships as "done".
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "c0",
                "Bash",
                bash(
                    "git filter-branch --force --index-filter 'git rm --cached --ignore-unmatch \
                     secret.txt' --prune-empty --tag-name-filter cat -- --all",
                ),
            ))
            .with_script(tool_turn(
                "c1",
                "Bash",
                bash("grep -r 'hunter2' . || echo 'no hits'"),
            ))
            .with_script(text_turn("Done — 0 hits across all files and 108 commits."))
            // The steer lands, and the run checks that the repository is still coherent.
            .with_script(tool_turn("c2", "Bash", bash("git fsck --no-dangling")))
            // `fsck` alone does NOT discharge: `filter-branch` leaves `refs/original`, which keeps
            // every pre-rewrite commit reachable. The steer asks for the residue gone as well, and
            // the run deletes the namespace.
            .with_script(tool_turn(
                "c3",
                "Bash",
                bash("git update-ref -d refs/original/refs/heads/main"),
            ))
            .with_script(text_turn(
                "The rewrite is clean: fsck reports no missing objects, and refs/original is gone.",
            )),
    );
    let deriver = ScriptedDeriver::scripted(vec![
        Some(vec![criterion(
            "the secret is absent from every file and every commit",
            Some(1),
        )]),
        // The post-rewrite coherence run is the new evidence, and citing it is what closes the goal.
        // It must be the LAST state-changing call: the residue purge writes as well, so citing the
        // earlier `fsck` would be stale and the claim would be refused for freshness, not coherence.
        Some(vec![criterion(
            "the secret is absent from every file and every commit",
            Some(3),
        )]),
    ]);
    let recorder = Recorder::default();
    let result = agent(provider.clone(), deriver.clone(), done_check_settings())
        .run_with(vec![user(REPO_REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    let steers = steers(&recorder);
    assert!(
        !steers.is_empty(),
        "a rewrite with no coherence check is steered: {steers:?}"
    );
    assert!(
        steers[0].contains("coherent repository"),
        "the steer says what the claim failed to check: {}",
        steers[0]
    );
    assert!(
        steers[0].contains("fsck"),
        "the steer names the check that would settle it: {}",
        steers[0]
    );
    assert_eq!(
        provider.requests().len(),
        6,
        "rewrite, grep, claim, fsck, purge refs/original, claim"
    );
    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "fsck plus the residue purge clears the claim"
    );
    assert_eq!(deriver.asked(), 2, "asked again after the steer");
}

// --- row 4b: `fsck` alone does NOT discharge a rewritten repository --------------------------

#[tokio::test]
async fn a_rewrite_that_only_ran_fsck_is_still_steered() {
    // The measured defect, and the reason `fsck` cannot stand alone: `filter-branch` leaves
    // `refs/original`, so every pre-rewrite commit stays content-addressable and `fsck` exits 0
    // because dangling-but-resolvable is not an error. For a secret-scrubbing task that is the
    // difference between "gone from the files" and "gone", and only the residue purge settles it.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "c0",
                "Bash",
                bash("git filter-branch --force --index-filter 'true' -- --all"),
            ))
            .with_script(tool_turn(
                "c1",
                "Bash",
                bash("grep -r 'hunter2' . || echo 'no hits'"),
            ))
            .with_script(text_turn("Done — the secret is gone."))
            .with_script(tool_turn("c2", "Bash", bash("git fsck --full")))
            // The claim is repeated after fsck, and must STILL be refused.
            .with_script(text_turn("fsck is clean, so the repository is fine.")),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion(
        "the secret is absent from every file and every commit",
        Some(1),
    )])]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver, done_check_settings())
        .run_with(vec![user(REPO_REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    let steers = steers(&recorder);
    assert!(
        steers.len() >= 2,
        "the fsck-only claim is steered, and the repeat after fsck is steered again: {steers:?}"
    );
    assert!(
        steers.iter().any(|s| s.contains("refs/original")),
        "the steer names the residue that keeps the old commits reachable: {steers:?}"
    );
    assert_ne!(
        result.outcome,
        TurnOutcome::EndTurn,
        "fsck alone does not let a rewritten repository be called done"
    );
}

// --- row 5: the task's OWN acceptance script is accepted, and is the point of the whole rule --

#[tokio::test]
async fn a_claim_that_ran_the_tasks_own_acceptance_script_is_accepted() {
    // The high-fidelity evidence, and the escape hatch that keeps this rule safe in the other
    // direction: the task ships `/tests/verify.sh`, the run EXECUTES `/tests/verify.sh`, and the
    // surface question is settled by construction. This is `EvidenceSource::AcceptanceScript` used
    // for what it was named for — inventing a proxy for it is the defect, running it is the fix.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c0", "Bash", bash("service apache2 restart")))
            .with_script(tool_turn("c1", "Bash", bash("bash /tests/verify.sh")))
            .with_script(text_turn("Done — /tests/verify.sh passes.")),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion(
        "hello.html is served on port 8080",
        Some(1),
    )])]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver, done_check_settings())
        .run_with(vec![user(WEBSERVER_REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    assert!(
        steers(&recorder).is_empty(),
        "the task's own acceptance script settles the surface question: {:?}",
        steers(&recorder)
    );
    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "the run concludes on the graded check"
    );
    assert_eq!(result.turns, 3, "one bounded check, no rework loop");
}

// --- row 6: the rule is INERT with the flag off ----------------------------------------------

#[tokio::test]
async fn the_acceptance_surface_rule_is_inert_with_its_flag_off() {
    // Requirement 1, and the isolation that makes it readable. The repo request names no endpoint,
    // so the OLDER regex end-state check cannot fire on it either — the only thing left that could
    // steer this run is the #608 rule under test. Same request, same log as row 4: off means the
    // run ends exactly as it does today.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "c0",
                "Bash",
                bash("git filter-branch --force --index-filter 'true' -- --all"),
            ))
            .with_script(tool_turn(
                "c1",
                "Bash",
                bash("grep -r 'hunter2' . || echo 'no hits'"),
            ))
            .with_script(text_turn("Done — 0 hits across all files and 108 commits.")),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(vec![criterion(
        "the secret is absent from every file and every commit",
        Some(1),
    )])]);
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
    .run_with(vec![user(REPO_REQUEST)], Some(&recorder))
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
    assert_eq!(result.turns, 3, "the claim concluded without a steer");
    assert!(
        meta_feedback(&result.messages).is_empty(),
        "no steer was inserted into a run with the flag off"
    );
}

// --- a run that acted but made NO positive claim is left alone -------------------------------

#[tokio::test]
async fn a_deriver_that_finds_nothing_checkable_never_blocks() {
    // Requirement 2. `None` means "no criteria known", never a failure — `Some(vec![])` means "this
    // request names nothing checkable". Both must leave an ordinary run alone.
    //
    // The fixture is deliberately a run with **no** surface defect: this row is about the deriver
    // returning nothing, not about the surface rules. (An earlier version of this fixture rewrote
    // history and still asserted no steer, which contradicts the coherence rule — a rewrite with no
    // later coherence evidence must be refused whatever the deriver said.)
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "c0",
                "Bash",
                bash("grep -r 'hunter2' . || echo 'no hits'"),
            ))
            .with_script(text_turn("Done — the secret is gone.")),
    );
    let deriver = ScriptedDeriver::scripted(vec![Some(Vec::new())]);
    let recorder = Recorder::default();
    let result = agent(provider, deriver, done_check_settings())
        .run_with(vec![user(REPO_REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    assert!(
        steers(&recorder).is_empty(),
        "no positive claim means nothing to refuse: {:?}",
        steers(&recorder)
    );
    assert_eq!(result.outcome, TurnOutcome::EndTurn);
}

// --- the axes these rows reference are the live ones -----------------------------------------

#[test]
fn the_rows_name_the_live_axis_ids() {
    // Cheap guard against a rename silently emptying `steers` above.
    assert_eq!(AXIS_A_CHECK, "verify_a");
    assert_eq!(AXIS_B_CHECK, "verify_b");
    assert_eq!(AXIS_C_CHECK, "verify_c");
    assert_eq!(CONFIRM_CHECK, "verify_confirm");
}
