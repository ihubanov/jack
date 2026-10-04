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
}
