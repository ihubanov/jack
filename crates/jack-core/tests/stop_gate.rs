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
    verify::{AXIS_A_CHECK, AXIS_B_CHECK, AXIS_C_CHECK, CONFIRM_CHECK},
    Agent, AgentConfig, MemoryCapture, MemoryRecord, MemorySink, ToolOutput, ToolRunner,
    TurnCommit, TurnObserver, TurnOutcome, VerificationSettings,
};
use jack_dynmem::{Effort, JudgeTransport, YesNoCheck};
use jack_provider::{ContentBlock, Event, Message, Quirks, Role, StopReason, ToolDefinition};
use serde_json::Value;

const REQUEST: &str = "fix the failing release gate and tell me whether it is done";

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
}

fn gate(confirm: bool) -> VerificationSettings {
    VerificationSettings {
        gate: true,
        confirm,
        pregate_tools: Vec::new(),
        done_check: false,
        // #647: the shipped refusal budget — one correction turn, then the run stops.
        max_refusals: jack_core::verify::DEFAULT_MAX_REFUSALS,
        // #661 (B): off, so these rows measure §10.2 and not the relay fix.
        stop_gate_relay: false,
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
            .with_script(text_turn("done — fixed it"))
            .with_script(text_turn("done — definitely fixed it"))
            .with_script(text_turn("third reply, never requested")),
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

    // #647: the second refusal finds the run's budget (one, the shipped default) spent, so the run
    // ends `BudgetExhausted` — the task is unfinished — rather than the anonymous prevention.
    assert_eq!(
        result.outcome,
        TurnOutcome::BudgetExhausted,
        "a second confident failure spends the refusal budget"
    );
    assert_eq!(result.turns, 2, "the loop does not ask a third time");
    assert!(!result.verified, "a prevented turn is never verified");
    assert_eq!(provider.requests().len(), 2);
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
            .with_script(text_turn("done — fixed it"))
            .with_script(text_turn("done — still fixed, I think"))
            .with_script(text_turn("done — and again"))
            .with_script(text_turn("checked: the suite passes")),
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
    assert_eq!(refusals_seen.len(), 2, "one steer per correction turn");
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
    assert_eq!(
        result.outcome,
        TurnOutcome::BudgetExhausted,
        "the block after the last allowed refusal finds the budget spent"
    );
    assert_eq!(
        result.turns, 3,
        "two correction turns, then the ending: the fourth script is never requested"
    );
    assert_eq!(provider.requests().len(), 3);
    witness("WITNESS #647 refusal=counted budget=2 outcome=budget-exhausted turns=3");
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
    // It is still a REFUSAL: `verified` is false and the turn is prevented. What changes is that
    // the ending has its own name.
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
    let text = result
        .messages
        .iter()
        .filter(|message| message.is_meta && message.role == Role::User)
        .map(text_of)
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        text.contains("judge_unreachable"),
        "the refusal names the cause, so it is countable on its own: {text}"
    );
    assert!(
        text.contains("JACK_VERIFY_GATE=0"),
        "and keeps the operator's off switch: {text}"
    );
    witness("WITNESS #649-S2 rung=4 outcome=judge-unreachable verified=false");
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
async fn an_unavailable_judge_blocks_once_then_prevents_instead_of_passing() {
    // #445: the judge never answers. The old floor called this a clean `ok` and recorded the turn
    // `verified=true`; the install default now blocks it once and then stops continuation.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(text_turn("done — I fixed the release gate"))
            .with_script(text_turn("done — definitely fixed it"))
            .with_script(text_turn("third reply, never requested")),
    );
    let recorder = Recorder::default();
    let result = Agent::new(Box::new(provider.clone()), config(gate(true)))
        .with_verify_judge(Some(Arc::new(SilentJudge) as Arc<dyn JudgeTransport>))
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run terminates");

    assert_eq!(
        result.outcome,
        TurnOutcome::BudgetExhausted,
        "an unjudgeable turn is refused, never silently passed; the second refusal spends the budget"
    );
    assert_eq!(
        result.turns, 2,
        "one correction turn, then the budget is spent"
    );
    assert!(!result.verified, "a turn no judge saw is never verified");
    assert_eq!(provider.requests().len(), 2);

    // The feedback must NAME the failure and the operator's off switch — not a generic nudge.
    let feedback: Vec<&Message> = result
        .messages
        .iter()
        .filter(|message| message.is_meta && message.role == Role::User)
        .collect();
    assert_eq!(feedback.len(), 1, "one harness feedback turn");
    let text = text_of(feedback[0]);
    assert!(
        text.contains("judge unavailable — cannot verify"),
        "the feedback states the judge never voted: {text}"
    );
    assert!(
        text.contains("JACK_VERIFY_GATE=0"),
        "the feedback names the operator's off switch: {text}"
    );
    assert_eq!(
        observed(&recorder),
        [
            ("U".to_string(), "unavailable".to_string()),
            ("U".to_string(), "unavailable".to_string()),
            ("U".to_string(), "prevented".to_string()),
        ],
        "both attempts trace the non-answer, then the prevention"
    );
    witness("WITNESS #445 judge=unavailable outcome=budget-exhausted turns=2 verified=false");
}

