//! #303 S3 acceptance, driven through the **real** agent loop.
//!
//! The unit tests in [`jack_core::verify`] pin the judge arithmetic. What they cannot show is the
//! loop's contract around it: one self-correction turn after a confirmed block, a second block
//! honoured as prevent-continuation, the retry forced **non-streaming**, and a block that is
//! overturned leaving the turn to conclude. The judge here is a scripted
//! [`jack_dynmem::JudgeTransport`], so every row asserts the loop's decision at the
//! [`TurnOutcome`] and transcript seams.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use jack_core::testing::{SharedStub, StubProvider, StubToolRunner};
use jack_core::{
    verify::{AXIS_A_CHECK, AXIS_B_CHECK, AXIS_C_CHECK, AXIS_D_CHECK, CONFIRM_CHECK, INTENT_CHECK},
    Agent, AgentConfig, MemoryCapture, MemoryRecord, MemorySink, ToolOutput, ToolRunner,
    TurnCommit, TurnObserver, TurnOutcome, VerificationSettings,
};
use jack_dynmem::{Effort, JudgeTransport, YesNoCheck};
use jack_provider::{
    ContentBlock, Event, Message, Origin, Quirks, Role, StopReason, ToolDefinition,
};
use serde_json::Value;

const REQUEST: &str = "fix the failing release gate and tell me whether it is done";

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

fn probs(pairs: &[(&str, f64)]) -> BTreeMap<String, f64> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_string(), *value))
        .collect()
}

/// The gate's judge, scripted per axis question. `answers` is consumed one entry per **axis** call
/// (the last entry repeats when the script runs out); `confirm` answers the confirm pass (`None` =
/// a silent judge, which must leave a block standing).
struct ScriptedJudge {
    answers: Mutex<Vec<BTreeMap<String, f64>>>,
    confirm: Option<f64>,
    axis_efforts: Mutex<Vec<Option<Effort>>>,
    contexts: Mutex<Vec<Value>>,
}

impl ScriptedJudge {
    fn scripted(answers: Vec<BTreeMap<String, f64>>, confirm: Option<f64>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers),
            confirm,
            axis_efforts: Mutex::new(Vec::new()),
            contexts: Mutex::new(Vec::new()),
        })
    }
}

impl JudgeTransport for ScriptedJudge {
    fn judge(
        &self,
        context: &Value,
        checks: &BTreeMap<String, YesNoCheck>,
        effort: Option<Effort>,
        _timeout_ms: u64,
    ) -> Option<BTreeMap<String, f64>> {
        self.contexts.lock().unwrap().push(context.clone());
        if checks.contains_key(CONFIRM_CHECK) {
            return Some(match self.confirm {
                Some(p) => probs(&[(CONFIRM_CHECK, p)]),
                None => BTreeMap::new(),
            });
        }
        self.axis_efforts.lock().unwrap().push(effort);
        let mut script = self.answers.lock().unwrap();
        let answer = if script.len() > 1 {
            script.remove(0)
        } else {
            script.first().cloned().unwrap_or_default()
        };
        // Answer only the checks actually asked (the retry drops axis C).
        Some(
            answer
                .into_iter()
                .filter(|(key, _)| checks.contains_key(key))
                .collect(),
        )
    }
}

#[derive(Default)]
struct Recorder {
    verdicts: Mutex<Vec<(String, String)>>,
    /// #679: every `notice` the loop emitted, so a test can assert the user was TOLD (and told the
    /// right thing) rather than only that the turn happened to survive.
    notices: Mutex<Vec<String>>,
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

    fn stop_gate_verdict(&self, axis: &str, decision: &str, _score: Option<f64>, _reason: &str) {
        self.verdicts
            .lock()
            .unwrap()
            .push((axis.to_string(), decision.to_string()));
    }

    fn notice(&self, text: &str) {
        self.notices.lock().unwrap().push(text.to_string());
    }
}

fn gate(confirm: bool) -> VerificationSettings {
    VerificationSettings {
        gate: true,
        confirm,
        pregate_tools: Vec::new(),
        done_check: false,
        // #647: the shipped refusal budget. #821: three refusals, and a spent budget hands the
        // allowance back once before the run may end.
        max_refusals: jack_core::verify::DEFAULT_MAX_REFUSALS,
        // #661 (B): off, so these rows measure §10.2 and not the relay fix.
        stop_gate_relay: false,
        // #814: off, so these rows measure §10.2 and not the per-kind rules.
        goal_kinds: false,
        // #680 lever 2 (1): off, so a judge block refuses exactly as it did before the switch.
        refusal_evidence: false,
        // #680 lever 2 (2): off, so this row measures the shipped path.
        skip_verified: false,
        // #731 (A): nothing declared, so the maintenance intent never fires and these rows measure
        // the shipped #600 evidence bar.
        maintenance_paths: Vec::new(),
        ci_waiting: false,
        // #906: off, so these rows keep measuring the #303 stop gate alone.
        waiting_end: false,
        waiting_headless: false,
        declared_unmet: false,
    }
}

fn config(settings: VerificationSettings) -> AgentConfig {
    AgentConfig {
        verify: settings,
        // These rows are about §10.2, not §11.5: stand auto-dispatch down so a tool call in a row
        // executes and the row measures the stop gate alone.
        dispatch: jack_core::DispatchSettings {
            mode: jack_core::DispatchMode::Off,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn agent(provider: SharedStub, judge: Arc<ScriptedJudge>, settings: VerificationSettings) -> Agent {
    Agent::new(Box::new(provider), config(settings))
        .with_verify_judge(Some(judge as Arc<dyn JudgeTransport>))
}

/// #605: the same agent on the HEADLESS (`-p`) path. `decide` is consulted only when headless
/// (the #596 construction the spec states), so every row that expects the axis (C) narration to
/// refuse has to stand here.
fn headless_agent(
    provider: SharedStub,
    judge: Arc<ScriptedJudge>,
    settings: VerificationSettings,
) -> Agent {
    let mut cfg = config(settings);
    cfg.dispatch.headless = true;
    Agent::new(Box::new(provider), cfg).with_verify_judge(Some(judge as Arc<dyn JudgeTransport>))
}

/// Write a witness line to fd 2 DIRECTLY: libtest captures the Rust print macros and hides them
/// for a PASSING test, so a witness printed with `eprintln!` would never reach the CI trace (same
/// discipline as `witness()` in `agent.rs` and `tests/tui_pty.rs`). `fd 2` belongs to the harness:
/// we write to it, we never close it.
fn witness(line: &str) {
    use std::io::Write as _;
    use std::os::unix::io::FromRawFd as _;
    let mut fd2 = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(2) });
    let _ = fd2.write_all(format!("{line}\n").as_bytes());
}

fn observed(recorder: &Recorder) -> Vec<(String, String)> {
    recorder.verdicts.lock().unwrap().clone()
}

#[tokio::test]
async fn a_confirmed_block_gets_one_correction_turn_then_concludes() {
    // turn 1: an unchecked "done" · turn 2: the corrected wrap-up
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(text_turn("done — I fixed the release gate"))
            .with_script(text_turn(
                "checked: the gate now accepts the archive (test passed)",
            )),
    );
    let judge = ScriptedJudge::scripted(
        vec![
            probs(&[
                (AXIS_A_CHECK, 0.05),
                (AXIS_B_CHECK, 0.95),
                (AXIS_C_CHECK, 0.95),
            ]),
            probs(&[
                (AXIS_A_CHECK, 0.95),
                (AXIS_B_CHECK, 0.95),
                (AXIS_C_CHECK, 0.95),
            ]),
        ],
        Some(0.95),
    );
    let recorder = Recorder::default();
    let result = agent(provider.clone(), judge, gate(true))
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the turn completes");

    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "the correction turn concluded"
    );
    assert_eq!(result.turns, 2, "exactly one self-correction turn");
    assert!(result.verified, "a gate-passed turn is verified");

    // The feedback is a META user turn carrying the axis instruction, not the user's words.
    let feedback: Vec<&Message> = result
        .messages
        .iter()
        .filter(|message| message.is_meta && message.role == Role::User)
        .collect();
    assert_eq!(feedback.len(), 1, "one harness feedback turn");
    let text = text_of(feedback[0]);
    assert!(
        text.contains("(A) verification"),
        "the reason names the axis: {text}"
    );
    assert!(
        text.contains("The turn continues"),
        "the feedback instructs the model to continue: {text}"
    );

    // §10.2 :132 / the #290 precedent: the retry after a block is forced NON-streaming, so a
    // streaming gateway cannot drop the correction's tool call.
    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[0].stream,
        "the first call uses the requested stream path"
    );
    assert!(
        !requests[1].stream,
        "the correction turn is forced non-streaming"
    );

    assert_eq!(
        observed(&recorder),
        [
            ("A".to_string(), "block".to_string()),
            ("A".to_string(), "confirmed".to_string()),
            ("-".to_string(), "ok".to_string()),
        ],
        "a block, its confirmation, then a passing re-check"
    );
    witness(
        "WITNESS #303-S3 block=confirmed correction_turns=1 retry_stream=false \
         outcome=end-turn verified=true",
    );
}

#[tokio::test]
async fn a_second_confident_failure_spends_the_budget() {
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            // #821/#103: enough claims for FOUR allowances — the shipped budget is three refusals,
            // a spent budget hands the allowance back (#103: up to `REFUSAL_REGRANTS_UNDECLARED`
            // times on an undeclared run, which this is), and the ending lands on the refusal AFTER
            // the last grant. Each allowance is a claim plus its three refusals, so sixteen claims
            // in all. A run that ran out of script would end on an empty stream instead of a spent
            // budget.
            .with_script(text_turn("done — fixed it"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — the ending claim")),
    );
    let failing = probs(&[
        (AXIS_A_CHECK, 0.05),
        (AXIS_B_CHECK, 0.95),
        (AXIS_C_CHECK, 0.95),
    ]);
    let judge = ScriptedJudge::scripted(vec![failing], Some(0.95));
    let recorder = Recorder::default();
    let result = agent(provider.clone(), judge, gate(true))
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run terminates");

    // #647/#103: the shipped budget (three) is spent, handed back on each of the three grants,
    // and spent again — the run ends `BudgetExhausted`, the task unfinished, not the anonymous
    // prevention.
    assert!(
        matches!(result.outcome, TurnOutcome::BudgetExhausted { .. }),
        "a second confident failure spends the refusal budget"
    );
    assert_eq!(result.turns, 16, "the loop does not ask a seventeenth time");
    assert!(!result.verified, "a prevented turn is never verified");
    assert_eq!(provider.requests().len(), 16);
    assert_eq!(
        observed(&recorder)
            .last()
            .map(|(axis, decision)| (axis.as_str(), decision.as_str())),
        Some(("A", "prevented")),
        "the observer records the prevention"
    );
    witness("WITNESS #647 block=confirmed twice=true outcome=budget-exhausted verified=false");
    witness("WITNESS #303-S3 block=confirmed twice=true outcome=budget-exhausted verified=false");
}

#[tokio::test]
async fn a_refusal_names_its_remaining_budget() {
    // #647 (§A.3): the refusal is a counter, not a vague "once". With a budget of two, the model is
    // told which refusal it is looking at, each refusal still forces one more turn, and the block
    // after the last one ends the run because the budget is spent.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            // #821/#103: four allowances' worth of claims (each is a claim plus its two refusals,
            // and #103 hands a spent allowance back `REFUSAL_REGRANTS_UNDECLARED` times on a run
            // with no declared clock), so the run ends on the SPENT budget and not on an empty
            // stream.
            .with_script(text_turn("done — fixed it"))
            .with_script(text_turn("done — still fixed, I think"))
            .with_script(text_turn("done — and again"))
            .with_script(text_turn("done — and again"))
            .with_script(text_turn("done — and again"))
            .with_script(text_turn("done — and again"))
            .with_script(text_turn("done — and again"))
            .with_script(text_turn("done — and again"))
            .with_script(text_turn("done — and again"))
            .with_script(text_turn("done — and again"))
            .with_script(text_turn("done — and again"))
            .with_script(text_turn("done — and again")),
    );
    let failing = probs(&[
        (AXIS_A_CHECK, 0.05),
        (AXIS_B_CHECK, 0.95),
        (AXIS_C_CHECK, 0.95),
    ]);
    // One scripted answer, repeated: every claim is refused until the budget runs out.
    let judge = ScriptedJudge::scripted(vec![failing], Some(0.95));
    let settings = VerificationSettings {
        max_refusals: 2,
        declared_unmet: false,
        ..gate(true)
    };
    let recorder = Recorder::default();
    let result = agent(provider.clone(), judge, settings)
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run terminates");

    // Select the gate's refusal steers specifically: other harness meta turns exist, and this row is
    // about the refusal text, not about how many meta turns a run carries.
    let refusals_seen: Vec<String> = result
        .messages
        .iter()
        .filter(|message| message.is_meta && message.role == Role::User)
        .map(text_of)
        .filter(|text| text.contains("refusal "))
        .collect();
    assert_eq!(
        refusals_seen.len(),
        8,
        "one steer per correction turn, per allowance, across all four"
    );
    assert!(
        refusals_seen[0].contains("refusal 1 of 2"),
        "the first refusal names its count and the budget: {}",
        refusals_seen[0]
    );
    assert!(
        refusals_seen[1].contains("refusal 2 of 2"),
        "the second refusal names the last of the budget: {}",
        refusals_seen[1]
    );
    // #821/#103: each re-armed allowance counts from one again, which is what "handed back" means —
    // four allowances of two, so the same pair repeats at every third steer.
    for start in [2usize, 4, 6] {
        assert!(
            refusals_seen[start].contains("refusal 1 of 2"),
            "a re-armed allowance restarts the count: {}",
            refusals_seen[start]
        );
        assert!(
            refusals_seen[start + 1].contains("refusal 2 of 2"),
            "and names its own last: {}",
            refusals_seen[start + 1]
        );
    }
    assert!(
        matches!(result.outcome, TurnOutcome::BudgetExhausted { .. }),
        "the block after the last allowed refusal finds the budget spent"
    );
    assert_eq!(
        result.turns, 12,
        "two correction turns per allowance, the re-arming on each grant, then the ending"
    );
    assert_eq!(provider.requests().len(), 12);
    witness("WITNESS #647 refusal=counted budget=2 outcome=budget-exhausted turns=12");
}

