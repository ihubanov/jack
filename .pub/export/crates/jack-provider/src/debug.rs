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
//! ## First-wins and never fatal
//!
//! Installation is **first-wins**: [`install`] never panics and never swaps the sink — a second
//! call is a no-op that returns `false`. A sink **write failure is swallowed**: propagating it
//! would let a debug log red a turn, which must never be possible. Debug output is a diagnostic,
//! never a precondition.
//!
//! ## Flush per record
//!
//! Each [`log`] call is one complete line, flushed to the file before the call returns (the
//! jack-cli sink opens, writes and closes per record — no buffered writer). `--debug` exists
//! because nothing was logged; a buffer would reproduce that bug for every line still in memory.
//!
//! ## Secrets
//!
//! Callers log **status codes and attempt counts, never request headers or credentials**. The
//! `Authorization` header value must never reach this seam: the sink writes straight to a file that
//! the operator (and any log shipper) can read.
//!
//! #680 adds one carve-out, and it is a narrow one: the `tool-call` line carries the run `Bash`
//! command so an operator can tell a build from a training run from a download. That text is
//! truncated and redacted by `jack_core::redact::redact_for_log` before it reaches this seam —
//! credential assignments, `Authorization` values and credentialed URLs are masked there, so the
//! promise above still holds at THIS boundary: what arrives is already scrubbed. No other tool's
//! input is logged.
//!
//! ## Why process-wide
//!
//! The debug file is fixed per process (`<home>/debug/jack-<pid>.txt`), and the layers that emit
//! into it — the live transport's request thread, the agent loop, possibly several agents at once —
//! do not share an owner. A process-wide registry matches that scope and keeps the sink out of
//! [`crate::Provider`] and the agent configuration, so no adapter or caller has to thread it
//! through. Installation is once, at startup, before any turn runs.

use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

/// A sink for Jack's `[DEBUG]` lines ([`log`]).
///
/// Implementations run on whichever thread emitted the line (the live transport logs from its own
/// request thread, and background sub-agents may log concurrently), so they must be `Send + Sync`.
/// A sink must never panic and must never propagate a write failure into the turn: a debug line
/// that cannot be written is dropped. A sink should write each message as one complete, flushed
/// record — see the module note on flush-per-record.
pub trait DebugSink: Send + Sync {
    /// Append one diagnostic message. The sink owns the line prefix (timestamp + level) and the
    /// per-record flush; it must not panic and must swallow its own I/O errors.
    fn log(&self, message: &str);

    /// The destination this sink appends to, when it has a named one (#473).
    ///
    /// The turn-start witness names it so a log that stops being written can be told apart from a
    /// sink that was never installed, or one writing somewhere else. Defaults to `None` for sinks
    /// that are not a file (test recorders, in-memory capture).
    fn target(&self) -> Option<&Path> {
        None
    }
}

static SINK: OnceLock<Arc<dyn DebugSink>> = OnceLock::new();

/// The **first** write failure the installed sink reported (#473), held so a live renderer can
/// say the debug log has stopped writing instead of leaving a silent file behind.
///
/// The sink still swallows its I/O error — a diagnostic must never fail a turn — but silence is
/// not a diagnosis: with the sink's old contract an ENOSPC/EACCES/ENOENT made `--debug` go quiet
/// for the rest of the session, indistinguishable from a hung turn. Only the first failure is
/// kept (a full disk would otherwise repeat once per line) and taking it clears the latch, so a
/// driver reports it once.
static FAILURE: Mutex<Option<String>> = Mutex::new(None);

/// Latch `error` unless a failure is already held. Returns whether this call latched it.
fn latch_first(slot: &Mutex<Option<String>>, error: String) -> bool {
    let mut held = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if held.is_none() {
        *held = Some(error);
        true
    } else {
        false
    }
}

/// Record a sink write failure, keeping only the first one this process saw (#473).
///
/// Returns `true` when this call latched the failure (the first), so a sink can also write its
/// one-time breadcrumb beside the log. Never fails or blocks the caller.
pub fn note_write_failure(error: impl Into<String>) -> bool {
    latch_first(&FAILURE, error.into())
}

/// Take the latched sink write failure, if the debug log has stopped writing (#473).
///
/// `None` when every write has succeeded (or when a previous call already took the first
/// failure). A renderer calls this at a turn boundary and shows the reason once.
#[must_use]
pub fn take_write_failure() -> Option<String> {
    FAILURE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
}

/// Install the process-wide debug sink.
///
/// **First-wins and never fatal:** the first installation wins — the debug destination is fixed
/// once per process — and a second call is a no-op that returns `false`; it never panics and never
/// replaces the installed sink. Returns `true` when this call installed the sink.
pub fn install(sink: Arc<dyn DebugSink>) -> bool {
    SINK.set(sink).is_ok()
}

/// The installed sink's destination, or `None` when debug mode is off (or the sink is not a file).
///
/// This is the `sink=` half of the turn-start witness (#473): with the path printed at every turn
/// start, a log that has gone silent can be read as "the next turn never started" versus "the turn
/// started and its sink now points somewhere else" without guessing.
#[must_use]
pub fn target() -> Option<String> {
    SINK.get()
        .and_then(|sink| sink.target())
        .map(|path| path.display().to_string())
}

/// Whether a debug sink is installed — i.e. whether [`log`] would write anything.
///
/// Callers that must PAY for a diagnostic (an extra network call, a probe) check this first: a
/// line nobody can see is not worth the work that produces it.
#[must_use]
pub fn enabled() -> bool {
    SINK.get().is_some()
}

/// Write one diagnostic line to the installed sink, or do nothing when debug mode is off.
///
/// Never fails the caller: no sink means a no-op, and the installed sink owns swallowing its own
/// write errors. Calling this from any thread is safe.
pub fn log(message: &str) {
    if let Some(sink) = SINK.get() {
        sink.log(message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Recorder(Mutex<Vec<String>>);

    impl DebugSink for Recorder {
        fn log(&self, message: &str) {
            self.0.lock().unwrap().push(message.to_string());
        }
    }

    #[test]
    fn a_write_failure_is_latched_once_and_only_the_first_is_kept() {
        // #473: a sink that stops writing must be able to say WHY, once. The second failure does
        // not replace the first — otherwise a full disk would overwrite the cause on every line.
        let slot = Mutex::new(None);
        assert!(latch_first(
            &slot,
            "first: No space left on device".to_string()
        ));
        assert!(!latch_first(&slot, "second: ignored".to_string()));
        assert_eq!(
            slot.lock().unwrap().as_deref(),
            Some("first: No space left on device")
        );
    }

    #[test]
    fn first_install_wins_and_a_second_never_swaps_the_sink() {
        // #292, binding: installation is first-wins and never fatal — a second call is refused,
        // returns `false`, and leaves the installed sink in place.
        let first = Arc::new(Recorder::default());
        assert!(install(first.clone()), "the first install wins");

        let second = Arc::new(Recorder::default());
        assert!(
            !install(second.clone()),
            "a second install is refused, not swapped"
        );

        log("after install");
        assert_eq!(
            first.0.lock().unwrap().clone(),
            vec!["after install".to_string()],
            "the first sink receives the line"
        );
        assert!(
            second.0.lock().unwrap().is_empty(),
            "the refused sink was never installed"
        );
    }
}
