//! The process-wide debug-log seam (#292).
//!
//! `--debug` / `--debug-file` resolve a debug **file** in jack-cli, but the lines that matter for a
//! failed turn are emitted below the CLI: the HTTP status is known only to the live transport, and
//! the retry ladder and the terminal failure only to the agent loop. This module is the narrow seam
//! between them — jack-cli installs a sink once at startup ([`install`]), and any layer below it
//! calls [`log`].
//!
//! With no sink installed (the absent case — the run is not in debug mode) every [`log`] call is a
//! no-op, so a normal run performs no debug I/O.
//!
//! ## Secrets
//!
//! Callers log **status codes and attempt counts, never request headers or credentials**. The
//! `Authorization` header value must never reach this seam: the sink writes straight to a file that
//! the operator (and any log shipper) can read.
//!
//! ## Why process-wide
//!
//! The debug file is fixed per process (`<home>/debug/jack-<pid>.txt`), and the layers that emit
//! into it — the live transport's request thread, the agent loop, possibly several agents at once —
//! do not share an owner. A process-wide registry matches that scope and keeps the sink out of
//! [`crate::Provider`] and the agent configuration, so no adapter or caller has to thread it
//! through. Installation is once, at startup, before any turn runs.

use std::sync::{Arc, OnceLock};

/// A sink for Jack's `[DEBUG]` lines ([`log`]).
///
/// Implementations run on whichever thread emitted the line (the live transport logs from its own
/// request thread, and background sub-agents may log concurrently), so they must be `Send + Sync`.
/// A sink must never panic or block the turn: a debug write that fails is dropped.
pub trait DebugSink: Send + Sync {
    /// Append one diagnostic message. The sink owns the line prefix (timestamp + level).
    fn log(&self, message: &str);
}

static SINK: OnceLock<Arc<dyn DebugSink>> = OnceLock::new();

/// Install the process-wide debug sink. The first installation wins — the debug destination is
/// fixed once per process — and `false` is returned if one was already installed.
pub fn install(sink: Arc<dyn DebugSink>) -> bool {
    SINK.set(sink).is_ok()
}

/// Write one diagnostic line to the installed sink, or do nothing when debug mode is off.
pub fn log(message: &str) {
    if let Some(sink) = SINK.get() {
        sink.log(message);
    }
}