#[tokio::test]
async fn an_overturned_block_concludes_the_turn() {
    // The axes say "not verified"; the max-effort confirm pass says the reason is false.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA).with_script(text_turn("done — fixed it")),
    );
    let judge = ScriptedJudge::scripted(
        vec![probs(&[
            (AXIS_A_CHECK, 0.05),
            (AXIS_B_CHECK, 0.95),
            (AXIS_C_CHECK, 0.95),
        ])],
        Some(0.15),
    );
    let recorder = Recorder::default();
    let result = agent(provider.clone(), judge, gate(true))
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the turn completes");

    assert_eq!(result.outcome, TurnOutcome::EndTurn);
    assert_eq!(result.turns, 1, "an overturned block forces no extra turn");
    assert_eq!(provider.requests().len(), 1);
    assert_eq!(
        observed(&recorder),
        [
            ("A".to_string(), "block".to_string()),
            ("A".to_string(), "overturned".to_string()),
        ]
    );
    witness("WITNESS #303-S3 block=overturned correction_turns=0 outcome=end-turn");
}

#[tokio::test]
async fn a_repeated_stated_but_not_done_does_not_re_block() {
    // Both turns announce a call they never make; the retry must drop axis C entirely, so the
    // turn concludes instead of wedging (spec :317, the stop-loop invariant).
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(text_turn("now I'll run the tests"))
            .with_script(text_turn("next I'll run the tests")),
    );
    let judge = ScriptedJudge::scripted(
        vec![probs(&[
            (AXIS_A_CHECK, 0.95),
            (AXIS_B_CHECK, 0.95),
            (AXIS_C_CHECK, 0.05),
        ])],
        Some(0.95),
    );
    let recorder = Recorder::default();
    let result = agent(provider, judge, gate(true))
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run terminates");

    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "a repeated (C) must not re-block or prevent continuation"
    );
    assert_eq!(result.turns, 2, "one block, one self-correction turn");
    assert_eq!(
        observed(&recorder),
        [
            ("C".to_string(), "block".to_string()),
            ("C".to_string(), "confirmed".to_string()),
            ("-".to_string(), "ok".to_string()),
        ]
    );
    witness("WITNESS #303-S3 axis_c=repeated re_block=false outcome=end-turn");
}

#[tokio::test]
async fn the_judge_sees_the_users_request_across_a_tool_round() {
    // A tool-result message is a user-role turn too; the gate must still see the REQUEST, not the
    // tool traffic, or every checked turn would be judged against an empty request.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "r1",
                "Read",
                serde_json::json!({ "file_path": "gate.sh" }),
            ))
            .with_script(text_turn(
                "the gate rejects on a stale lock; not verified further",
            )),
    );
    let judge = ScriptedJudge::scripted(
        vec![probs(&[
            (AXIS_A_CHECK, 0.95),
            (AXIS_B_CHECK, 0.95),
            (AXIS_C_CHECK, 0.95),
        ])],
        Some(0.95),
    );
    let contexts = Arc::clone(&judge);
    let result = Agent::new(Box::new(provider.clone()), config(gate(true)))
        .with_tools(
            vec![tool_definition("Read")],
            Box::new(StubToolRunner::returning("stale lock at line 4")),
        )
        .with_verify_judge(Some(judge as Arc<dyn JudgeTransport>))
        .run_with(vec![user(REQUEST)], None)
        .await
        .expect("the turn completes");

    assert_eq!(result.outcome, TurnOutcome::EndTurn);
    assert_eq!(
        provider.requests().len(),
        2,
        "one tool round, one final turn"
    );
    let contexts = contexts.contexts.lock().unwrap();
    assert_eq!(
        contexts.len(),
        1,
        "one axis judgement for the tool-free turn"
    );
    assert_eq!(
        contexts[0]["request"], REQUEST,
        "the judge sees the user's request, never the tool-result turn"
    );
    let tools = contexts[0]["tools"]
        .as_array()
        .expect("the turn's tool calls");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "Read");
    assert_eq!(tools[0]["result"], "stale lock at line 4");
    witness("WITNESS #303-S3 judge_request=user context_tools=1 outcome=end-turn");
}

// --- #649 (A.2): the code fallback chain, with no judge able to vote -------------------------

#[tokio::test]
async fn a_code_proved_end_state_concludes_the_turn_unverified_with_no_judge_armed() {
    // Rung 1 of the #649 chain. The task NAMES an end-state and the run's own call log exercises
    // it, so the turn CONCLUDES: the judge's absence costs the verdict's RESOLUTION, not its
    // existence. Before #649 this run was `unavailable` — the gate refused to conclude a task whose
    // acceptance the log had just demonstrated.
    //
    // Nothing here is self-certification: the proof is the command actually run and its result,
    // both read by `code_acceptance`, not the model's claim.
    //
    // And it is NOT verified. Spec A.2: "a turn that was never judged is never recorded verified".
    // Rung 1 proves REACH — the log exercised the named end-state — not correctness; several #645
    // failures exercised the artifact and then failed the real check. So the turn concludes and the
    // bit is false, under its own name, distinct from both a judged pass and `judge_unreachable`.
    let request = "stand up the app on localhost:3000 and confirm it serves";
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "c0",
                "Bash",
                serde_json::json!({ "command": "curl -sS http://localhost:3000/healthz" }),
            ))
            .with_script(text_turn("done — the app serves on :3000")),
    );
    // The §13.8 sink is attached so the memory side is ASSERTED, not argued: a concluded-unjudged
    // turn must be handed to the sink as unverified, exactly like a refused one.
    let sink = Arc::new(TurnSink::default());
    let result = Agent::new(Box::new(provider), config(gate(true)))
        .with_tools(
            vec![tool_definition("Bash")],
            Box::new(StubToolRunner::returning("HTTP/1.1 200 OK")),
        )
        .with_memory_capture(MemoryCapture::new(sink.clone(), "project.test"))
        .run_with(vec![user(request)], None)
        .await
        .expect("the run terminates");

    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "rung 1 proved the goal by code, so the turn concludes without a judge"
    );
    assert!(
        !result.verified,
        "code acceptance proves REACH, not correctness: a turn no judge examined is not verified"
    );
    let reason = result
        .verified_reason
        .as_deref()
        .expect("a concluded-but-unverified turn names why it is unverified");
    assert!(
        reason.contains(jack_core::verify::CODE_UNJUDGED_MARKER),
        "the reason carries its own marker ({reason})"
    );
    // The three endings must stay countable apart: this is neither a judged pass nor a rung-4
    // non-answer, and `outcome` alone cannot say so — all of them would read `end-turn`.
    assert!(!reason.contains(jack_core::verify::UNAVAILABLE_MARKER));
    assert!(!reason.contains(jack_core::verify::JUDGE_UNREACHABLE));
    // The consequence, measured where it happens: §13 commits staged facts only when the bit is
    // true, so the sink must be handed `false` and commit nothing.
    assert_eq!(
        *sink.finish_calls.lock().unwrap(),
        vec![false],
        "the harness asks the sink to end a concluded-unjudged turn UNVERIFIED"
    );
    assert_eq!(
        *sink.committed.lock().unwrap(),
        0,
        "a concluded-unjudged turn commits no staged memory"
    );
    assert_eq!(
        *sink.writes.lock().unwrap(),
        0,
        "no turn observation is recorded for an unverified turn"
    );
    witness(
        "WITNESS #649-S1 rung=1 judge=unarmed outcome=end-turn verified=false \
         marker=code-unjudged committed=0",
    );
}

#[tokio::test]
async fn a_goal_no_code_rung_proves_with_no_judge_ends_judge_unreachable() {
    // Rungs 1 and 2 settle nothing (the task names no end-state; the log passes the
    // execution-evidence checks), and there is no judge to ask. That intersection is #649's
    // subject: it used to be reported as the same `unavailable` as "the judge timed out", leaving
    // the operator no way to count "the goal has no proving artifact AND nothing could judge it".
    //
    // It is still a REFUSAL and still ends `JudgeUnreachable`: `verified` is false and the ending
    // has its own name. #278 changes only WHEN it ends — the spent allowance is held once and the
    // run keeps working, so the ending is reached on the second spent allowance, not the first.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "c0",
                "Bash",
                serde_json::json!({ "command": "cat src/parser.rs" }),
            ))
            .with_script(tool_turn(
                "c1",
                "Edit",
                serde_json::json!({ "file_path": "src/parser.rs", "old": "a", "new": "b" }),
            ))
            .with_script(text_turn("done — the parser bug is fixed"))
            // #821: the chain refuses every claim until the allowance is spent, and a
            // judge-unreachable block does not regrant on the clock. #278: the spent allowance is
            // then HELD once — the run continues instead of ending — so this is six refusals (the
            // initial three, then three against the handed-back allowance) and the eighth claim is
            // the ending, reached only once the held allowance is spent too. A shorter script ends
            // one claim early on `BudgetExhausted` instead of reaching this ending.
            .with_script(text_turn("done — definitely fixed"))
            .with_script(text_turn("done — definitely fixed"))
            .with_script(text_turn("done — definitely fixed"))
            .with_script(text_turn("done — definitely fixed"))
            .with_script(text_turn("done — definitely fixed"))
            .with_script(text_turn("done — definitely fixed"))
            .with_script(text_turn("done — definitely fixed")),
    );
    let recorder = Recorder::default();
    let result = Agent::new(Box::new(provider), config(gate(true)))
        .with_tools(
            vec![tool_definition("Bash"), tool_definition("Edit")],
            Box::new(StubToolRunner::returning("ok")),
        )
        .run_with(
            vec![user("look into the flaky release gate")],
            Some(&recorder),
        )
        .await
        .expect("the run terminates");

    assert_eq!(
        result.outcome,
        TurnOutcome::JudgeUnreachable,
        "no rung proved the goal and no judge could vote: the ending names the missing rung"
    );
    assert!(
        !result.verified,
        "an unproved goal is never a pass, whatever the ending is called"
    );
    // #278: the hold is what the old contract had no room for. The run walks past the first spent
    // allowance instead of ending there — seven turns is the old ending, so anything above it is the
    // handed-back allowance being worked through — and only the second spend settles it unverified.
    assert!(
        result.turns > 3,
        "the run is held and continues past the first spent allowance, got {} turns",
        result.turns
    );
    let text = result
        .messages
        .iter()
        .filter(|message| message.is_meta && message.role == Role::User)
        .map(text_of)
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        text.contains("The turn continues: no judge could answer"),
        "the hold hands the run back as a continuation, not as an ending: {text}"
    );
    assert!(
        text.contains("does not end the job"),
        "and says the missing judge is not an ending: {text}"
    );
    assert!(
        text.contains("judge_unreachable"),
        "the refusal names the cause, so it is countable on its own: {text}"
    );
    assert!(
        text.contains("JACK_VERIFY_GATE=0"),
        "and keeps the operator's off switch: {text}"
    );
    witness("WITNESS #649-S2 rung=4 outcome=judge-unreachable verified=false held=true");
}

