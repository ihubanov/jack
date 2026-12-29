//! #1078: the `AgentToolRunner` stop gate asks the cell its AGENT asks — never the process cell
//! behind the agent's back.
//!
//! #1078's defect: `agents.rs` refused a spawn from `jack_graph::workers::answer_verdict(false)`, a
//! free read of the PROCESS cell, while the agent's own loop asked `self.hold()`. The two agree
//! only while every agent holds the process cell. As soon as a row gives an agent a cell of its own
//! the gate reads a stranger's press: a neighbour's key refuses a row that stopped nothing, and the
//! row's own stop spawns straight through. Nine `agents.rs` rows went red.
//!
//! [`953_the_process_hold_is_the_default`] pins the same default for the AGENT's field, and this
//! file is its twin on the runner side: 953 proves the agent asks the process cell in the product,
//! this proves the runner asks whatever cell the agent was given.
//!
//! These are INTEGRATION tests, so the library is compiled without `cfg(test)` and the product path
//! is what runs: no `with_hold` and no `on_the_process_hold()` unless a case says so. The file's
//! rows all touch the process cell, so they take a lock against each other.

use std::sync::{Arc, Mutex, MutexGuard};

use jack_core::testing::{SharedStub, StubProvider};
use jack_core::{
    agent_tool_definition, Agent, AgentConfig, AgentToolRunner, SubagentSpawner, SubagentSpec,
    ToolOutput,
};
use jack_provider::{Event, Quirks, StopReason};

/// Serialises this file's rows: each one presses a cell the others can see.
static CELL: Mutex<()> = Mutex::new(());

fn cell() -> MutexGuard<'static, ()> {
    CELL.lock().unwrap_or_else(|e| e.into_inner())
}

/// One `Agent` call, then a wrap-up round — the gate sits on the call, so the spawn happens (or is
/// refused) inside this answer.
fn one_agent_call_then_a_close() -> StubProvider {
    StubProvider::new(Quirks::VANILLA)
        .with_script(vec![
            Event::ToolCallDelta {
                id: "call_a".into(),
                name: Some("Agent".into()),
                arguments_json: serde_json::json!({
                    "description": "look it up",
                    "prompt": "find the thing",
                })
                .to_string(),
            },
            Event::MessageStop {
                stop_reason: StopReason::ToolUse,
            },
        ])
        .with_script(vec![
            Event::TextDelta {
                text: "done".into(),
            },
            Event::MessageStop {
                stop_reason: StopReason::EndTurn,
            },
        ])
}

fn ran() -> ToolOutput {
    ToolOutput {
        content: "spawned".into(),
        blocks: None,
        transcript: None,
        outcome: None,
        refusal: None,
        harness_authored: false,
        floor_refused: false,
        guard_refused: false,
        is_error: false,
    }
}

/// Counts spawns, so "the gate let it through" is an assertion and not an absence.
struct CountingSpawner(Arc<Mutex<u32>>);

#[async_trait::async_trait]
impl SubagentSpawner for CountingSpawner {
    async fn spawn(&self, _spec: SubagentSpec) -> ToolOutput {
        *self.0.lock().expect("spawns") += 1;
        ran()
    }
}

/// An agent advertising the `Agent` tool, wired to a counting runner, with the cell `hold` gives it
/// — `None` being the product default, which is the process-wide cell.
fn agent_on(hold: Option<Arc<jack_graph::workers::PoolHold>>) -> (Agent, Arc<Mutex<u32>>) {
    let spawns = Arc::new(Mutex::new(0));
    let mut agent = Agent::new(
        Box::new(SharedStub::new(one_agent_call_then_a_close())),
        AgentConfig {
            model: "stub-model".into(),
            ..Default::default()
        },
    )
    .with_tools(
        vec![agent_tool_definition()],
        Box::new(AgentToolRunner::only(CountingSpawner(Arc::clone(&spawns)))),
    );
    if let Some(own) = hold {
        agent = agent.with_hold(own);
    }
    (agent, spawns)
}

/// The PRODUCT default, on the runner this time: no cell anywhere, so both sides ask the process
/// cell, and the operator's key — pressed there — refuses the spawn. 953's assertion, one layer out:
/// if the runner quietly held a cell of its own the key would look ignored for a spawn.
// A marker held across the await on purpose: the cell it pins must not see a neighbour's press.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn the_runner_without_a_cell_asks_the_process_cell_the_key_presses() {
    let _cell = cell();
    // No `with_hold`: this is the default, which under `cfg(test)` would have been an own cell.
    let (agent, spawns) = agent_on(None);

    jack_graph::workers::process_hold().stop(1);
    agent.run(vec![]).await.expect("stub turn runs");
    jack_graph::workers::resume_pool();

    assert_eq!(
        *spawns.lock().expect("spawns"),
        0,
        "the key was pressed on the process-wide cell, as the operator's ctrl+k does, and the spawn \
         still went out: a runner built without a cell is not asking that cell. The product default \
         must stay the process cell."
    );
}

/// #1078's own regression: the agent has a cell, a NEIGHBOUR pressed the process cell, and the
/// spawn must go out anyway. Before the fix the gate read the process cell and refused it.
// A marker held across the await on purpose: the neighbour's press is what it holds off.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn a_neighbours_press_on_the_process_cell_does_not_refuse_this_agents_spawn() {
    let _cell = cell();
    let own = Arc::new(jack_graph::workers::PoolHold::new());
    let (agent, spawns) = agent_on(Some(Arc::clone(&own)));

    // Somebody else's key, on the cell this agent does NOT hold — and this agent's own cell free.
    jack_graph::workers::process_hold().stop(1);
    agent.run(vec![]).await.expect("stub turn runs");
    jack_graph::workers::resume_pool();

    assert_eq!(
        *spawns.lock().expect("spawns"),
        1,
        "a press on ANOTHER cell refused this row's spawn: the runner's gate is still reading the \
         process cell while its agent asks its own. Nothing was stopped here, so nothing may be \
         refused."
    );
}

/// The other direction, without which the fix could pass by ignoring the stop entirely: the agent's
/// OWN cell pressed must refuse the spawn.
// A marker held across the await on purpose: the press it makes must not reach a neighbour row.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn a_press_on_the_agents_own_cell_refuses_its_spawn() {
    let _cell = cell();
    let own = Arc::new(jack_graph::workers::PoolHold::new());
    let (agent, spawns) = agent_on(Some(Arc::clone(&own)));

    own.stop(1);
    agent.run(vec![]).await.expect("stub turn runs");

    assert_eq!(
        *spawns.lock().expect("spawns"),
        0,
        "the agent's own cell was pressed and its spawn went out anyway: the gate asks a cell the \
         agent does not hold, so the stop does nothing."
    );
}
