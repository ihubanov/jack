//! #442 acceptance: the empty-reply silence bound must not end a turn while the refusal budget
//! it names is still unspent.
//!
//! The debug log that proved this defect (issue #442, 2026-12-16) showed:
//!
//! * `done-check: … round=block unverified=3`, `stop-gate-refusal: axis=A refusal=3 of=5` — the
//!   refusal budget was NOT spent (3 of 5).
//! * rounds 12-14: transport-empty replies (`empty-turn … action=escape-empty retries=3/3
//!   escape=3/3`).
//! * line 471 (18:25:38.100Z): `empty-turn round=15 … action=end-verify-steer refusals=3 of=5
//!   empty_refusals=6 of=3`, then `done-check: task=… cannot-verify unverified: 3 acceptance
//!   criteria were still not proved…`.
//!
//! The turn ended on the EMPTY-REPLY silence bound (`EMPTY_REPLY_SILENCES`, 3) inside the
//! verify-gate arm while the refusal budget still had 2 of 5 left, and the footer then blamed
//! "the refusal budget".
//!
//! The fix makes the silence bound require `refusals >= budget`: while the refusal budget is
//! unspent an empty reply falls through to the gate (which refuses and steers again, advancing
//! `refusals`), and the silence bound ends the turn only once the refusal budget it names is
//! actually spent.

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

/// The refusal budget the log was configured with (`refusals=3 of=5`).
const BUDGET: u32 = 5;

const ASK: &str = "add the refusal-budget regression test and open the PR";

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

/// A turn that came back with NOTHING — the shape a model answers a steer it cannot satisfy with.
fn empty_turn() -> Vec<Event> {
    vec![Event::MessageStop {
        stop_reason: StopReason::EndTurn,
    }]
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

/// A judge that passes every axis, so the refusal is the done-check's and not a probability.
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

/// A deriver whose goal NAMES the request it was shown and cites nothing — so the goal can never
/// be proved from the log and the gate always has something to refuse.
#[derive(Default)]
struct NamingDeriver {
    seen: Mutex<Vec<String>>,
}

impl NamingDeriver {
    fn asked(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

impl CriteriaDeriver for NamingDeriver {
    fn derive(
        &self,
        request: &str,
        _task: &TaskStatement,
        _calls: &[ToolCall],
    ) -> Option<Vec<DerivedCriterion>> {
        self.seen.lock().unwrap().push(request.to_string());
        Some(vec![DerivedCriterion::citing(
            format!("a result for: {request}"),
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

fn blocks(recorder: &Recorder) -> Vec<String> {
    recorder
        .verdicts
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, decision, _)| decision == "block")
        .map(|(_, _, reason)| reason.clone())
        .collect()
}

fn settings() -> VerificationSettings {
    VerificationSettings {
        gate: true,
        confirm: true,
        done_check: true,
        max_refusals: BUDGET,
        stop_gate_relay: false,
        goal_kinds: false,
        refusal_evidence: false,
        skip_verified: false,
        pregate_tools: Vec::new(),
        maintenance_paths: Vec::new(),
        ci_waiting: false,
        waiting_end: false,
        waiting_headless: false,
        declared_unmet: false,
    }
}

fn agent(provider: SharedStub, deriver: Arc<NamingDeriver>) -> Agent {
    let config = AgentConfig {
        verify: settings(),
        dispatch: DispatchSettings {
            mode: DispatchMode::Off,
            ..Default::default()
        },
        ..Default::default()
    };
    Agent::new(Box::new(provider), config)
        .with_tools(
            vec![tool_definition("Bash")],
            Box::new(StubToolRunner::returning("ok")),
        )
        .with_verify_judge(Some(Arc::new(PermissiveJudge) as Arc<dyn JudgeTransport>))
        .with_criteria_deriver(Some(deriver as Arc<dyn CriteriaDeriver>))
}

/// The reported defect: the run is refused, the model answers the refusal with an empty reply a
/// few times, and the silence bound ends the turn while the refusal budget still has allowance
/// left — the footer then names "the refusal budget" as if it had been spent.
///
/// On the parent commit this ends after three empty replies with `refusals=3 of=5` (3 blocks).
/// With the fix it keeps steering until the refusal budget is actually spent (`refusals=5 of=5`,
/// 5 blocks), and only then ends on the silence bound.
#[tokio::test]
async fn the_silence_bound_does_not_end_a_turn_while_the_refusal_budget_is_unspent() {
    let mut stub = StubProvider::new(Quirks::VANILLA)
        .with_script(tool_turn("c1", "Bash", bash("du -sh /var/tmp")))
        .with_script(text_turn("Done: the test is added and the PR is open."));
    // Enough empty replies for either the parent path (3) or the fixed one (the remaining
    // refusals plus the final empty that trips the spent bound).
    for _ in 0..12 {
        stub = stub.with_script(empty_turn());
    }
    let provider = SharedStub::new(stub);
    let deriver = Arc::new(NamingDeriver::default());
    let recorder = Recorder::default();

    let result = agent(provider.clone(), deriver.clone())
        .run_with(vec![user(ASK)], Some(&recorder))
        .await
        .expect("the run completes");

    assert!(
        !deriver.asked().is_empty(),
        "the done-check derived goals for this claim"
    );

    match &result.outcome {
        TurnOutcome::BudgetExhausted { budget, .. } => {
            assert_eq!(*budget, "refusal budget");
        }
        other => panic!("expected BudgetExhausted(\"refusal budget\"), got {other:?}"),
    }

    let steers = blocks(&recorder);
    assert_eq!(
        steers.len(),
        BUDGET as usize,
        "the turn ended on the silence bound while the refusal budget was unspent: \
         {} of {BUDGET} refusals handed back; steers={steers:?}",
        steers.len()
    );
}