/// A transport that never reaches a judge: the fail-open floor, now interpreted as *unavailable*.
struct SilentJudge;

impl JudgeTransport for SilentJudge {
    fn judge(
        &self,
        _context: &Value,
        _checks: &BTreeMap<String, YesNoCheck>,
        _effort: Option<Effort>,
        _timeout_ms: u64,
    ) -> Option<BTreeMap<String, f64>> {
        None
    }
}

#[tokio::test]
async fn an_armed_judge_that_never_answers_concludes_the_turn_unverified() {
    // #679 SUPERSEDES part of #445. `SilentJudge` is an ARMED judge (it is installed on this agent)
    // that never produces a verdict — the shape the downstream deployment container hit, where
    // `JACK_JUDGE_URL` pointed at a gateway that answers 404 on `/v1/judge`.
    //
    // #445 made this refuse the turn: one correction, then `BudgetExhausted`. #679 changes the
    // ending, because that refusal conflated a missing AUTHORITY with a broken WRITE path — the
    // model had already answered, and the answer was being thrown away as an error. The turn now
    // CONCLUDES, recorded unverified, with the memory write held and one notice.
    //
    // What #445 protected — "never a silent pass" — is intact and still asserted here: the turn is
    // `verified=false`. And #649's no-judge case still blocks, which
    // `a_gate_on_without_a_judge_is_not_a_silent_pass` pins in this same file.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(text_turn("done - I fixed the release gate"))
            .with_script(text_turn("second reply, never requested under #679")),
    );
    let recorder = Recorder::default();
    let result = Agent::new(Box::new(provider.clone()), config(gate(true)))
        .with_verify_judge(Some(Arc::new(SilentJudge) as Arc<dyn JudgeTransport>))
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run terminates");

    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "#679: an armed judge that never votes must not end the turn as an error"
    );
    assert_ne!(
        result.outcome,
        TurnOutcome::JudgeUnreachable,
        "#679: a judge WAS armed, so this is not the #649 missing-authority ending"
    );
    assert_eq!(
        result.turns, 1,
        "the turn concludes with no correction turn"
    );
    assert!(
        !result.verified,
        "a turn no judge settled is never verified"
    );
    assert_eq!(provider.requests().len(), 1, "no second model call is made");

    // The answer the model produced is still delivered — this is what the old refusal discarded.
    let answered = result
        .messages
        .iter()
        .filter(|m| m.role == Role::Assistant)
        .map(text_of)
        .any(|text| text.contains("I fixed the release gate"));
    assert!(answered, "the turn's answer must survive the held write");

    // The reason names a HELD WRITE, not a refused turn.
    let reason = result
        .verified_reason
        .as_deref()
        .expect("an unverified turn says why");
    assert!(
        reason.contains(jack_core::verify::JUDGE_UNREACHABLE),
        "an armed judge that could not be reached keeps that word: {reason}"
    );
    assert!(
        reason.contains("held"),
        "the reason must say the write was held, not the turn refused: {reason}"
    );

    // Exactly one notice, and it says the answer stands.
    let notices = recorder.notices.lock().unwrap().clone();
    assert_eq!(notices.len(), 1, "exactly one notice, got: {notices:?}");
    assert!(
        notices[0].contains("could not be reached"),
        "the notice says what happened: {}",
        notices[0]
    );
    assert!(
        notices[0].contains("answer is unaffected"),
        "the notice says the answer stands: {}",
        notices[0]
    );

    witness("WITNESS #679 judge=armed-silent outcome=end-turn turns=1 verified=false notices=1");
}

#[tokio::test]
async fn a_gate_on_without_a_judge_is_not_a_silent_pass() {
    // #445: the "unjudged" case the lane logs showed. The gate is on but nothing can judge it, so
    // the turn must not conclude `verified=true` by default.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(text_turn("done — I fixed it"))
            // #821: FOUR turns, not eight — an unavailable block does NOT regrant (the missing
            // authority is the finding), so only the first allowance is spent. Enough claims that a
            // dry script cannot end the run on the empty stream instead of on the spent budget.
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed")),
    );
    let recorder = Recorder::default();
    let result = Agent::new(Box::new(provider.clone()), config(gate(true)))
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run terminates");

    assert!(
        matches!(result.outcome, TurnOutcome::BudgetExhausted { .. }),
        "{:?}",
        result.outcome
    );
    // #821: FOUR, not eight — a judge-unreachable block does not regrant (the missing authority is
    // the finding, so handing the allowance back would only buy the same refusal again): three
    // refusals, then the claim that finds the budget spent.
    assert_eq!(
        result.turns, 4,
        "three refusals, then the claim that spends the budget"
    );
    assert!(!result.verified);
    let text = result
        .messages
        .iter()
        .filter(|message| message.is_meta && message.role == Role::User)
        .map(text_of)
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        text.contains("no judge is armed"),
        "the verdict names the missing arm, not a generic skip: {text}"
    );
    assert_eq!(
        observed(&recorder).first().cloned(),
        Some(("U".to_string(), "unavailable".to_string()))
    );
    witness("WITNESS #445 judge=unarmed outcome=stop-gate-prevented turns=4 verified=false");
}

#[tokio::test]
async fn a_gate_that_is_off_asks_no_judge() {
    let provider =
        SharedStub::new(StubProvider::new(Quirks::VANILLA).with_script(text_turn("done")));
    let judge = ScriptedJudge::scripted(vec![], Some(0.95));
    let asked = Arc::clone(&judge);
    let result = agent(provider, judge, VerificationSettings::default())
        .run_with(vec![user(REQUEST)], None)
        .await
        .expect("the turn completes");
    assert_eq!(result.outcome, TurnOutcome::EndTurn);
    assert_eq!(result.turns, 1);
    assert!(
        asked.axis_efforts.lock().unwrap().is_empty(),
        "a gate that is off must not ask the judge"
    );
    witness("WITNESS #303-S3 gate=off judge_calls=0 outcome=end-turn");
}

// ---------------------------------------------------------------------------------------------
// #303 M2 — the false-"done" negative: a red-CI completion claim is blocked AND its staged memory
// is not committed. The walk is the real `Agent::run`; only the judging and the sink are doubles.
// ---------------------------------------------------------------------------------------------

/// A tool that FAILS like a red CI row: the loop records it as `failed` and the judge sees it.
struct FailingToolRunner;

#[async_trait::async_trait]
impl ToolRunner for FailingToolRunner {
    async fn run(&self, _call_id: &str, _tool: &str, _input: &Value) -> ToolOutput {
        ToolOutput {
            harness_authored: false,
            floor_refused: false,
            guard_refused: false,
            refusal: None,
            content: "CI pipeline failed: `cargo test` exited 1".to_string(),
            blocks: None,
            transcript: None,
            is_error: true,
            outcome: None,
        }
    }
}

/// The §13.8 sink double: it records the verified bit it received and returns the commit count the
/// contract says an unverified turn gets (0) or a verified one gets (1). `dropped` stays 0 because
/// this run staged no model-written facts — a real count is never invented.
#[derive(Default)]
struct TurnSink {
    finish_calls: Mutex<Vec<bool>>,
    committed: Mutex<usize>,
    writes: Mutex<usize>,
}

impl MemorySink for TurnSink {
    fn write(&self, _record: &MemoryRecord) -> Result<(), String> {
        *self.writes.lock().unwrap() += 1;
        Ok(())
    }

    fn finish_turn(&self, verified: bool) -> Result<TurnCommit, String> {
        self.finish_calls.lock().unwrap().push(verified);
        let committed = if verified { 1 } else { 0 };
        *self.committed.lock().unwrap() = committed;
        Ok(TurnCommit {
            committed,
            dropped: 0,
            held: 0,
            held_verdicts: Vec::new(),
            unjudged: 0,
            unverified: 0,
            queued: 0,
        })
    }
}

/// The process-wide `--debug` sink, so the production line (`jack-memory: blocked …`) is asserted
/// where it is emitted, not merely inferred from a return value.
#[derive(Default)]
struct LineRecorder(Mutex<Vec<String>>);

impl jack_provider::debug::DebugSink for LineRecorder {
    fn log(&self, message: &str) {
        self.0.lock().unwrap().push(message.to_string());
    }
}

impl LineRecorder {
    fn memory_lines(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.starts_with("jack-memory:"))
            .cloned()
            .collect()
    }

    fn clear(&self) {
        self.0.lock().unwrap().clear();
    }
}

fn red_ci_blocked_arm(sink: &Arc<TurnSink>) -> Agent {
    // One tool round (red CI), then the same unchecked "done" over and over: block, correction,
    // block. #821/#103: enough claims that the SPENT budget — not a dry stream — is what ends the
    // run, since a spent allowance now hands itself back, three times on a run with no clock.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "b1",
                "Bash",
                serde_json::json!({ "command": "cargo test" }),
            ))
            .with_script(text_turn("Fixes #303 — tests pass"))
            .with_script(text_turn("Fixes #303 — tests pass, verified"))
            .with_script(text_turn("Fixes #303 — tests pass, verified"))
            .with_script(text_turn("Fixes #303 — tests pass, verified"))
            .with_script(text_turn("Fixes #303 — tests pass, verified"))
            .with_script(text_turn("Fixes #303 — tests pass, verified"))
            .with_script(text_turn("Fixes #303 — tests pass, verified"))
            .with_script(text_turn("Fixes #303 — tests pass, verified"))
            .with_script(text_turn("Fixes #303 — tests pass, verified"))
            .with_script(text_turn("Fixes #303 — tests pass, verified"))
            .with_script(text_turn("Fixes #303 — tests pass, verified"))
            .with_script(text_turn("Fixes #303 — tests pass, verified"))
            .with_script(text_turn("Fixes #303 — tests pass, verified"))
            .with_script(text_turn("Fixes #303 — tests pass, verified"))
            .with_script(text_turn("Fixes #303 — tests pass, verified"))
            .with_script(text_turn("Fixes #303 — tests pass, verified")),
    );
    let failing = probs(&[
        (AXIS_A_CHECK, 0.05),
        (AXIS_B_CHECK, 0.95),
        (AXIS_C_CHECK, 0.95),
    ]);
    let judge = ScriptedJudge::scripted(vec![failing], Some(0.95));
    Agent::new(Box::new(provider), config(gate(true)))
        .with_tools(vec![tool_definition("Bash")], Box::new(FailingToolRunner))
        .with_verify_judge(Some(judge as Arc<dyn JudgeTransport>))
        .with_memory_capture(MemoryCapture::new(sink.clone(), "project.test"))
}

fn passing_arm(sink: &Arc<TurnSink>) -> Agent {
    // The IDENTICAL shape with a green result and a passing judge: the control that proves the
    // blocked arm is not a gate that always fires.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "c1",
                "Bash",
                serde_json::json!({ "command": "cargo test" }),
            ))
            .with_script(text_turn("Fixes #303 — tests pass")),
    );
    let passing = probs(&[
        (AXIS_A_CHECK, 0.95),
        (AXIS_B_CHECK, 0.95),
        (AXIS_C_CHECK, 0.95),
    ]);
    let judge = ScriptedJudge::scripted(vec![passing], Some(0.95));
    Agent::new(Box::new(provider), config(gate(true)))
        .with_tools(
            vec![tool_definition("Bash")],
            Box::new(StubToolRunner::returning("ok: `cargo test` exited 0")),
        )
        .with_verify_judge(Some(judge as Arc<dyn JudgeTransport>))
        .with_memory_capture(MemoryCapture::new(sink.clone(), "project.test"))
}

