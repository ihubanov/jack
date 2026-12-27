//! #303 S1 acceptance, driven through the **real** agent loop.
//!
//! The in-crate loop tests cover the refusal reason, the fail-open notice, and the directive's
//! stand-down with a canned tool runner. What they cannot show is that the permitted hand-off is a
//! **real** one: here the `Agent` tool call runs the real `AgentToolRunner`, spawns a real child,
//! and the child is asserted at the task-registry seam — the harness's own record that a spawn
//! happened — never on the directive string (plan note 15346 §B, S1).

use std::sync::Mutex;

use jack_core::testing::{SharedStub, StubProvider};
use jack_core::{
    agent_tool_definition, Agent, AgentConfig, AgentToolRunner, DispatchMode, DispatchSettings,
    SubagentRunner, SubagentSpec, TaskRegistry, TaskStatus, TurnObserver,
};
use jack_provider::{
    ContentBlock, Event, Message, Origin, Quirks, Role, StopReason, ToolDefinition,
};
use serde_json::Value;

const REQUEST: &str = "the release bundle gate rejects our archive every time; work out why";

/// A witness line on fd 2 (libtest captures the print macros for a passing test).
fn witness(line: &str) {
    use std::io::Write as _;
    use std::os::unix::io::FromRawFd as _;
    let mut fd2 = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(2) });
    let _ = fd2.write_all(format!("{line}\n").as_bytes());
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

