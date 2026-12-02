//! The process-wide **session-notice** seam (#746).
//!
//! A notice is a line about the session — "installing Squire…", "the session record could not be
//! written" — raised by a layer well below the launcher. It has to reach the operator, and the
//! question this module answers is *where*.
//!
//! ## Why not stderr
//!
//! The reported defect: the first Squire call `eprintln!`-ed its install notice while the TUI owned
//! the terminal. In interactive mode the renderer parks the cursor in the composer row, so the raw
//! bytes landed there — the operator saw the install sentence in their input box, as if they had
//! typed it. Worse, it could not be removed: ratatui repaints only cells whose BUFFER value changed,
//! and the buffer never knew those bytes existed, so typing painted over the notice one cell at a
//! time and backspacing left the rest.
//!
//! No layer below the launcher can know whether a screen is being drawn. So it does not try: it
//! calls [`emit`], and the interactive launcher installs a sink once it owns the terminal. With no
//! sink installed — headless `-p`, a test, an embedder — [`emit`] keeps the stderr line every call
//! site had before, so nothing regresses on the paths that were always correct.
//!
//! ## Shape
//!
//! Process-wide and first-wins, for the same reason [`jack_provider::debug`] is: the emitters do
//! not share an owner (the built-in MCP layer answers on a tool-call thread; the turn driver
//! answers on the UI loop), so there is no value to thread a sink through. The sink is
//! **synchronous** — a tool call must not be able to park on the UI channel just to report that it
//! is installing something — and returns whether the line landed, so a sink whose screen is gone
//! falls back to stderr rather than dropping the notice.

use std::sync::{Arc, OnceLock};

/// A sink for session notices: deliver one line, answer whether it was delivered.
///
/// `true` means "handled, do not also write stderr"; `false` means the sink had nowhere to put it
/// (the renderer is gone, the channel is closed) and the caller should fall back.
pub(crate) type Sink = Arc<dyn Fn(&str) -> bool + Send + Sync>;

static SINK: OnceLock<Sink> = OnceLock::new();

/// Install the process-wide sink (**first-wins**).
///
/// Returns `true` when this call installed it. Never panics and never replaces an installed sink:
/// the destination is fixed once per process, so a second launcher cannot silently steal the
/// notices of a session already running.
///
/// Only the interactive launcher installs a sink, so in a `live-transport` build WITHOUT `tui` this
/// function has no caller. That is the correct shape, not dead weight: [`emit`] in the same build
/// simply always takes the stderr arm, which is the pre-#746 behaviour.
#[cfg_attr(not(feature = "tui"), allow(dead_code))]
pub(crate) fn install(sink: Sink) -> bool {
    SINK.set(sink).is_ok()
}

/// Deliver one session notice to the installed sink, or to stderr when there is none.
///
/// This is the drop-in replacement for a bare `eprintln!` at any site reachable while a session may
/// be drawing. It stays synchronous on purpose — see the module note.
pub(crate) fn emit(message: &str) {
    dispatch(SINK.get(), message);
}

/// The one decision [`emit`] makes, split out so a test can drive both arms without touching the
/// process-wide slot: **the sink wins when it accepts the line, stderr otherwise**.
///
/// A sink returning `false` means it had nowhere to put the notice, and the fallback is the whole
/// point of that return value — a notice silently dropped is worse than one that reflows the
/// composer, which Ctrl+L now repairs (#745).
fn dispatch(sink: Option<&Sink>, message: &str) {
    if let Some(sink) = sink {
        if sink(message) {
            return;
        }
    }
    // No sink (headless `-p`, tests) or a sink whose screen is gone: stderr is the surface.
    eprintln!("{message}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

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

    /// The installed case: the sink receives the line verbatim, and stderr stays clean — which is
    /// the whole defect, since anything on stderr is painted at the composer.
    #[test]
    fn an_installed_sink_receives_the_notice() {
        let (sink, seen) = recording();
        dispatch(Some(&sink), "installing Squire 1.31.2");
        assert_eq!(
            *seen.lock().unwrap(),
            vec!["installing Squire 1.31.2".to_string()],
            "the sink is handed the exact message, unformatted"
        );
    }

    /// The fallback arm: a sink whose screen is gone answers `false`, and the notice must still be
    /// delivered — a dropped notice would be worse than an ugly one.
    #[test]
    fn a_declining_sink_falls_back_to_stderr() {
        let taken: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&taken);
        let sink: Sink = Arc::new(move |message: &str| {
            seen.lock().unwrap().push(message.to_string());
            false // "I have nowhere to put this"
        });
        // The write goes to the real stderr; the assertion is that the sink was ASKED and the
        // call still completed rather than dropping the line.
        dispatch(Some(&sink), "jack-746: fallback");
        assert_eq!(
            *taken.lock().unwrap(),
            vec!["jack-746: fallback".to_string()]
        );
    }

    /// The absent case every headless path relies on: with no sink installed, `dispatch` writes
    /// stderr and returns — exactly what the call sites did before this module existed.
    #[test]
    fn the_absent_sink_writes_stderr() {
        dispatch(None, "jack-746: no sink installed");
    }

    /// First-wins: the slot is filled exactly once, so a second launcher cannot steal the notices
    /// of a session already running.
    ///
    /// Deliberately asserts only what is TRUE WHATEVER ORDER the tests run in: cargo runs them in
    /// parallel in one process, so "my install won" is not a stable claim. What is stable is that
    /// after one installation attempt the slot is filled, and that it can never be filled again.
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
            "the refused sink must never receive a notice"
        );
    }
}