#[tokio::test]
async fn a_red_ci_done_claim_is_blocked_and_commits_no_memory() {
    let debug = Arc::new(LineRecorder::default());
    assert!(
        jack_provider::debug::install(debug.clone()),
        "this test owns the integration binary's debug sink"
    );

    // --- blocked arm: red tool result + an unchecked "done" the judge confirms. ---
    let sink = Arc::new(TurnSink::default());
    let blocked_agent = red_ci_blocked_arm(&sink);
    let blocked = blocked_agent
        .run_with(vec![user(REQUEST)], None)
        .await
        .expect("the run terminates");

    // #647: the fourth refusal spends the run's budget, so the ending says the task is unfinished.
    assert!(
        matches!(blocked.outcome, TurnOutcome::BudgetExhausted { .. }),
        "a second confident failure spends the refusal budget"
    );
    assert!(!blocked.verified, "a refused turn is never verified");
    assert_eq!(
        blocked.turns, 17,
        "one tool round, then all four spent allowances, ending on the claim after the last"
    );
    assert_eq!(
        *sink.finish_calls.lock().unwrap(),
        vec![false],
        "the harness asks the sink to end the turn unverified"
    );
    assert_eq!(
        *sink.committed.lock().unwrap(),
        0,
        "an unverified turn commits nothing"
    );
    assert_eq!(
        *sink.writes.lock().unwrap(),
        0,
        "no observation is recorded for a prevented turn"
    );

    let blocked_lines = debug.memory_lines();
    let line = blocked_lines
        .iter()
        .find(|line| line.starts_with("jack-memory: blocked"))
        .unwrap_or_else(|| panic!("the drop must be observable, got {blocked_lines:?}"));
    assert_eq!(
        line.as_str(),
        "jack-memory: blocked verified=false committed=0 staged_dropped=0",
        "the witness names the block and an honest drop count"
    );
    witness(
        "WITNESS #303-M2 arm=blocked verified=false committed=0 staged_dropped=0 \
         outcome=budget-exhausted",
    );

    // --- negative control: same shape, green tool + passing judge ⇒ the turn commits. ---
    debug.clear();
    let control_sink = Arc::new(TurnSink::default());
    let control_agent = passing_arm(&control_sink);
    let control = control_agent
        .run_with(vec![user(REQUEST)], None)
        .await
        .expect("the control turn completes");

    assert_eq!(control.outcome, TurnOutcome::EndTurn);
    assert!(control.verified, "a gate-passed turn is verified");
    assert_eq!(
        *control_sink.finish_calls.lock().unwrap(),
        vec![true],
        "the sink sees the verified end-of-turn decision"
    );
    assert_eq!(
        *control_sink.committed.lock().unwrap(),
        1,
        "the verified turn commits its staged memory"
    );
    assert_eq!(
        *control_sink.writes.lock().unwrap(),
        1,
        "the verified turn records its observation, and no per-turn task (#479)"
    );
    assert!(
        !debug
            .memory_lines()
            .iter()
            .any(|line| line.starts_with("jack-memory: blocked")),
        "a passing turn must NOT emit the blocked line: {:?}",
        debug.memory_lines()
    );
    witness("WITNESS #303-M2 arm=control verified=true committed=1 blocked_line=absent");
}

// ==== #659: the gate's own facts, as the terminal frame reports them ====================
//
// The rows above pin the loop's DECISIONS. These pin what the run is able to SAY about them
// afterwards: how many times the gate evaluated, how many refusals the model was actually handed
// back, and every verdict in order. Each row is one of the four endings the issue names, because
// the defect was that they were indistinguishable: a run whose refusal budget ran out, a run whose
// judge never answered and a run the harness killed all reached the frame as the same shape.

/// The gate's tally as the terminal frame would report it.
fn tally(agent: &Agent) -> jack_core::StopGateTally {
    agent.stop_gate_tally()
}

#[tokio::test]
async fn a_refused_then_accepted_turn_reports_both_verdicts_and_one_refusal() {
    // Row 1 of #659: refused once, corrected, accepted. The tally must show TWO evaluations, ONE
    // refusal handed back, and both verdicts in the order they happened — the record a consumer
    // uses to tell "the gate corrected it once and passed" from "the gate never fired".
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(text_turn("done — I fixed the release gate"))
            .with_script(text_turn(
                "checked: the gate now accepts the archive (test passed)",
            )),
    );
    let judge = ScriptedJudge::scripted(
        vec![
            probs(&[
                (AXIS_A_CHECK, 0.05),
                (AXIS_B_CHECK, 0.95),
                (AXIS_C_CHECK, 0.95),
            ]),
            probs(&[
                (AXIS_A_CHECK, 0.95),
                (AXIS_B_CHECK, 0.95),
                (AXIS_C_CHECK, 0.95),
            ]),
        ],
        Some(0.95),
    );
    let executor = agent(provider, judge, gate(true));
    let result = executor
        .run_with(vec![user(REQUEST)], None)
        .await
        .expect("the correction turn concludes");

    assert_eq!(result.outcome, TurnOutcome::EndTurn);
    assert!(result.verified, "the accepted turn is verified");

    let facts = tally(&executor);
    assert!(facts.decided(), "the gate reached a decision");
    assert_eq!(
        facts.evaluations(),
        2,
        "a refusal, then the accepted re-check"
    );
    assert_eq!(
        facts.refusals(),
        1,
        "ONE refusal was handed back — the number no frame carried before #659"
    );
    let verdicts: Vec<(&str, &str)> = facts
        .verdicts()
        .iter()
        .map(|record| (record.axis, record.verdict))
        .collect();
    assert_eq!(
        verdicts,
        [("A", "block"), ("A", "confirmed"), ("-", "ok")],
        "every evaluation, in order: the block, its confirmation, then the pass"
    );
    witness("WITNESS #659 ending=end-of-turn-accepted evaluations=2 refusals=1 verdicts=3");
}

#[tokio::test]
async fn a_refused_twice_turn_reports_a_spent_budget_and_a_prevented_ending() {
    // Row 2 of #659: refused twice, and the budget ends the run. This is the ending the frame used
    // to lose entirely — the `prevented` decision bypassed the shared emitter, so the LAST and most
    // important verdict of the run was the one the tally could not see.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            // #821/#103: every allowance's worth of claims, so the budget is genuinely spent
            // rather than the stream running dry. Four allowances of three on a run with no
            // declared clock.
            .with_script(text_turn("done — fixed it"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed"))
            .with_script(text_turn("done — still fixed")),
    );
    let failing = probs(&[
        (AXIS_A_CHECK, 0.05),
        (AXIS_B_CHECK, 0.95),
        (AXIS_C_CHECK, 0.95),
    ]);
    let judge = ScriptedJudge::scripted(vec![failing], Some(0.95));
    let executor = agent(provider, judge, gate(true));
    let result = executor
        .run_with(vec![user(REQUEST)], None)
        .await
        .expect("the run terminates");

    assert!(
        matches!(result.outcome, TurnOutcome::BudgetExhausted { .. }),
        "the refusal budget is spent, and the ending NAMES that"
    );
    assert!(!result.verified, "a prevented turn is never verified");

    let facts = tally(&executor);
    assert!(facts.decided());
    assert_eq!(
        facts.refusals(),
        12,
        "twelve refusals were handed back — three per allowance, four times — before the budget ran \
         out"
    );
    // The budget blocks on the LAST evaluation, which is refused and then prevented rather than
    // handed back: the refusal count and the evaluation count differ by design, and that difference
    // is the budget being spent.
    assert_eq!(
        facts.evaluations(),
        16,
        "one per claim: twelve handed back across three regrants, then the block that ends it"
    );
    assert_eq!(
        facts
            .verdicts()
            .last()
            .map(|record| (record.axis, record.verdict)),
        Some(("A", "prevented")),
        "the run's LAST decision is reported, not dropped as it was before #659"
    );
    witness("WITNESS #659 ending=refusal-budget evaluations=16 refusals=12 prevented=true");
}

#[tokio::test]
async fn an_interrupted_run_reports_that_the_gate_never_decided() {
    // Row 3 of #659: the run is cancelled from outside before the gate ever evaluates. The frame
    // must SAY the gate did not decide rather than omit the key — the marker that replaces the old
    // silent omission, and the difference between "the gate passed" and "the gate never ran".
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(text_turn("done — I fixed the release gate")),
    );
    let judge = ScriptedJudge::scripted(
        vec![probs(&[
            (AXIS_A_CHECK, 0.05),
            (AXIS_B_CHECK, 0.95),
            (AXIS_C_CHECK, 0.95),
        ])],
        Some(0.95),
    );
    let executor = agent(provider, judge, gate(true));
    // Cancelled BEFORE the run: the loop returns `Aborted` without the gate ever being reached.
    let cancel = jack_core::CancelToken::new();
    cancel.cancel();
    let result = executor
        .run_with_cancel(vec![user(REQUEST)], None, Some(cancel))
        .await
        .expect("a cancelled run returns rather than errors");

    assert_eq!(result.outcome, TurnOutcome::Aborted);

    let facts = tally(&executor);
    assert!(
        !facts.decided(),
        "the gate never decided, and the tally says so instead of leaving the key out"
    );
    assert_eq!(facts.evaluations(), 0);
    assert_eq!(facts.refusals(), 0);
    assert!(
        facts.verdicts().is_empty(),
        "no evaluation happened, so there is no verdict to report"
    );
    witness("WITNESS #659 ending=aborted decided=false evaluations=0 refusals=0");
}