fn tool_turn(id: &str, name: &str, input: serde_json::Value) -> Vec<Event> {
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

/// The enforced settings: directive `always`, **gate on** (the architect's ruling for the trial).
fn enforced() -> DispatchSettings {
    DispatchSettings {
        mode: DispatchMode::Always,
        gate: true,
        ..Default::default()
    }
}

#[derive(Default)]
struct Recorder {
    decisions: Mutex<Vec<(bool, bool, String)>>,
    /// Every `Agent` call's assembled input — the roster row #390 grades on.
    agent_calls: Mutex<Vec<Value>>,
}

impl TurnObserver for Recorder {
    fn text_delta(&self, _text: &str) {}
    fn text_done(&self) {}
    fn tool_call(&self, _call_id: &str, name: &str, input: &Value) {
        if name == "Agent" {
            self.agent_calls.lock().unwrap().push(input.clone());
        }
    }
    fn tool_result(
        &self,
        _call_id: &str,
        _content: &Value,
        _outcome: Option<&Value>,
        _is_error: bool,
    ) {
    }

    fn dispatch_decision(
        &self,
        _mode: &str,
        armed: bool,
        gate: bool,
        _score: Option<f64>,
        reason: &str,
    ) {
        self.decisions
            .lock()
            .unwrap()
            .push((armed, gate, reason.to_string()));
    }
}

/// Whether this request carries the auto-dispatch directive. The base system prompt is present on
/// every request, so the directive block — not `system.is_none()` — is the witness.
fn armed(system: &Option<String>) -> bool {
    system
        .as_deref()
        .is_some_and(|text| text.contains("# Auto-dispatch armed"))
}

fn tool_result(message: &Message) -> (&str, bool) {
    match &message.content[0] {
        ContentBlock::ToolResult {
            content, is_error, ..
        } => (
            content
                .as_str()
                .unwrap_or_else(|| panic!("expected a plain-text tool result, got {content}")),
            *is_error,
        ),
        other => panic!("expected a tool_result, got {other:?}"),
    }
}

#[tokio::test]
async fn a_refused_edit_then_a_real_delegation_lands_a_child_in_the_registry() {
    let child_brief = "trace the archive gate and report how you verified the cause";
    // turn 1: an Edit (must be refused — it changes the tree) · turn 2: the delegation
    // turn 3: the wrap-up · turn 4: the next (unarmed) turn, to show the one-shot directive
    // does not leak. #383(a) leaves reads open, so the refused call must be real work.
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "r1",
                "Edit",
                serde_json::json!({
                    "file_path": "/tmp/ops/release-gate.sh",
                    "old_string": "set -e",
                    "new_string": "set -eu",
                }),
            ))
            .with_script(tool_turn(
                "a1",
                "Agent",
                serde_json::json!({
                    "description": "find why the release gate rejects the archive",
                    "prompt": child_brief,
                    // #390: the read-only brief must name the specialist; a generic call would be
                    // refused on the way in (asserted by the retarget test below).
                    "subagent_type": "Explore",
                }),
            ))
            .with_script(text_turn("handed off"))
            .with_script(text_turn("next turn done")),
    );

    let factory = move |_spec: &SubagentSpec| {
        Agent::new(
            Box::new(
                StubProvider::new(Quirks::VANILLA)
                    .with_script(text_turn("the archive carries a stale lock file")),
            ),
            AgentConfig::default(),
        )
    };
    let tasks = TaskRegistry::shared();
    let runner =
        AgentToolRunner::only(SubagentRunner::new(factory).with_task_registry(tasks.clone()));

    let recorder = Recorder::default();
    let agent = Agent::new(
        Box::new(provider.clone()),
        AgentConfig {
            dispatch: enforced(),
            ..Default::default()
        },
    )
    .with_tools(
        vec![
            tool_definition("Read"),
            tool_definition("Edit"),
            agent_tool_definition(),
        ],
        Box::new(runner),
    )
    .with_task_registry(tasks.clone());

    let result = agent
        .run_with(vec![user(REQUEST)], Some(&recorder))
        .await
        .expect("the turn completes");

    assert_eq!(result.outcome, jack_core::TurnOutcome::EndTurn);

    // 1. The Read is refused, by the harness, in its own words — and it is an error result.
    let (refusal, refused) = tool_result(&result.messages[2]);
    assert!(refused, "the Read must not execute: {refusal}");
    assert!(
        refusal.contains("auto-dispatch is armed"),
        "refusal must carry the harness's own reason, got: {refusal}"
    );
    assert!(
        refusal.contains("(1 of 3)"),
        "refusal must name the refusal count, got: {refusal}"
    );

    // 2. The delegation is not refused: it returns the child's report.
    let (report, errored) = tool_result(&result.messages[4]);
    assert!(!errored, "the delegation must be allowed, got: {report}");
    assert!(
        report.contains("stale lock file"),
        "the lead must receive the child's report, got: {report}"
    );

    // 3. A REAL child exists: the lead's registry has one entry, with a non-empty brief.
    let recorded = tasks.snapshot();
    assert_eq!(recorded.len(), 1, "one spawn, one registry entry");
    assert_eq!(recorded[0].brief, child_brief);
    assert!(
        !recorded[0].brief.trim().is_empty(),
        "the registry brief must not be empty"
    );
    assert_eq!(recorded[0].status, TaskStatus::Completed);

    // 4. The directive was in the request while armed, and gone once the hand-off stood it down.
    //    The base system prompt persists either way, so the witness is the directive BLOCK.
    let requests = provider.requests();
    assert_eq!(requests.len(), 3, "Read round, delegation round, wrap-up");
    let system = |index: usize| requests[index].system.as_deref().unwrap_or_default();
    assert!(
        armed(&requests[0].system),
        "the armed turn carries the directive on its first model call"
    );
    assert!(
        system(0).to_ascii_lowercase().contains("hand it off"),
        "the directive must name the hand-off, got: {}",
        system(0)
    );
    assert!(
        armed(&requests[1].system),
        "a refusal does not disarm the turn: {}",
        system(1)
    );
    assert!(
        !armed(&requests[2].system),
        "a hand-off stands the directive down permanently"
    );

    // 5. The next turn does not inherit the directive: arming is re-decided at every turn start.
    agent
        .run_with(vec![user("ok")], Some(&recorder))
        .await
        .expect("the next turn completes");
    let requests = provider.requests();
    assert_eq!(requests.len(), 4, "one more model call for the second turn");
    assert!(
        !armed(&requests[3].system),
        "a one-shot directive must not leak into the next turn"
    );
    let decisions = recorder.decisions.lock().unwrap().clone();
    assert_eq!(
        decisions,
        [
            (true, true, "always".to_string()),
            (false, true, "ack".to_string())
        ],
        "turn 1 armed with the resolved gate; the ack turn did not arm"
    );
}

