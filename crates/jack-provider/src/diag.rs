//! The process-wide **diagnostic-line** seam (#791).
//!
//! A diagnostic is a line about Jack's own machinery — "the directive call for lesson l1 was
//! abandoned at its 800 ms group ceiling". It is not model text and not a tool result. The
//! question this module answers is *where the line goes*, and the answer must not be stderr,
//! because in an interactive session stderr is not a terminal the renderer knows about: the TUI
//! draws into the alternate screen from its own buffer, and a raw stderr write lands UNDER that
//! picture. The bytes are never repainted (ratatui only touches cells whose buffer value changed),
//! so the operator gets a scrambled status row and needs Ctrl+L.
//!
//! That was #791: `reasoning.rs` wrote the directive-timeout lines with raw `eprintln!`, so every
//! turn that ran lesson directives painted three lines over the composer.
//!
//! ## The rule
//!
//! A diagnostic is **always** written to the debug log, and then either becomes a session notice
//! (the `-!-` row) when a sink is installed, or falls back to stderr. So:
//!
//! * debug mode gets the line on disk whatever the surface — the line is evidence, and the file is
//!   where evidence is collected;
//! * a live TUI turns it into a notice and the frame stays intact;
//! * headless `-p`, a test, an embedder: stderr, exactly as before, because there stderr IS a log.
//!
//! ## Why not reuse [`crate::debug::log`] alone
//!
//! [`crate::debug::log`] is a no-op unless `--debug` installed a sink. Routing here makes the
//! operator see the line in ordinary use; the TUI's notice row is the surface #791 asks for. The
//! debug write still happens, so `--debug` loses nothing.
//!
//! ## Why it lives in `jack-provider` and not `jack-core`
//!
//! The seam was born in `jack-core`, which is where the #791 lines were. But the crates that also
//! draw under the renderer — `jack-tools`, `jack-sage`, `jack-dynmem`, `jack-mcp` — cannot depend
//! on `jack-core` (it owns the workspace and would cycle), so the seam was reachable from exactly
//! one of them and they kept their raw `eprintln!`s. `jack-provider` is a leaf they all already
//! depend on, so the seam is reachable from every layer below the renderer from here on.
//! `jack_core::diag` re-exports this module, so the core call sites say the same thing.
//!
//! ## Shape
//!
//! Process-wide and first-wins, for the same reason [`crate::debug`] and the CLI's `notice_sink`
//! are: the emitters do not share an owner (the reasoning producer runs on a directive thread, the
//! dynmem and scratch layers on the turn thread), so there is no value to thread a sink through.
//! The sink is **synchronous** and answers whether it delivered: a sink whose screen is gone
//! (teardown) answers `false` and the caller falls back to stderr rather than dropping the line.

use std::sync::OnceLock;

/// A sink for diagnostic lines: deliver one line, answer whether it was delivered.
///
/// `true` means "handled, do not also write stderr"; `false` means the sink had nowhere to put it
/// (the renderer is gone, the channel is closed) and the line should fall back.
pub type Sink = std::sync::Arc<dyn Fn(&str) -> bool + Send + Sync>;

static SINK: OnceLock<Sink> = OnceLock::new();

/// Install the process-wide sink (**first-wins**).
///
/// Returns `true` when this call installed it. Never panics and never replaces an installed sink:
/// the destination is fixed once per process.
pub fn install(sink: Sink) -> bool {
    SINK.set(sink).is_ok()
}

/// Whether a sink is installed — i.e. a renderer owns the terminal and stderr is a pipe.
///
/// A layer that has a *second* thing to do with a line besides showing it (the scratch layer also
/// needs the kept path on disk) asks this rather than guessing from `isatty`.
pub fn installed() -> bool {
    SINK.get().is_some()
}

/// Report one diagnostic line.
///
/// Always debug-logs it, then hands it to the installed sink or, with none, to stderr. Call sites
/// say [`emit`] and never choose a surface — that choice is here, once.
pub fn emit(message: &str) {
    // Evidence first, and unconditionally: the file is where this line is collected, and a run
    // under `--debug` must keep it whatever the surface below decides.
    crate::debug::log(message);
    dispatch(SINK.get(), message);
}

/// The one decision [`emit`] makes, split out so both arms are testable without the process-wide
/// slot: **the sink wins when it accepts the line, stderr otherwise**.
///
/// This duplicates no logic from the CLI's `notice_sink::dispatch` on purpose — this crate cannot
/// depend on jack-cli — and the two seams differ in exactly one way: this one derives the debug
/// record too, which the CLI emphatically must not do for a notice it just delivered to a pane.
fn dispatch(sink: Option<&Sink>, message: &str) {
    if let Some(sink) = sink {
        if sink(message) {
            return;
        }
    }
    // No sink (headless `-p`, tests, an embedder) or a sink whose screen is gone: stderr is the
    // surface, and an unstyled line there beats a dropped diagnostic.
    eprintln!("{message}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// What a sink was handed, captured behind the `Fn` the seam takes.
    fn recording() -> (Sink, Arc<Mutex<Vec<String>>>) {
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink_seen = Arc::clone(&seen);
        let sink: Sink = Arc::new(move |message: &str| {
            sink_seen.lock().unwrap().push(message.to_string());
            true
        });
        (sink, seen)
    }

    /// The installed case: the sink receives the line verbatim, so the renderer — not stderr — owns
    /// it. This is the whole of #791: the line must not reach the terminal underneath the frame.
    #[test]
    fn an_accepting_sink_receives_the_line() {
        let (sink, seen) = recording();
        dispatch(Some(&sink), "jack: reasoning: choice 75: abandoned");
        assert_eq!(
            *seen.lock().unwrap(),
            vec!["jack: reasoning: choice 75: abandoned".to_string()],
            "the sink is handed the exact message, unformatted"
        );
    }

    /// The fallback arm: a sink whose screen is gone answers `false` and the line still goes out.
    #[test]
    fn a_declining_sink_falls_back_to_stderr() {
        let asked: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        let sink: Sink = Arc::new(move |message: &str| {
            seen.lock().unwrap().push(message.to_string());
            false // "I have nowhere to put this"
        });
        // The write goes to the real stderr; the assertion is that the sink was ASKED and the call
        // completed rather than dropping the line.
        dispatch(Some(&sink), "jack-791: fallback");
        assert_eq!(
            *asked.lock().unwrap(),
            vec!["jack-791: fallback".to_string()]
        );
    }

    /// The absent case every headless path relies on: with no sink, stderr and return — the exact
    /// behaviour these call sites had before this module existed.
    #[test]
    fn the_absent_sink_writes_stderr() {
        dispatch(None, "jack-791: no sink installed");
    }

    /// First-wins, asserted only for what is TRUE WHATEVER ORDER the tests run in: cargo runs them
    /// in parallel in one process, so "my install won" is not stable. That a slot which is filled
    /// stays filled is.
    #[test]
    fn installation_is_first_wins() {
        let (first, _) = recording();
        install(first);
        assert!(
            SINK.get().is_some(),
            "an installation attempt leaves the slot filled"
        );
        let (second, second_seen) = recording();
        assert!(
            !install(second),
            "a second install must be refused, whoever won the first"
        );
        assert!(
            second_seen.lock().unwrap().is_empty(),
            "the refused sink must never receive a line"
        );
    }
}
