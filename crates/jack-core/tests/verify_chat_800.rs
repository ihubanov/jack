//! #800: a **conversational** turn must not be verified.
//!
//! The supervisor's repro on 0.2.2408: the operator types `hi, just reply ok`, the model replies
//! `ok`, and the verify gate then refuses the turn — `Not verified yet: The assistant replies with
//! "ok". Check it now and show the output.` A conversational acknowledgement asserts nothing a tool
//! could have shown, so the refusal costs a model call to be told to show a command that was never
//! run, and the confused model often answers EMPTY so the `[empty-reply]` nudge fires on top of it.
//! The operator's name for this loop is #787, "eating my youth".
//!
//! The contract is asserted as a **call count**: a pure-chat turn costs exactly one model call. Any
//! second call — a verify steer, an empty-reply retry, or both — is the defect.
//!
//! The turn is driven through the REAL agent loop with the harness the #600 rows use (SharedStub,
//! a scripted deriver, a permissive judge), and the deriver is scripted to hand back the one
//! criterion from the repro with `evidence: None` — the shape that would otherwise be refused as
//! `Unverified::NoEvidence`. So this row covers BOTH halves of the fix at once: the gate does not
//! fire on a conversational turn, and the uncitable criterion could not have blocked it anyway.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use jack_core::testing::{SharedStub, StubProvider, StubToolRunner};
use jack_core::verify::{CriteriaDeriver, DerivedCriterion, TaskStatement, ToolCall};
use jack_core::{
    Agent, AgentConfig, DispatchMode, DispatchSettings, TurnObserver, TurnOutcome,
    VerificationSettings,
};
use jack_dynmem::{Effort, JudgeTransport, YesNoCheck};
use jack_provider::{
    ContentBlock, Event, Message, Origin, Quirks, Role, StopReason, ToolDefinition,
};
use serde_json::Value;

/// The operator's own repro, verbatim.
const REQUEST: &str = "hi, just reply ok";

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

/// A judge that passes every axis. These rows are about the gate's SKIP, which is reached before
/// the judge, so no probability here may be what concludes the turn.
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

/// The repro's criterion: the deriver's own words, and **no** citation — `evidence: None`.
struct ReplyCriterionDeriver;

impl CriteriaDeriver for ReplyCriterionDeriver {
    fn derive(
        &self,
        _request: &str,
        _task: &TaskStatement,
        _calls: &[ToolCall],
    ) -> Option<Vec<DerivedCriterion>> {
        Some(vec![DerivedCriterion::citing(
            "The assistant replies with ok",
            None,
        )])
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

impl Recorder {
    /// The gate's `block` reasons — a non-empty answer is a turn that was verified.
    fn blocks(&self) -> Vec<String> {
        self.verdicts
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, decision, _)| decision == "block")
            .map(|(_, _, reason)| reason.clone())
            .collect()
    }
}

/// The done-check armed (it is the arm that would consult the deriver), everything else shipped.
fn settings() -> VerificationSettings {
    VerificationSettings {
        gate: true,
        done_check: true,
        ..Default::default()
    }
}

fn agent(provider: SharedStub) -> Agent {
    Agent::new(
        Box::new(provider),
        AgentConfig {
            verify: settings(),
            // These rows are about the gate, not §11.5: a tool call must execute here, not be
            // dispatched away.
            dispatch: DispatchSettings {
                mode: DispatchMode::Off,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .with_tools(
        vec![ToolDefinition {
            name: "Bash".into(),
            description: "the Bash tool".into(),
            input_schema: serde_json::json!({ "type": "object" }),
        }],
        Box::new(StubToolRunner::returning("ok")),
    )
    .with_verify_judge(Some(Arc::new(PermissiveJudge) as Arc<dyn JudgeTransport>))
    .with_criteria_deriver(Some(
        Arc::new(ReplyCriterionDeriver) as Arc<dyn CriteriaDeriver>
    ))
}

#[tokio::test]
async fn a_plain_chat_turn_costs_exactly_one_model_call() {
    // THE CONTRACT. `hi, just reply ok` / `ok` is the operator's repro: nothing was called and the
    // reply claims nothing about the world, so there is nothing to verify. The turn ends on the
    // first request with no steer and no empty-reply retry.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(text_turn("ok"))
            // Never requested unless the fix regresses — and if it does, a stray reply means the
            // row fails on the COUNT rather than panicking inside the stub.
            .with_script(text_turn("ok")),
    );
    let recorder = Recorder::default();
    let result = agent(provider.clone())
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    assert_eq!(
        result.turns, 1,
        "a conversational turn is one turn: outcome {:?}, reason {:?}",
        result.outcome, result.verified_reason
    );
    assert_eq!(
        provider.requests().len(),
        1,
        "a pure-chat turn costs EXACTLY one model call — no verify steer, no empty-reply retry"
    );
    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "the chat turn concludes normally"
    );
    assert!(
        recorder.blocks().is_empty(),
        "the gate never refused it: {:?}",
        recorder.blocks()
    );
    assert!(
        meta_feedback(&result.messages).is_empty(),
        "no meta turn was injected, so no steer and no empty-reply nudge: {:?}",
        meta_feedback(&result.messages)
    );
}

#[tokio::test]
async fn a_chat_turn_that_claims_work_is_still_verified() {
    // The other direction, so the skip cannot become "never gate anything": the same empty log, but
    // the reply claims something about the world ("the bug is fixed and the tests pass"). It must
    // still be looked at. This judge passes, so the turn ends — the assertion is that the gate did
    // not SKIP it.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(text_turn("Fixed the parser bug and the tests pass.")),
    );
    let recorder = Recorder::default();
    let result = agent(provider.clone())
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the run completes");

    let verdicts = recorder.verdicts.lock().unwrap().clone();
    let skipped = verdicts
        .iter()
        .any(|(_, decision, reason)| decision == "skipped" && reason.contains("conversational"));
    assert!(
        !skipped,
        "a reply claiming work must not be skipped as conversational: {verdicts:?}"
    );
    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "the passing judge concludes it: {:?}",
        result.verified_reason
    );
    assert_eq!(provider.requests().len(), 1, "the judge passed first time");
}