/// #390 witness: on a scripted **exploration-shaped** turn with the gate resolved ON, the
/// observer sees an `Agent` row whose `subagent_type` is `Explore`, and the turn-start row says
/// `gate=true`. The request text and the brief are both read-only, so the classifier must pick
/// Explore rather than the model's measured `general-purpose`.
#[tokio::test]
async fn an_exploration_turn_dispatches_the_explore_specialist_with_the_gate_on() {
    let brief = "find where the archive gate rejects the bundle and report the paths";
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "a1",
                "Agent",
                serde_json::json!({
                    "description": "locate the archive gate",
                    "prompt": brief,
                    "subagent_type": "Explore",
                }),
            ))
            .with_script(text_turn("handed off")),
    );

    let factory = move |_spec: &SubagentSpec| {
        Agent::new(
            Box::new(
                StubProvider::new(Quirks::VANILLA).with_script(text_turn("the gate is at g/…:41")),
            ),
            AgentConfig::default(),
        )
    };
    let tasks = TaskRegistry::shared();
    let runner =
        AgentToolRunner::only(SubagentRunner::new(factory).with_task_registry(tasks.clone()));
    let recorder = Recorder::default();
    let agent = Agent::new(
        Box::new(provider.clone()),
        AgentConfig {
            dispatch: enforced(),
            ..Default::default()
        },
    )
    .with_tools(vec![agent_tool_definition()], Box::new(runner))
    .with_task_registry(tasks.clone());

    let request = "find where the release gate rejects our archive and report the paths";
    let result = agent
        .run_with(vec![user(request)], Some(&recorder))
        .await
        .expect("the turn completes");
    assert_eq!(result.outcome, jack_core::TurnOutcome::EndTurn);

    // The observer ROW: gate resolved true, the turn armed, and the Agent call names Explore.
    let decisions = recorder.decisions.lock().unwrap().clone();
    assert_eq!(
        decisions,
        [(true, true, "always".to_string())],
        "the row carries armed=true and gate=true"
    );
    let calls = recorder.agent_calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "one Agent row");
    assert_eq!(
        calls[0].get("subagent_type").and_then(Value::as_str),
        Some("Explore"),
        "the dispatched specialist is Explore: {:?}",
        calls[0]
    );

    // The directive itself named the type, so this is harness-driven, not brief-driven.
    let requests = provider.requests();
    let system = requests[0].system.as_deref().unwrap_or_default();
    assert!(
        system.contains("subagent_type=\"Explore\""),
        "the armed directive must name Explore, got: {system}"
    );
    assert_eq!(
        tasks.snapshot().len(),
        1,
        "the Explore child really spawned"
    );
    witness("WITNESS #390 arm=explore gate=true subagent_type=Explore reason=always");
}

/// #390 retarget: a generic `Agent` call on a read-only brief is refused ONCE with a corrective
/// naming `Explore` (same counter, same fail-open as the doing-it-here gate); the corrected call
/// then lands a real child.
#[tokio::test]
async fn a_generic_agent_call_on_a_read_only_brief_is_retargeted_to_explore() {
    let brief = "find where the archive gate rejects the bundle and report the paths";
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn(
                "a0",
                "Agent",
                serde_json::json!({
                    "description": "locate the archive gate",
                    "prompt": brief,
                    // generic on purpose: the measured failure was `general-purpose` 4/4
                    "subagent_type": "general-purpose",
                }),
            ))
            .with_script(tool_turn(
                "a1",
                "Agent",
                serde_json::json!({
                    "description": "locate the archive gate",
                    "prompt": brief,
                    "subagent_type": "Explore",
                }),
            ))
            .with_script(text_turn("handed off")),
    );

    let factory = move |_spec: &SubagentSpec| {
        Agent::new(
            Box::new(
                StubProvider::new(Quirks::VANILLA).with_script(text_turn("the gate is at g/…:41")),
            ),
            AgentConfig::default(),
        )
    };
    let tasks = TaskRegistry::shared();
    let runner =
        AgentToolRunner::only(SubagentRunner::new(factory).with_task_registry(tasks.clone()));
    let agent = Agent::new(
        Box::new(provider.clone()),
        AgentConfig {
            dispatch: enforced(),
            ..Default::default()
        },
    )
    .with_tools(vec![agent_tool_definition()], Box::new(runner))
    .with_task_registry(tasks.clone());

    let request = "find where the release gate rejects our archive and report the paths";
    let result = agent
        .run_with(vec![user(request)], None)
        .await
        .expect("the turn completes");

    // 1. The generic call is refused with the corrective, and it is an error result.
    let (refusal, refused) = tool_result(&result.messages[2]);
    assert!(refused, "the generic Agent call must not run: {refusal}");
    assert!(
        refusal.contains("subagent_type=\"Explore\""),
        "the corrective must name Explore: {refusal}"
    );
    assert!(
        refusal.contains("(1 of 3)"),
        "the refusal shares the gate's counter: {refusal}"
    );

    // 2. The corrected call runs and lands a real child.
    let (report, errored) = tool_result(&result.messages[4]);
    assert!(!errored, "the corrected hand-off must be allowed: {report}");
    assert!(report.contains("the gate is at"), "child report: {report}");
    assert_eq!(tasks.snapshot().len(), 1, "one real child spawned");
    witness("WITNESS #390 retarget=refused count=1/3 corrective=Explore then child=spawned");
}