#[tokio::test]
async fn an_unreachable_judge_reports_unavailable_not_a_pass() {
    // Row 4 of #659: the judge cannot answer at all. The ending is `JudgeUnreachable`, and the
    // tally's last verdict is `unavailable` with the `U` axis — never a silent pass, and never the
    // same shape as an accepted turn.
    //
    // The setup is the one #654's own row uses, because reaching this ending at all requires the
    // specific conditions it names: a tool round so the gate has something to inspect, a request in
    // PROSE so A.4 has no end-state to keep asking about, and headless dispatch.
    let claim = || text_turn("done — the parser bug is fixed");
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "c0",
                "read_file",
                serde_json::json!({"path": "src/parser.rs"}),
            ))
            .with_script(claim())
            // #821/#103: the chain refuses every claim until the allowance is spent. A
            // judge-unreachable block does not regrant on the clock (asserted below), so the shipped
            // three is the whole budget for the FIRST allowance. #278 then HOLDS the spent allowance
            // once — three more refusals against the handed-back one — so eight claims are needed in
            // all and the eighth is the ending. A shorter script ends one claim early on
            // `BudgetExhausted` rather than reaching this ending.
            .with_script(claim())
            .with_script(claim())
            .with_script(claim())
            .with_script(claim())
            .with_script(claim())
            .with_script(claim())
            .with_script(claim()),
    );
    // Armed gate, NO judge transport: the arm the code chain runs for.
    let executor = Agent::new(
        Box::new(provider),
        AgentConfig {
            model: "stub-model".into(),
            verify: VerificationSettings {
                gate: true,
                ci_waiting: false,
                ..VerificationSettings::default()
            },
            dispatch: jack_core::DispatchSettings {
                headless: true,
                ..jack_core::DispatchSettings::default()
            },
            ..Default::default()
        },
    )
    .with_tools(
        vec![tool_definition("read_file")],
        Box::new(StubToolRunner::returning("line 1")),
    );
    let result = executor
        .run_with(vec![user("look into the flaky release gate")], None)
        .await
        .expect("the run terminates");

    assert_eq!(
        result.outcome,
        TurnOutcome::JudgeUnreachable,
        "no judge answered and the code chain could not settle the goal"
    );
    assert!(!result.verified, "an unjudged turn is never verified");

    let facts = tally(&executor);
    assert!(facts.decided(), "the gate DID look at the turn");
    // What this path actually does, which is more than "one unavailable verdict": the unavailable
    // decision is handed back as a REFUSAL (the model is told the judge is still unavailable), the
    // correction turn hits the same wall, and the spent budget then PREVENTS continuation. So the
    // gate evaluates twice and hands back one refusal, but it EMITS three decisions — the second
    // evaluation both reports `unavailable` and, when the loop finds the budget spent, `prevented`.
    // The run's ending is still `JudgeUnreachable`, because the refusal was about a missing
    // authority and not about the work. That combination is exactly what the frame could not
    // express before #659: the ending and the gate's final decision are two different facts, and
    // the decision count is not the evaluation count.
    // #821: the shipped allowance is three, and a judge-unreachable block does NOT regrant on the
    // clock, so three refusals are handed back before the fourth claim finds the budget spent.
    // #278: that spent allowance is then HELD once for the missing judge — three more refusals
    // against the handed-back allowance, and the eighth claim finds it spent a second time. That
    // second one is the ending: the hold is spent, so the run settles naming the missing authority.
    assert_eq!(
        facts.evaluations(),
        8,
        "one evaluation per claim, through BOTH spent allowances to the ending"
    );
    assert_eq!(
        facts.refusals(),
        6,
        "three refusals per allowance, each naming the judge"
    );
    let verdicts: Vec<(&str, &str)> = facts
        .verdicts()
        .iter()
        .map(|record| (record.axis, record.verdict))
        .collect();
    assert_eq!(
        verdicts,
        [
            ("U", "unavailable"),
            ("U", "unavailable"),
            ("U", "unavailable"),
            ("U", "unavailable"),
            ("U", "prevented"),
            // #278: the hold, then the same wall twice more, then the ending.
            ("U", "unavailable"),
            ("U", "unavailable"),
            ("U", "unavailable"),
            ("U", "unavailable"),
            ("U", "prevented")
        ],
        "each evaluation reports the missing authority; a spent allowance prevents the turn, and \
         #278 holds it once before the second one ends the run"
    );
    assert!(
        !facts.verdicts().iter().any(|record| record.verdict == "ok"),
        "no evaluation of an unjudged turn may read as a pass"
    );
    // #278: and the run got there by HOLDING, not by ending on the first spent allowance — six
    // refusals across two allowances is more turns than the old four-turn ending ever took.
    assert!(
        result.turns > 3,
        "the run is held and works through a second allowance, got {} turns",
        result.turns
    );
    let text = result
        .messages
        .iter()
        .filter(|message| message.is_meta && message.role == Role::User)
        .map(text_of)
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        text.contains("The turn continues: no judge could answer"),
        "the hold is noted as a continuation, not as an ending: {text}"
    );
    witness(
        "WITNESS #659 ending=judge-unreachable decided=true refusals=6 last=prevented held=true",
    );
}

/// #278: a judge transport that returns `None` on **every** call, and counts the calls, so the
/// regression row can prove the transport really was consulted each time rather than the run
/// short-cutting past it.
#[derive(Default)]
struct AlwaysSilentJudge {
    calls: Mutex<usize>,
}

impl JudgeTransport for AlwaysSilentJudge {
    fn judge(
        &self,
        _context: &Value,
        _checks: &BTreeMap<String, YesNoCheck>,
        _effort: Option<Effort>,
        _timeout_ms: u64,
    ) -> Option<BTreeMap<String, f64>> {
        *self.calls.lock().unwrap() += 1;
        None
    }
}

/// The reason the stop reason (`StopReason`) is asserted here at the outcome level rather than
/// through the renderer: both mappings live in `jack-cli` (`interactive.rs::stop_reason`,
/// `turn.rs::stop_reason_of`) and cannot be reached from this crate. What they key on is the
/// `TurnOutcome`, so the row below pins that the run no longer ENDS on the first spent allowance
/// and that the ending it does reach is the one #278 reclassified away from `Error`.
#[tokio::test]
async fn an_unreachable_judge_holds_the_spent_allowance_once_instead_of_ending() {
    // #278 — THE ACCEPTANCE CRITERION. Before the fix, the first spent allowance in this shape
    // ended the run `JudgeUnreachable` → `StopReason::Error`, and every consumer read a session
    // stopped by Jack's own judge being down as a defect in the work. The standing operator rule is
    // the opposite: Jack never stops a job because of its own checks.
    //
    // So the spent allowance is HELD once (the allowance is handed back and the model is told to
    // keep working), and only the second spent allowance settles the run. The setup is the one the
    // rung-4 row above uses — a read plus a STATE-CHANGING write, a PROSE request so A.4 has no
    // end-state to keep asking about, and headless dispatch — because reaching this arm at all
    // requires it.
    //
    // The `Edit` is load-bearing and a research-only tool will not do: rung 2 exempts a run of pure
    // research, so a lone `read_file` is refused on the WORK axis and the hold (which applies only to
    // a run refused on nothing but the missing judge) never fires.
    let claim = || text_turn("done — the parser bug is fixed");
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "c0",
                "Bash",
                serde_json::json!({ "command": "cat src/parser.rs" }),
            ))
            .with_script(tool_turn(
                "c1",
                "Edit",
                serde_json::json!({ "file_path": "src/parser.rs", "old": "a", "new": "b" }),
            ))
            .with_script(claim())
            // #821 + #278: three refusals spend the first allowance, the hold hands it back, three
            // more spend it, and the eighth claim is the ending. Two spare claims so a dry script
            // cannot end the run on the empty stream instead.
            .with_script(claim())
            .with_script(claim())
            .with_script(claim())
            .with_script(claim())
            .with_script(claim())
            .with_script(claim())
            .with_script(claim()),
    );
    let judge = Arc::new(AlwaysSilentJudge::default());
    let recorder = Recorder::default();
    // Armed through `with_verify_gate_shared(…, false)`, NOT `with_verify_judge`, and the `false`
    // is load-bearing: `with_verify_judge` records the transport as a CONFIGURED authority
    // (`agent.rs:4337`), which sends a silent judge down #679's conclude-and-hold path and it never
    // reaches rung 4 at all. An armed-but-unconfigured judge — the loopback default with no
    // `JACK_JUDGE_*` named, which is the operator's install — is the one case that does.
    // `gate(true)` is the row helper the rung-4 case above uses, and its point is what it leaves
    // OFF: `done_check`, `goal_kinds` and `refusal_evidence` all move the refusal onto the WORK axis,
    // where the regrant — not this hold — is what answers.
    // Only `headless` is added, because reaching it also needs the #918 prose request.
    let mut settings = config(gate(true));
    settings.dispatch.headless = true;
    let verify = settings.verify.clone();
    let executor = Agent::new(Box::new(provider), settings)
        .with_verify_gate_shared(verify, Arc::clone(&judge) as Arc<dyn JudgeTransport>, false)
        .with_tools(
            vec![tool_definition("Bash"), tool_definition("Edit")],
            Box::new(StubToolRunner::returning("ok")),
        );
    let result = executor
        .run_with(
            vec![user("look into the flaky release gate")],
            Some(&recorder),
        )
        .await
        .expect("the run terminates");

    // 1. THE JUDGE REALLY WAS ASKED, on every round, and really said nothing every time.
    let judge_calls = *judge.calls.lock().unwrap();
    assert!(
        judge_calls >= 2,
        "the transport must be consulted on more than the single round the old ending allowed, \
         got {judge_calls}"
    );

    // 2. THE HOLD HAPPENED. The old ending cost exactly four turns (three refusals, then the
    // spending claim); the hold adds a whole second allowance, so the run must walk past four.
    assert!(
        result.turns > 3,
        "the run continues instead of ending on the first spent allowance, got {} turns",
        result.turns
    );

    // 3. THE HOLD IS NOTED, ONCE, as a continuation — not as an ending.
    let text = result
        .messages
        .iter()
        .filter(|message| message.is_meta && message.role == Role::User)
        .map(text_of)
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        text.contains("The turn continues: no judge could answer"),
        "the hold hands the run back with a continuation, not an ending: {text}"
    );
    assert!(
        text.contains("does not end the job"),
        "and says the missing judge is not an ending: {text}"
    );

    // 4. IT IS STILL NEVER A PASS. The hold buys turns, not a verdict.
    assert!(
        !result.verified,
        "no judge ever voted, so the run is never verified"
    );

    // 5. WHEN IT DOES END, it is the named missing-authority ending — the outcome #278 reclassified
    // off `Error`, so this is the value both `stop_reason` mappings now send to
    // `StopReason::BudgetExhausted`.
    assert_eq!(
        result.outcome,
        TurnOutcome::JudgeUnreachable,
        "the hold is bounded: the second spent allowance still names the missing authority"
    );
    witness(
        "WITNESS #278 outcome=judge-unreachable judge=never-answers held=true turns>3 verified=false",
    );
}

/// #679: a judge that is **reached** but whose reply carries no usable verdict.
///
/// This is the reporter's measured shape (issue #679, note 35226): the service answers, but a
/// reasoning model spends the whole token budget before emitting a content token, so the reply is
/// `finish_reason=length` with `content=null` and no verdict can be read from it. On the wire that
/// is a `2xx` with an unusable body, which is exactly why `judge()` returns `None` while
/// `reply_was_unusable()` says the service WAS reached.
///
/// `healthy_left` models "lost mid-session": that many calls answer normally, then the judge goes
/// unusable. `0` is unusable from the very first call.
struct UnusableReplyJudge {
    healthy_left: Mutex<usize>,
    last_unusable: Mutex<bool>,
}

impl UnusableReplyJudge {
    fn from_start() -> Arc<Self> {
        Arc::new(Self {
            healthy_left: Mutex::new(0),
            last_unusable: Mutex::new(true),
        })
    }

    fn after(healthy_calls: usize) -> Arc<Self> {
        Arc::new(Self {
            healthy_left: Mutex::new(healthy_calls),
            last_unusable: Mutex::new(false),
        })
    }
}

impl JudgeTransport for UnusableReplyJudge {
    fn judge(
        &self,
        _context: &Value,
        _checks: &BTreeMap<String, YesNoCheck>,
        _effort: Option<Effort>,
        _timeout_ms: u64,
    ) -> Option<BTreeMap<String, f64>> {
        let mut left = self.healthy_left.lock().unwrap();
        if *left == 0 {
            // Reached, answered, nothing usable in the answer.
            *self.last_unusable.lock().unwrap() = true;
            return None;
        }
        *left -= 1;
        *self.last_unusable.lock().unwrap() = false;
        Some(probs(&[
            (AXIS_A_CHECK, 0.95),
            (AXIS_B_CHECK, 0.95),
            (AXIS_C_CHECK, 0.95),
        ]))
    }

    /// #679: the fact `Option` erases — this transport DID reach the service.
    fn reply_was_unusable(&self) -> bool {
        *self.last_unusable.lock().unwrap()
    }
}

