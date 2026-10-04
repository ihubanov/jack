//! Why the agent loop stopped, and the stop-gates that decide it.
//!
//! Stop conditions are the core's own concern (plan §5): the loop checks them between
//! turns rather than asking the model again. The two named gates below are the §3
//! landmines made explicit:
//!
//! - a **streamed tool call that never arrived** (the vLLM `no_stream_toolcalls` shape),
//! - **narrate-and-stop** — the model describes a tool action and ends the turn without
//!   emitting the call. It is caught *here*, as a stop-gate, not by spending a second
//!   model call to recover it.

/// Why the agent loop stopped after a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnOutcome {
    /// The assistant finished its answer without requesting a tool.
    EndTurn,
    /// The configured maximum turn count was reached.
    MaxTurns,
    /// A stop-gate fired: the turn carried a signal the loop must not paper over, named
    /// by the [`StopCondition`].
    StopCondition(StopCondition),
    /// The turn was aborted (user interrupt or cancellation).
    Aborted,
}

/// A named stop-gate condition the loop halts on (plan §3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopCondition {
    /// A streamed turn reported a tool-use stop but carried no tool call. The wire dropped
    /// the call (the vLLM `no_stream_toolcalls` failure mode, seen as `end_turn`/text with
    /// no `tool_use`). The loop stops and surfaces it rather than ending as if the turn
    /// were complete, or blindly retrying.
    StreamedToolCallLost,
    /// The model narrated a tool action and ended the turn without emitting the call
    /// (narrate-and-stop). Detected directly so the loop can stop instead of issuing a
    /// second model call to recover.
    NarratedToolCall,
}
