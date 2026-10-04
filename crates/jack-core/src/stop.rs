//! Why the agent loop stopped.
//!
//! Stop conditions are the core's own concern (plan §5): the loop checks them between
//! turns rather than asking the model again. The "narrate-and-stop" landmine (plan §3)
//! is handled here as a stop-gate, not as an extra model call.

/// Why the agent loop stopped after a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnOutcome {
    /// The model ended its turn without requesting a tool; there is nothing left to do.
    EndTurn,
    /// The model requested tool calls; the loop continues with their results.
    ToolCall,
    /// The configured maximum turn count was reached.
    MaxTurns,
    /// An external stop condition fired, identified by name (e.g. the beast stop-gate).
    StopCondition(String),
    /// The turn was aborted (user interrupt or cancellation).
    Aborted,
}
