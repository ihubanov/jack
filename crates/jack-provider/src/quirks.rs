//! Per-adapter behavioral deviations ([`Quirks`]).
//!
//! Jack's whole reason for existing includes treating known gateway bugs as *supported
//! adapters* rather than hacks (plan §1, §3). A [`Quirks`] descriptor is how an adapter
//! tells the core which deviations it must compensate for; the default is the vanilla
//! Claude wire, with every flag `false`.

use serde::{Deserialize, Serialize};

/// How a provider adapter deviates from vanilla behavior.
///
/// The core reads this and compensates at the call site. `Default` (and
/// [`Quirks::VANILLA`]) mean "no deviations" — the ordinary case.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quirks {
    /// The streaming path may omit tool-call blocks that a byte-identical
    /// non-streaming request returns (observed on vLLM; worst for tools whose
    /// arguments are an empty `{}`). When set, the core must be able to retry a tool
    /// turn on the non-streaming path (`Request::stream = false`) to recover the call.
    pub no_stream_toolcalls: bool,

    /// The model may narrate a tool action and then stop without emitting the call.
    /// When set, the core's stop gate must detect the narrated-but-uncalled case
    /// directly, instead of spending a second model call to recover.
    pub narrates_instead_of_calling: bool,
}

impl Quirks {
    /// The vanilla Claude wire: no deviations.
    pub const VANILLA: Quirks = Quirks {
        no_stream_toolcalls: false,
        narrates_instead_of_calling: false,
    };

    /// Choose how to carry out a turn given the caller's intent and this adapter's quirks.
    ///
    /// The core always *wants* to stream, but when the adapter is known to drop tool calls
    /// on the streaming path ([`Quirks::no_stream_toolcalls`]) and the turn advertises
    /// tools, the plan forces the non-streaming path so the call is not lost. That
    /// compensation lives here, as a pure decision over the descriptor — the adapter still
    /// owns *how* each path is spoken on the wire.
    pub fn stream_plan(&self, stream_requested: bool, has_tools: bool) -> StreamPlan {
        if stream_requested && !(self.no_stream_toolcalls && has_tools) {
            StreamPlan::Stream
        } else {
            StreamPlan::NonStream
        }
    }
}

/// How a turn should be carried out, after consulting [`Quirks`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamPlan {
    /// Use the streaming path.
    Stream,
    /// Use the non-streaming path — either the caller asked for it, or the adapter's
    /// quirks make streaming unsafe for this turn.
    NonStream,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vanilla_streams_whenever_requested() {
        assert_eq!(Quirks::VANILLA.stream_plan(true, true), StreamPlan::Stream);
        assert_eq!(Quirks::VANILLA.stream_plan(true, false), StreamPlan::Stream);
    }

    #[test]
    fn no_stream_quirk_forces_non_stream_for_tool_turns() {
        let quirk = Quirks {
            no_stream_toolcalls: true,
            narrates_instead_of_calling: false,
        };
        // A tool turn avoids streaming — the declared escape from a dropped streamed call.
        assert_eq!(quirk.stream_plan(true, true), StreamPlan::NonStream);
        // Without tools there is no call to drop, so streaming stays the default.
        assert_eq!(quirk.stream_plan(true, false), StreamPlan::Stream);
    }

    #[test]
    fn caller_opt_out_forces_non_stream() {
        // The `--no-stream` escape hatch: the caller, not the descriptor, asks for it.
        assert_eq!(
            Quirks::VANILLA.stream_plan(false, true),
            StreamPlan::NonStream
        );
        assert_eq!(
            Quirks::VANILLA.stream_plan(false, false),
            StreamPlan::NonStream
        );
    }
}
