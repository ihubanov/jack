//! The process-wide **diagnostic-line** seam (#791) — re-exported from [`jack_provider::diag`].
//!
//! The seam was born here, next to the raw `eprintln!`s that #791 was about, and it stays the name
//! core call sites say. But it now LIVES in `jack-provider`, because the other crates that also draw
//! under the renderer — `jack-tools`, `jack-sage`, `jack-dynmem`, `jack-mcp` — cannot depend on
//! this crate, and so could not reach a seam defined here. See [`jack_provider::diag`] for the rule
//! (debug record first, notice when a renderer is attached, stderr only as the headless fallback)
//! and for why the destination is process-wide and first-wins.
//!
//! The one thing this module adds is nothing: a re-export is enough, and two definitions of the same
//! process-wide slot would be two places to disagree.

pub use jack_provider::diag::{emit, install, installed, Sink};