#[tokio::test]
async fn a_gate_on_without_a_judge_is_not_a_silent_pass() {
    // #445: the "unjudged" case the lane logs showed. The gate is on but nothing can judge it, so
    // the turn must not conclude `verified=true` by default.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(text_turn("done — I fixed it"))
            .with_script(text_turn("done — still fixed")),
    );
    let recorder = Recorder::default();
    let result = Agent::new(Box::new(provider.clone()), config(gate(true)))
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run terminates");

    assert_eq!(result.outcome, TurnOutcome::BudgetExhausted);
    assert_eq!(result.turns, 2);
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
    witness("WITNESS #445 judge=unarmed outcome=stop-gate-prevented turns=2 verified=false");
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
    // One tool round (red CI), then the same unchecked "done" twice: block, correction, block.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "b1",
                "Bash",
                serde_json::json!({ "command": "cargo test" }),
            ))
            .with_script(text_turn("Fixes #303 — tests pass"))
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

    // #647: the second refusal spends the run's budget, so the ending says the task is unfinished.
    assert_eq!(
        blocked.outcome,
        TurnOutcome::BudgetExhausted,
        "a second confident failure spends the refusal budget"
    );
    assert!(!blocked.verified, "a refused turn is never verified");
    assert_eq!(
        blocked.turns, 3,
        "one tool round, the claim, and its one correction turn"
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
            .with_script(text_turn("done — fixed it"))
            .with_script(text_turn("done — definitely fixed it")),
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

    assert_eq!(
        result.outcome,
        TurnOutcome::BudgetExhausted,
        "the refusal budget is spent, and the ending NAMES that"
    );
    assert!(!result.verified, "a prevented turn is never verified");

    let facts = tally(&executor);
    assert!(facts.decided());
    assert_eq!(
        facts.refusals(),
        1,
        "exactly one refusal was handed back before the budget ran out"
    );
    // The budget blocks on the SECOND evaluation, which is refused and then prevented rather than
    // handed back: the refusal count and the evaluation count differ by design, and that difference
    // is the budget being spent.
    assert_eq!(facts.evaluations(), 2, "refused once, then blocked again");
    assert_eq!(
        facts
            .verdicts()
            .last()
            .map(|record| (record.axis, record.verdict)),
        Some(("A", "prevented")),
        "the run's LAST decision is reported, not dropped as it was before #659"
    );
    witness("WITNESS #659 ending=refusal-budget evaluations=2 refusals=1 prevented=true");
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
            .with_script(claim()),
    );
    // Armed gate, NO judge transport: the arm the code chain runs for.
    let executor = Agent::new(
        Box::new(provider),
        AgentConfig {
            model: "stub-model".into(),
            verify: VerificationSettings {
                gate: true,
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
    assert_eq!(
        facts.evaluations(),
        2,
        "the gate looked at the claim, then at the correction turn"
    );
    assert_eq!(
        facts.refusals(),
        1,
        "one refusal handed back, naming the judge"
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
            ("U", "prevented")
        ],
        "each evaluation reports the missing authority, then the spent budget prevents the turn"
    );
    assert!(
        !facts.verdicts().iter().any(|record| record.verdict == "ok"),
        "no evaluation of an unjudged turn may read as a pass"
    );
    witness("WITNESS #659 ending=judge-unreachable decided=true refusals=1 last=prevented");
}