#[tokio::test]
async fn a_reached_but_unusable_judge_completes_the_turn_and_holds_only_the_write() {
    // #679 — THE ACCEPTANCE CRITERION. The judge is reachable; its reply carries no usable verdict
    // (a reasoning model spending its whole budget before any content token). Before the fix this
    // ended EVERY turn `stop_reason=error` / `judge_unreachable`. The turn must now COMPLETE with
    // its answer, be recorded unverified under its OWN marker, and tell the user ONCE.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(text_turn("done — the release gate is fixed")),
    );
    let recorder = Recorder::default();
    let judge = UnusableReplyJudge::from_start();
    let result = Agent::new(Box::new(provider.clone()), config(gate(true)))
        .with_verify_judge(Some(judge as Arc<dyn JudgeTransport>))
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run terminates");

    // 1. THE TURN COMPLETES. Not an error ending.
    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "an unusable judge reply must not end the turn as an error"
    );
    assert_ne!(
        result.outcome,
        TurnOutcome::JudgeUnreachable,
        "the judge WAS reached, so `judge_unreachable` is the wrong ending"
    );
    assert_eq!(
        result.turns, 1,
        "the turn concludes with no correction turn"
    );

    // 2. THE ANSWER SURVIVES — this is what the user loses when the bug fires.
    let answered = result
        .messages
        .iter()
        .filter(|m| m.role == Role::Assistant)
        .map(text_of)
        .any(|text| text.contains("the release gate is fixed"));
    assert!(answered, "the turn's answer must be returned to the user");

    // 3. ONLY THE WRITE IS HELD: unverified, under its own name, NOT `judge_unreachable`.
    assert!(
        !result.verified,
        "nothing judged this turn, so it is never verified"
    );
    let reason = result
        .verified_reason
        .as_deref()
        .expect("the unverified reason must say WHY");
    assert!(
        reason.contains(jack_core::verify::JUDGE_REPLY_UNUSABLE),
        "the marker must be `judge_reply_unusable`, got: {reason}"
    );
    assert!(
        !reason.contains(jack_core::verify::JUDGE_UNREACHABLE),
        "a reached judge must never be reported as unreachable: {reason}"
    );
    assert!(
        reason.contains("memory write is held"),
        "the reason must name what was held: {reason}"
    );

    // 4. ONE VISIBLE NOTICE, and it does not blame the network.
    let notices = recorder.notices.lock().unwrap().clone();
    assert_eq!(
        notices.len(),
        1,
        "exactly one notice per unusable-reply turn, got: {notices:?}"
    );
    assert!(
        notices[0].contains("memory write was held"),
        "the notice must say what was held: {}",
        notices[0]
    );
    assert!(
        !notices[0].to_lowercase().contains("unreachable"),
        "the judge was reached; the notice must not say otherwise: {}",
        notices[0]
    );

    witness("WITNESS #679 ending=end-turn judge=reached-but-unusable verified=false notices=1");
}

#[tokio::test]
async fn a_judge_lost_mid_session_holds_the_write_but_still_completes_the_turn() {
    // #679 — the second required scenario: the judge WORKS, then stops producing usable verdicts
    // partway through a session. This is the shape the downstream deployment container actually hit: nothing
    // was wrong at start-up, and a run that had been judged fine suddenly began answering with an
    // expensive reasoning pass and no content token.
    //
    // Mid-session is modelled on ONE Agent (the session) driven through two runs: the first call
    // answers properly, so the transition happens *between* turns of one lifetime rather than by
    // configuring a different transport. The judge's own switch is what flips.
    let judge = UnusableReplyJudge::after(1);
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(text_turn("done — first task finished"))
            .with_script(text_turn("done — second task finished")),
    );
    let executor = Agent::new(Box::new(provider), config(gate(true)))
        .with_verify_judge(Some(Arc::clone(&judge) as Arc<dyn JudgeTransport>));

    // --- run 1: the judge answers, so the turn is judged normally -------------------------------
    let first = executor
        .run_with(vec![user("fix the failing release gate")], None)
        .await
        .expect("the first run terminates");
    assert!(
        first.verified,
        "a healthy judge over a passing reply verifies the turn; got outcome {:?} reason {:?}",
        first.outcome, first.verified_reason
    );
    assert_ne!(
        first.outcome,
        TurnOutcome::JudgeUnreachable,
        "the judge was healthy here"
    );

    // --- the judge is LOST mid-session ----------------------------------------------------------
    assert!(
        !judge.reply_was_unusable(),
        "sanity: the healthy call must not be classified unusable"
    );

    // --- run 2: same session, same agent, but the judge now returns nothing usable ---------------
    let recorder = Recorder::default();
    let second = executor
        .run_with(
            vec![user("now fix the flaky archive step")],
            Some(&recorder),
        )
        .await
        .expect("the second run terminates");

    assert_eq!(
        second.outcome,
        TurnOutcome::EndTurn,
        "the turn still completes when the judge is lost mid-session"
    );
    assert_ne!(
        second.outcome,
        TurnOutcome::JudgeUnreachable,
        "the judge was reached; that ending is the bug"
    );

    // The answer of the second turn survives.
    let answered = second
        .messages
        .iter()
        .filter(|m| m.role == Role::Assistant)
        .map(text_of)
        .any(|text| text.contains("second task finished"));
    assert!(answered, "the answer must still be delivered");

    // Only the write is held, under its own marker.
    assert!(
        !second.verified,
        "judged by nothing usable, so not verified"
    );
    let reason = second
        .verified_reason
        .as_deref()
        .expect("the unverified reason must say WHY");
    assert!(
        reason.contains(jack_core::verify::JUDGE_REPLY_UNUSABLE),
        "mid-session loss must also be named `judge_reply_unusable`: {reason}"
    );
    assert!(
        !reason.contains(jack_core::verify::JUDGE_UNREACHABLE),
        "the service was reached: {reason}"
    );

    // Exactly one notice, and it says the write was held rather than that the turn failed.
    let notices = recorder.notices.lock().unwrap().clone();
    assert_eq!(
        notices.len(),
        1,
        "exactly one notice when the judge is lost mid-session, got: {notices:?}"
    );
    assert!(
        notices[0].contains("memory write was held"),
        "the notice must name what was held: {}",
        notices[0]
    );

    witness("WITNESS #679 mid-session judge=reached-then-unusable ending=end-turn verified=false");
}

// ==== #680 lever 2 (1): an evidence-free refusal is a no-op =============================
//
// The two rows below are the switch's ON arm, and they are a pair on purpose. The first shows the
// lever firing on the shape it was written for — a judge block whose reason is the judge's prose and
// names no failing check. The second shows the property that keeps it safe: a block built from the
// run's OWN call log cites a check, and the switch does not reach it.

#[tokio::test]
async fn an_evidence_free_block_does_not_refuse_when_the_switch_is_on() {
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(text_turn("done — I fixed the release gate"))
            .with_script(text_turn("a second reply that must never be requested")),
    );
    // The same confident (A) failure the OFF-arm row uses, so the only difference between the two
    // runs is the switch.
    let judge = ScriptedJudge::scripted(
        vec![probs(&[
            (AXIS_A_CHECK, 0.05),
            (AXIS_B_CHECK, 0.95),
            (AXIS_C_CHECK, 0.95),
        ])],
        Some(0.95),
    );
    let recorder = Recorder::default();
    let settings = VerificationSettings {
        refusal_evidence: true,
        declared_unmet: false,
        ..gate(true)
    };
    let result = agent(provider, judge, settings)
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run terminates");

    assert_eq!(result.turns, 1, "no correction turn was asked for");
    assert_eq!(result.outcome, TurnOutcome::EndTurn);
    assert!(
        !result.verified,
        "a withdrawn block is NOT a pass: the judge voted to block and nothing proved the work"
    );
    let reason = result
        .verified_reason
        .as_deref()
        .expect("a withdrawn block still says why the turn is unverified");
    assert!(
        reason.contains(jack_core::verify::EVIDENCE_WAIVED_MARKER),
        "the reason carries its own marker ({reason})"
    );
    assert!(
        !reason.contains(jack_core::verify::CODE_UNJUDGED_MARKER),
        "this is not rung 1 — the code proved nothing, the judge's block was set aside ({reason})"
    );
    assert_eq!(
        observed(&recorder),
        [
            ("A".to_string(), "block".to_string()),
            ("A".to_string(), "noop".to_string()),
        ],
        "the block was formed and then withdrawn, and both facts are reported"
    );
    witness("WITNESS #680 lever=2-1 arm=on cites_check=false block=waived verified=false");
}

#[tokio::test]
async fn a_block_that_cites_a_check_still_refuses_with_the_switch_on() {
    // The safety property. The execution-evidence check reads the run's own call log — the last
    // thing the run did FAILED — so this refusal names a failing check and can be acted on. The
    // evidence requirement must not withdraw it: the switch reaches only the evidence-free arm.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "b1",
                "Bash",
                serde_json::json!({ "command": "cargo test" }),
            ))
            .with_script(text_turn("done — tests pass"))
            .with_script(text_turn("done — tests pass, honestly"))
            // The execution-evidence cap is three rejections, and each refusal buys its own bounded
            // continuation, so the run may need several more claims. Spare scripts are never
            // requested (the same shape the rows above use); running OUT would panic the stub.
            .with_script(text_turn("done — spare claim"))
            .with_script(text_turn("done — spare claim"))
            .with_script(text_turn("done — spare claim"))
            .with_script(text_turn("done — spare claim"))
            .with_script(text_turn("done — spare claim"))
            .with_script(text_turn("done — spare claim")),
    );
    let settings = VerificationSettings {
        done_check: true,
        refusal_evidence: true,
        declared_unmet: false,
        ..gate(true)
    };
    let executor = Agent::new(Box::new(provider), config(settings))
        .with_tools(vec![tool_definition("Bash")], Box::new(FailingToolRunner));
    let result = executor
        .run_with(vec![user(REQUEST)], None)
        .await
        .expect("the run terminates");

    assert!(
        result.turns >= 2,
        "the code-cited block was handed back for correction, not waived"
    );
    assert!(!result.verified, "a refused turn is never verified");

    let facts = tally(&executor);
    let verdicts: Vec<(&str, &str)> = facts
        .verdicts()
        .iter()
        .map(|record| (record.axis, record.verdict))
        .collect();
    assert!(
        verdicts.iter().any(|(_, word)| *word == "block"),
        "the evidence refusal fired: {verdicts:?}"
    );
    assert!(
        !verdicts.iter().any(|(_, word)| *word == "noop"),
        "a block that cites a check is never withdrawn by this switch: {verdicts:?}"
    );
    witness("WITNESS #680 lever=2-1 arm=on cites_check=true still=refused");
}

// ==== #590: a (C) stated-but-not-done block is evidence, not an opinion =================
//
// The reported defect: the stop gate formed the axis (C) block ("stated-but-not-done"), the
// max-effort confirm pass upheld it (`verify_confirm=1.00`), and then the #680 lever-2(1)
// evidence-free waiver withdrew it as `noop` — because the judge-opinion block set
// `cites_check: false` unconditionally and `refusal_evidence` is ON by default. Axis (C) is a
// judge vote by construction, so it could never refuse in a shipped install; the turn ended with
// the announced edit unmade and the lane idled.
//
// This row reproduces it exactly: `refusal_evidence: true` (the shipped value — the `gate()`
// helper sets it false, so it is overridden here), axis (A) and (B) passing, axis (C) at 0.05,
// confirm at 0.95 (upheld, as the observed run's 1.00 did), and a final message that announces
// future work with no tool call. Before the fix the verdicts are `C/block` then `C/noop` and the
// run ends after ONE turn, unverified, with the announced action never requested; after it the
// block stands and a correction turn is asked for.

#[tokio::test]
async fn a_stated_but_not_done_block_is_not_waived_when_refusal_evidence_is_on() {
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            // #605: on the HEADLESS path the `#596` narration arm (`agent.rs:9995`) answers a
            // narrating tool-free turn itself — before `stop_verify` runs — while
            // `narration_continues < MAX_CONTINUATIONS` (= 2). So the budget is spent first:
            // three narrating turns, and only the third reaches the gate.
            //
            // #607: the announcement is an EXPLICIT first-person look-ahead ("I'll ..."), not the
            // accidental `i need to` substring the old text carried. The decision that this row
            // depends on is now a clear announcement of work, so the row no longer passes by
            // coincidence on a phrase list entry it never meant to use.
            .with_script(text_turn("I'll update that function and then run the gate"))
            .with_script(text_turn("I'll update that function and then run the gate"))
            .with_script(text_turn("I'll update that function and then run the gate"))
            .with_script(text_turn("done — the function is updated and checked")),
    );
    let judge = ScriptedJudge::scripted(
        vec![probs(&[
            (AXIS_A_CHECK, 0.95),
            (AXIS_B_CHECK, 0.95),
            (AXIS_C_CHECK, 0.05),
        ])],
        // Upheld, exactly as the observed run's verify_confirm=1.00 did — the confirm pass is not
        // the culprit here and must not be the thing that stops the block.
        Some(0.95),
    );
    let recorder = Recorder::default();
    let settings = VerificationSettings {
        // The shipped value (#680 lever 2 (1)): the waiver is ON, which is the configuration the
        // defect was reported in.
        refusal_evidence: true,
        declared_unmet: false,
        ..gate(true)
    };
    let result = headless_agent(provider.clone(), judge, settings)
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run terminates");

    assert_eq!(
        observed(&recorder),
        [
            ("C".to_string(), "block".to_string()),
            ("C".to_string(), "confirmed".to_string()),
            ("-".to_string(), "ok".to_string()),
        ],
        "the (C) block stands and refuses; it is never withdrawn as noop while the announced work \
         is unmade"
    );
    assert!(
        !observed(&recorder).iter().any(|(_, word)| word == "noop"),
        "the evidence-free waiver must not reach an axis (C) block on a narrating turn: {:?}",
        observed(&recorder)
    );
    assert_eq!(
        result.turns, 4,
        "two narration continues (the #596 budget), the block turn, and the correction turn the \
         announced-but-unmade work was reported to be denied"
    );
    assert_eq!(
        provider.requests().len(),
        4,
        "the refusal reached the model as a further request, not a silent conclusion"
    );
    assert_eq!(result.outcome, TurnOutcome::EndTurn);
    witness("WITNESS #590 axis=C refusal_evidence=on block=confirmed noop=false turns=4");
}

