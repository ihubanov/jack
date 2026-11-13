//! # jack-context — the context-window pipeline (spec §5)
//!
//! Three dependency-light pieces of the pipeline:
//!
//! - [`estimate`] — the **token-estimation fallback** (§15.6), used when the endpoint returns no
//!   `usage` and a token-count probe is unavailable. Pure: it never calls the network, and the
//!   probe it stands in for returns `null` and never throws.
//! - [`thresholds`] — the **token accounting and thresholds** (§5.1): the effective window, the
//!   auto-compaction threshold, the warning/error band, the hard blocking limit, and the
//!   percent-remaining the user sees.
//! - [`budget`] — the **payload budget** (#546,
//!   `docs/spec/core/image-paste-budget.md`): how many decoded bytes of image or pasted text a
//!   single request may carry, and the marker that stands in a payload's place when it is over.
//!   Unlike the two above it is *enforced* — `Read` refuses an over-budget image and the composer's
//!   paste expansion spills an over-budget blob — because a budget nobody applies is not a rule.
//!
//! `estimate` and `thresholds` remain the ruler, not the thing that cuts: compaction itself is a
//! later step, and no [`thresholds`] value is yet wired to a call site.
//!
//! ## Clean-room note
//!
//! Everything here is derived from the harness specification (`docs/AGENTIC_HARNESS_SPEC.md`
//! §5.1, §15.6), not from a running reference. The constants are the spec's own numbers; the
//! bounded behaviour (e.g. the equal warning/error buffers) is reproduced **as specified**, with
//! the quirk named rather than silently "fixed".

#![deny(missing_docs)]

mod budget;
mod estimate;
mod thresholds;

pub use budget::{
    excess_over_budget, parse_budget, payload_budget_from_env, recall_handle, spill_location,
    spill_marker, spill_payload, wire_bytes, PAYLOAD_BUDGET_BYTES, PAYLOAD_BUDGET_ENV,
    PAYLOAD_SPILL_TAG, PAYLOAD_SPILL_TRAILER,
};
pub use estimate::{
    estimate_dense, estimate_text, estimate_tokens, estimate_value, DEFAULT_BYTES_PER_TOKEN,
    DENSE_BYTES_PER_TOKEN, IMAGE_DOC_TOKENS,
};
pub use thresholds::{
    Overrides, Thresholds, AUTO_COMPACT_BUFFER, BLOCKING_BUFFER, ERROR_BUFFER, SUMMARY_RESERVE,
    WARNING_BUFFER,
};