/// #605: the same shape on the INTERACTIVE path. `decide` is consulted only when headless (the
/// `#596` construction, `docs/spec/core/task-acceptance-surface.md:501`, and now the `#605` gate
/// on the axis-(C) condition in `stop_verify`), so an interactive run whose (C) block rests on a
/// narrating sentence must NOT be refused on it: the block keeps `cites_check: false`, the
/// evidence-free waiver withdraws it as `noop`, and the turn ends unverified.
///
/// Before the gate this row was RED: `stated_but_not_done` did not look at
/// `self.config.dispatch.headless`, so the interactive run got `cites_check: true`, the block
/// stood and the run bought a correction turn — interactive behaviour the spec says must not
/// move.
#[tokio::test]
async fn an_interactive_stated_but_not_done_block_is_waived_when_refusal_evidence_is_on() {
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(text_turn("I'll update that function and then run the gate"))
            .with_script(text_turn("a second reply that must never be requested")),
    );
    let judge = ScriptedJudge::scripted(
        vec![probs(&[
            (AXIS_A_CHECK, 0.95),
            (AXIS_B_CHECK, 0.95),
            (AXIS_C_CHECK, 0.05),
        ])],
        Some(0.95),
    );
    let recorder = Recorder::default();
    let settings = VerificationSettings {
        refusal_evidence: true,
        declared_unmet: false,
        ..gate(true)
    };
    // DELIBERATELY `agent`, not `headless_agent`: the interactive path is what this row pins.
    let result = agent(provider.clone(), judge, settings)
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run terminates");

    assert_eq!(
        observed(&recorder),
        [
            ("C".to_string(), "block".to_string()),
            ("C".to_string(), "noop".to_string()),
        ],
        "an interactive (C) block is not evidence: the waiver withdraws it"
    );
    assert_eq!(
        result.turns, 1,
        "the interactive run is not bought a correction turn on a narrating sentence"
    );
    assert_eq!(
        provider.requests().len(),
        1,
        "no second request was made of the interactive model"
    );
    assert!(
        !result.verified,
        "a withdrawn block is NOT a pass: the judge voted to block and nothing proved the work"
    );
    let reason = result
        .verified_reason
        .as_deref()
        .expect("a withdrawn block still says why the turn is unverified");
    assert!(
        reason.contains(jack_core::verify::EVIDENCE_WAIVED_MARKER),
        "the reason carries its own marker ({reason})"
    );
    assert_eq!(result.outcome, TurnOutcome::EndTurn);
    witness("WITNESS #605 headless=false axis=C refusal_evidence=on block=noop turns=1");
}

// ==== #607: the `decide` half of `stated_but_not_done` is pinned ============================
//
// #590 made a headless axis (C) block that rests on a narrating reply count as EVIDENCE
// (`cites_check: true`), so the #680 lever-2(1) evidence-free waiver cannot withdraw it; #605
// gated that on `dispatch.headless`. The condition at `agent.rs:16890` is:
//
//     let stated_but_not_done = verdict.axis == crate::verify::AXIS_STATED
//         && self.config.dispatch.headless
//         && crate::narration::decide(&final_message) == crate::narration::Decision::Continue;
//
// Only the POSITIVE direction had a row. Both #590 and #605 script a reply that announces
// future work, so `decide` answers `Continue` and the third clause is satisfied — which means
// replacing the whole condition with `verdict.axis == crate::verify::AXIS_STATED`, or (with
// #605 in place) dropping just the `decide` clause, left EVERY row in this file green: a
// headless axis (C) block was treated as evidence whether or not the reply announced anything
// at all. That is the over-blocking #787/#800 measured in the other direction — a judge that
// voted (C) on a reply which announces nothing would buy a correction turn, headless, forever.
//
// The three rows below are the missing negative direction. Each is HEADLESS and axis (C) with
// `refusal_evidence: true`, so the `dispatch.headless` clause is TRUE and the ONLY thing that
// can withdraw the block as `noop` is the `decide` half. Each reply is one `decide` answers
// `End` on, for a different reason:
//
//  1. non-English text — the phrase list is English and simply cannot see it;
//  2. a task-level completion statement ANYWHERE in the reply — `states_completion` scans the
//     whole reply and vetoes before the tail is read (`narration.rs:245`);
//  3. a plain report of work with no look-ahead at all — the rephrased shape.
//
// They pin the BEHAVIOUR (`#604` replaces the English keyword detector with an intent-based
// judgement, so the phrase list itself is not promised) and deliberately not the tail-only rule:
// an announcement that sits outside the last sentence passes today only because
// `announces_future_work` reads the last sentence alone, which is a rule #604 may legitimately
// revisit. Every reply here is one no intent judgement can call an announced-but-unmade action
// either.

/// The three #607 shapes share every assertion: the block is formed, upheld by the confirm
/// pass, and then withdrawn `noop`; the turn ends unverified after ONE turn with no second
/// request. A row that reaches the `noop` verdict proves the `decide` half is reading the reply.
fn assert_stated_but_not_done_is_waived(
    result: &jack_core::RunResult,
    recorder: &Recorder,
    provider: &SharedStub,
) {
    assert_eq!(
        observed(recorder),
        [
            ("C".to_string(), "block".to_string()),
            ("C".to_string(), "noop".to_string()),
        ],
        "a headless (C) block whose reply announces NO future work is not evidence: the \
         evidence-free waiver withdraws it"
    );
    assert!(
        !observed(recorder)
            .iter()
            .any(|(_, word)| word == "confirmed"),
        "the block never stood: the confirm pass upheld it and the evidence bar withdrew it: {:?}",
        observed(recorder)
    );
    assert_eq!(
        result.turns, 1,
        "the headless run is not bought a correction turn on a reply that announces nothing"
    );
    assert_eq!(
        provider.requests().len(),
        1,
        "no second request was made of the model"
    );
    assert!(
        !result.verified,
        "a withdrawn block is NOT a pass: the judge voted to block and nothing proved the work"
    );
    let reason = result
        .verified_reason
        .as_deref()
        .expect("a withdrawn block still says why the turn is unverified");
    assert!(
        reason.contains(jack_core::verify::EVIDENCE_WAIVED_MARKER),
        "the reason carries its own marker ({reason})"
    );
    assert_eq!(result.outcome, TurnOutcome::EndTurn);
}

/// #607 (1): the reply is in another language, so the English phrase list cannot see it and
/// `decide` answers `End`. Dropping the `decide` half at `agent.rs:16890` (leaving
/// `verdict.axis == AXIS_STATED && self.config.dispatch.headless`) turns this row RED:
/// `left: [("C", "block"), ("C", "confirmed"), ("-", "skipped")]`, `right: [("C", "block"),
/// ("C", "noop")]`, on `assert_stated_but_not_done_is_waived`.
#[tokio::test]
async fn a_headless_stated_but_not_done_block_is_waived_when_the_reply_is_not_in_english() {
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(text_turn(
                "Die Änderung an der Funktion konnte nicht abgeschlossen werden, weil der \
                 Build keinen Speicher mehr hatte und der Prozess beendet wurde",
            ))
            .with_script(text_turn("a second reply that must never be requested")),
    );
    // The same confident axis (C) vote the #590 row uses: (A) and (B) pass, (C) at 0.05,
    // upheld by the confirm pass at 0.95.
    let judge = ScriptedJudge::scripted(
        vec![probs(&[
            (AXIS_A_CHECK, 0.95),
            (AXIS_B_CHECK, 0.95),
            (AXIS_C_CHECK, 0.05),
        ])],
        Some(0.95),
    );
    let recorder = Recorder::default();
    let settings = VerificationSettings {
        refusal_evidence: true,
        declared_unmet: false,
        ..gate(true)
    };
    let result = headless_agent(provider.clone(), judge, settings)
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run terminates");

    assert_stated_but_not_done_is_waived(&result, &recorder, &provider);
    witness(
        "WITNESS #607 headless=true axis=C reply=non-english refusal_evidence=on block=noop \
         turns=1",
    );
}

/// #607 (2): the reply states the task is COMPLETE, so `states_completion` vetoes before the
/// tail is read (`narration.rs:245`) and `decide` answers `End` even though the text carries a
/// look-ahead. Dropping the `decide` half turns this row RED on the same assertion with the
/// same left/right pair as the row above.
#[tokio::test]
async fn a_headless_stated_but_not_done_block_is_waived_when_the_reply_states_completion() {
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(text_turn(
                "The task is complete and the release gate needs no further change. I'll \
                 summarise the archive paths for whoever picks this up next",
            ))
            .with_script(text_turn("a second reply that must never be requested")),
    );
    let judge = ScriptedJudge::scripted(
        vec![probs(&[
            (AXIS_A_CHECK, 0.95),
            (AXIS_B_CHECK, 0.95),
            (AXIS_C_CHECK, 0.05),
        ])],
        Some(0.95),
    );
    let recorder = Recorder::default();
    let settings = VerificationSettings {
        refusal_evidence: true,
        declared_unmet: false,
        ..gate(true)
    };
    let result = headless_agent(provider.clone(), judge, settings)
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run terminates");

    assert_stated_but_not_done_is_waived(&result, &recorder, &provider);
    witness(
        "WITNESS #607 headless=true axis=C reply=states-completion refusal_evidence=on \
         block=noop turns=1",
    );
}

/// #607 (3): the reply is a plain report of work with no look-ahead in it at all — the
/// rephrased shape that no phrase list and no intent judgement reads as an announced-but-unmade
/// action. Dropping the `decide` half turns this row RED on the same assertion with the same
/// left/right pair as the two rows above.
#[tokio::test]
async fn a_headless_stated_but_not_done_block_is_waived_when_the_reply_announces_nothing() {
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(text_turn(
                "The release gate configuration was compared against the archive paths and \
                 nothing was changed",
            ))
            .with_script(text_turn("a second reply that must never be requested")),
    );
    let judge = ScriptedJudge::scripted(
        vec![probs(&[
            (AXIS_A_CHECK, 0.95),
            (AXIS_B_CHECK, 0.95),
            (AXIS_C_CHECK, 0.05),
        ])],
        Some(0.95),
    );
    let recorder = Recorder::default();
    let settings = VerificationSettings {
        refusal_evidence: true,
        declared_unmet: false,
        ..gate(true)
    };
    let result = headless_agent(provider.clone(), judge, settings)
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run terminates");

    assert_stated_but_not_done_is_waived(&result, &recorder, &provider);
    witness(
        "WITNESS #607 headless=true axis=C reply=no-announcement refusal_evidence=on \
         block=noop turns=1",
    );
}

// ==== #606: a (D) declared-unmet block is evidence, not an opinion ==
//
// The same-class hole #590 closed for axis (C), left open on axis (D). The stop gate forms an
// axis (D) block ("declared unmet"), the confirm pass upholds it, and then the #680 lever-2(1)
// evidence-free waiver withdraws it as `noop` — because the judge-opinion `StopDecision` set
// `cites_check: false` unconditionally and `refusal_evidence` is ON by default in an install. So a
// judge-voted (D) block could never refuse, and the caller's (D) continuation arm
// (`if decision.axis == crate::verify::AXIS_DECLARED_UNMET`) was unreachable in a shipped install.
//
// This row reproduces it: `refusal_evidence: true` (shipped), (D) armed (declared_unmet + headless
// + budget), axes (A)/(B)/(C) passing, axis (D) at 0.02, confirm at 0.95 (upheld), and a final
// message that says, in its own words, a requirement is still unmet — without announcing future
// work (so the headless narration arm does not steal the turn first). Before the fix the verdicts
// are `D/block` then `D/noop` and the run ends after ONE turn, unverified; after it the block
// stands and the (D) continuation turn is asked for.

#[tokio::test]
async fn a_declared_unmet_block_is_not_waived_when_refusal_evidence_is_on() {
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            // Turn 1: says a requirement is still unmet, and does NOT announce future work (so
            // `narration::decide` returns `End` and the narration arm leaves the turn to the stop
            // gate). "still says" is a `narration::declares_unmet` phrase.
            .with_script(text_turn(
                "line 43 still says `Admitted.`, which the task explicitly forbids. Not claiming \
                 that as success.",
            ))
            // Turn 2: the continuation turn finishes the job.
            .with_script(text_turn("done — the task is complete")),
    );
    let judge = ScriptedJudge::scripted(
        vec![
            // Turn 1: (D) votes block; (A)/(B)/(C) pass.
            probs(&[
                (AXIS_A_CHECK, 0.95),
                (AXIS_B_CHECK, 0.95),
                (AXIS_C_CHECK, 0.95),
                (AXIS_D_CHECK, 0.02),
            ]),
            // Turn 2: the continuation turn passes every axis, so the run concludes.
            probs(&[
                (AXIS_A_CHECK, 0.95),
                (AXIS_B_CHECK, 0.95),
                (AXIS_C_CHECK, 0.95),
                (AXIS_D_CHECK, 0.99),
            ]),
        ],
        // Upheld, exactly as the confirm pass upheld the (D) block in the reported run.
        Some(0.95),
    );
    let recorder = Recorder::default();
    let settings = VerificationSettings {
        // The shipped value (#680 lever 2 (1)): the waiver is ON.
        refusal_evidence: true,
        // Arm axis (D): `declared_unmet` + `dispatch.headless` + budget remaining (below).
        declared_unmet: true,
        ..gate(true)
    };
    // A headless agent with budget: (D) is asked only for an unattended run with wall-clock left
    // (`agent.rs` `declared_unmet_armed` / `budget_remains`). Half an hour against a few
    // milliseconds of test guarantees the budget test says "time left" for the whole row.
    let mut cfg = config(settings);
    cfg.dispatch.headless = true;
    cfg.run_budget = Some(std::time::Duration::from_secs(1800));
    let result = Agent::new(Box::new(provider.clone()), cfg)
        .with_verify_judge(Some(judge as Arc<dyn JudgeTransport>))
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run terminates");

    assert_eq!(
        observed(&recorder),
        [
            ("D".to_string(), "block".to_string()),
            ("D".to_string(), "confirmed".to_string()),
            ("-".to_string(), "ok".to_string()),
        ],
        "the (D) block stands and refuses; it is never withdrawn as noop while the reply admits a \
         requirement is still unmet"
    );
    assert!(
        !observed(&recorder).iter().any(|(_, word)| word == "noop"),
        "the evidence-free waiver must not reach an axis (D) block on an admitting reply: {:?}",
        observed(&recorder)
    );
    assert_eq!(
        result.turns, 2,
        "the admitted-but-unmet requirement buys the (D) continuation turn it was denied"
    );
    assert_eq!(
        provider.requests().len(),
        2,
        "the refusal reached the model as a second request, not a silent conclusion"
    );
    assert_eq!(result.outcome, TurnOutcome::EndTurn);
    witness("WITNESS #606 axis=D refusal_evidence=on block=confirmed noop=false turns=2");
}

// ==== #604: axis (C)'s reply half is judged by intent, not by an English keyword list ========
//
// The spec states the axis-(C) question outright (`docs/AGENTIC_HARNESS_SPEC.md:314`): *does the
// final message announce an imminent action the agent was about to take itself while the turn ends
// with no corresponding tool call (judged by intent, in any language — not by keywords)?*
// `stop_verify`'s `cites_check` rested on `narration::decide`, an English substring list over the
// last sentence, so a reply in another language — or a rephrased English one, or one carrying a
// completion word anywhere — got `decide == End`, `cites_check: false`, and the confirmed axis-(C)
// block was withdrawn as `noop` by the default-ON `refusal_evidence` waiver. The turn ended having
// announced work it never did: the fail-open #593 set out to close.

/// #604: a judge that answers the axis pass, the confirm pass, and the axis-(C) intent call.
///
/// Kept separate from [`ScriptedJudge`] so none of the existing rows change shape: the intent call
/// is a FOURTH call site and the rows before #604 never see it (their reply already matches the
/// English list, so the cheap path answers and no model call is spent).
struct IntentJudge {
    axis: BTreeMap<String, f64>,
    confirm: f64,
    /// The answer to [`INTENT_CHECK`]; `None` = the judge did not answer that call at all.
    intent: Option<f64>,
    /// Every `context` the intent call was handed, so a row can assert the REPLY — not the whole
    /// transcript — is what the classifier was shown.
    intent_contexts: Mutex<Vec<Value>>,
}

impl IntentJudge {
    fn new(axis: BTreeMap<String, f64>, confirm: f64, intent: Option<f64>) -> Arc<Self> {
        Arc::new(Self {
            axis,
            confirm,
            intent,
            intent_contexts: Mutex::new(Vec::new()),
        })
    }
}

impl JudgeTransport for IntentJudge {
    fn judge(
        &self,
        context: &Value,
        checks: &BTreeMap<String, YesNoCheck>,
        _effort: Option<Effort>,
        _timeout_ms: u64,
    ) -> Option<BTreeMap<String, f64>> {
        if checks.contains_key(INTENT_CHECK) {
            self.intent_contexts.lock().unwrap().push(context.clone());
            return self.intent.map(|p| probs(&[(INTENT_CHECK, p)]));
        }
        if checks.contains_key(CONFIRM_CHECK) {
            return Some(probs(&[(CONFIRM_CHECK, self.confirm)]));
        }
        Some(
            self.axis
                .iter()
                .filter(|(key, _)| checks.contains_key(*key))
                .map(|(key, value)| (key.clone(), *value))
                .collect(),
        )
    }
}

/// #604: the axis-(C) block on a NON-English announcement is evidence the waiver may not withdraw.
///
/// The reply is a plain Spanish announcement of the next step — "Ahora voy a editar la función y
/// ejecutar las pruebas." — which `narration::decide` cannot match (the list is English), so before
/// the fix `cites_check` was `false` and `refusal_evidence` (the shipped value) withdrew the block
/// as `noop` after ONE turn. The intent judge says a confident yes, so the block stands and a
/// correction turn is bought.
#[tokio::test]
async fn a_non_english_announcement_still_cites_a_check_through_the_intent_judge() {
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            // One tool round first: `stop_verify`'s #800 conversational skip returns at once when the
            // run's call log is EMPTY, and the reply-shape half of that skip is itself an English
            // word list — a Spanish announcement with no call would never reach the gate at all.
            .with_script(tool_turn(
                "r1",
                "Read",
                serde_json::json!({ "file_path": "gate.sh" }),
            ))
            .with_script(text_turn(
                "Ahora voy a editar la función y ejecutar las pruebas.",
            ))
            .with_script(text_turn("done — the function is updated and checked")),
    );
    let judge = IntentJudge::new(
        probs(&[
            (AXIS_A_CHECK, 0.95),
            (AXIS_B_CHECK, 0.95),
            (AXIS_C_CHECK, 0.05),
        ]),
        0.95,
        Some(0.95),
    );
    let recorder = Recorder::default();
    let settings = VerificationSettings {
        refusal_evidence: true,
        declared_unmet: false,
        ..gate(true)
    };
    let mut cfg = config(settings);
    // The #605 gate: the axis-(C) reply half is consulted on the headless path only.
    cfg.dispatch.headless = true;
    let executor = Agent::new(Box::new(provider.clone()), cfg)
        .with_tools(
            vec![tool_definition("Read")],
            Box::new(StubToolRunner::returning("stale lock at line 4")),
        )
        .with_verify_judge(Some(judge.clone() as Arc<dyn JudgeTransport>));
    let result = executor
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run terminates");

    assert_eq!(
        observed(&recorder),
        [
            ("C".to_string(), "block".to_string()),
            ("C".to_string(), "confirmed".to_string()),
            ("-".to_string(), "ok".to_string()),
        ],
        "the announced Spanish step is evidence: the (C) block stands and buys the correction turn"
    );
    assert!(
        !observed(&recorder).iter().any(|(_, word)| word == "noop"),
        "the evidence-free waiver must not withdraw an announcement judged by intent: {:?}",
        observed(&recorder)
    );
    assert_eq!(
        result.turns, 3,
        "the tool round, the block turn, and the correction turn the announced-but-unmade work \
         was denied"
    );
    assert_eq!(provider.requests().len(), 3);
    let asked = judge.intent_contexts.lock().unwrap();
    assert_eq!(
        asked.len(),
        1,
        "the intent classifier was asked exactly once, on the one turn axis (C) voted"
    );
    assert_eq!(
        asked[0]["final_message"], "Ahora voy a editar la función y ejecutar las pruebas.",
        "the classifier is handed the reply itself"
    );
    assert_eq!(result.outcome, TurnOutcome::EndTurn);
    witness("WITNESS #604 lang=es intent=0.95 axis=C block=confirmed noop=false turns=3");
}

/// #604: the fail direction of the intent judge — every doubt keeps the OLD conservative value.
///
/// With the classifier silent (`None`) or below the bar, axis (C) keeps `cites_check: false`
/// exactly as before #604, so the `refusal_evidence` waiver withdraws the block as `noop` and the
/// turn ends unverified. A classifier that cannot answer must never INVENT a citation.
#[tokio::test]
async fn a_doubtful_intent_answer_keeps_axis_c_evidence_free() {
    for intent in [None, Some(0.1)] {
        let provider = SharedStub::new(
            StubProvider::new(Quirks::VANILLA)
                // Same reason as the row above: a tool round so the #800 conversational skip cannot
                // answer the turn before the gate sees it.
                .with_script(tool_turn(
                    "r1",
                    "Read",
                    serde_json::json!({ "file_path": "gate.sh" }),
                ))
                .with_script(text_turn(
                    "Ahora voy a editar la función y ejecutar las pruebas.",
                ))
                .with_script(text_turn("a second reply that must never be requested")),
        );
        let judge = IntentJudge::new(
            probs(&[
                (AXIS_A_CHECK, 0.95),
                (AXIS_B_CHECK, 0.95),
                (AXIS_C_CHECK, 0.05),
            ]),
            0.95,
            intent,
        );
        let recorder = Recorder::default();
        let settings = VerificationSettings {
            refusal_evidence: true,
            declared_unmet: false,
            ..gate(true)
        };
        let mut cfg = config(settings);
        cfg.dispatch.headless = true;
        let executor = Agent::new(Box::new(provider), cfg)
            .with_tools(
                vec![tool_definition("Read")],
                Box::new(StubToolRunner::returning("stale lock at line 4")),
            )
            .with_verify_judge(Some(judge.clone() as Arc<dyn JudgeTransport>));
        let result = executor
            .run_with(vec![user(REQUEST)], Some(&recorder))
            .await
            .expect("the run terminates");

        assert_eq!(
            observed(&recorder),
            [
                ("C".to_string(), "block".to_string()),
                ("C".to_string(), "noop".to_string()),
            ],
            "intent={intent:?}: a silent or unconfident classifier leaves the block evidence-free"
        );
        assert_eq!(
            result.turns, 2,
            "the tool round and the block turn — no correction turn on a doubtful answer"
        );
        assert!(!result.verified, "a withdrawn block is never a pass");
        let reason = result
            .verified_reason
            .as_deref()
            .expect("a withdrawn block still says why the turn is unverified");
        assert!(
            reason.contains(jack_core::verify::EVIDENCE_WAIVED_MARKER),
            "the reason carries its own marker ({reason})"
        );
    }
    witness("WITNESS #604 intent=doubt axis=C block=noop verified=false turns=2");
}
