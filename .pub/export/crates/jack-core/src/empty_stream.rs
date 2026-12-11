//! #725: the empty-stream counter — how often a turn's stream ended with **no content and no stop
//! reason**, and how many of those turns were stranded by an equally empty retry.
//!
//! The fault this measures is not new (§4.4 / #43's degenerate rung, and #686's empty reply): the
//! loop already discards such a reply and asks once more. What was missing was the NUMBER. A lane
//! stalled by this shape left no count behind — the only evidence was a `--debug` line nobody had
//! turned on — so the same stall could recur all night without an operator being able to see it.
//!
//! The counter is published two ways, and they are the same cell:
//!
//! * the **session exit** line ([`emit_session_exit`]), written by every driver once per process;
//! * the **in-session `vitals`** row (`jack-core`'s [`live_stats`] read from `jack-cli`'s registry),
//!   which speaks while the session runs and SKIPs under a fresh `jack vitals` process.
//!
//! Both facts are counters rather than booleans for the reason #658's malformed-call count is: they
//! separate "the model never hit the fault" from "it hit it once and recovered", which no outcome
//! vocabulary can express — only the stranded case changes the outcome.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

/// The empty-stream tally: retries spent, and turns that ended on an empty stream.
#[derive(Debug, Default)]
pub struct EmptyStreamCounters {
    /// Streams that came back empty and were discarded, with the request asked exactly once more.
    /// One retry per turn at most, so this is the turns the rung fired on.
    retries: AtomicU32,
    /// Turns whose retry was empty too, so the turn ended with the visible error. A subset of the
    /// turns above: every stranded turn spent a retry, and no retry that recovered is stranded.
    stranded: AtomicU32,
}

/// A snapshot of the tally, for the exit line and the vitals row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EmptyStreamStats {
    /// See [`EmptyStreamCounters::retries`].
    pub retries: u32,
    /// See [`EmptyStreamCounters::stranded`].
    pub stranded: u32,
}

impl EmptyStreamStats {
    /// The counters in one greppable line, in the shape the vitals row and the trace log share so
    /// the two can never describe the same session two different ways.
    #[must_use]
    pub fn debug_line(self) -> String {
        format!(
            "empty-stream retries={} stranded={}",
            self.retries, self.stranded
        )
    }

    /// Whether this session ever saw the fault. Zero retries means the row has nothing to report:
    /// a sentence saying "nothing happened" would make a healthy session noisy, and the exit line is
    /// what the operator greps for trouble.
    #[must_use]
    pub fn saw_the_fault(self) -> bool {
        self.retries > 0
    }
}

impl EmptyStreamCounters {
    /// Count a discarded empty stream whose retry is now being asked for.
    pub fn note_retry(&self) {
        self.retries.fetch_add(1, Ordering::Relaxed);
    }

    /// Count a turn that ended on an empty stream (the retry was empty too).
    pub fn note_stranded(&self) {
        self.stranded.fetch_add(1, Ordering::Relaxed);
    }

    /// The current tally.
    #[must_use]
    pub fn snapshot(&self) -> EmptyStreamStats {
        EmptyStreamStats {
            retries: self.retries.load(Ordering::Relaxed),
            stranded: self.stranded.load(Ordering::Relaxed),
        }
    }
}

/// The session's tally, parked here so the in-session `vitals` watch can read it (#725).
///
/// The watch lives in another crate and must read the counters WHILE the session runs; the agent's
/// tally sits behind its own handle, which the watch cannot reach. The agent parks a second handle
/// to the same `Arc` here, so both sides read one count rather than a copy. Same shape as
/// `language_guard`'s registry, and for the same reason.
static LIVE_STATS: Mutex<Option<Arc<EmptyStreamCounters>>> = Mutex::new(None);

/// A snapshot for the in-session `vitals` watch, or `None` when no session registered — under a
/// fresh `jack vitals` process there is no session to watch, and the row then SKIPs rather than
/// reporting a healthy-looking zero.
///
/// A poisoned lock is recovered rather than reported: a panicked writer cannot un-count a retry that
/// already happened, and losing the whole row to it would be worse than reading the counters.
#[must_use]
pub fn live_stats() -> Option<EmptyStreamStats> {
    let handle = {
        let live = LIVE_STATS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(live.as_ref()?)
    };
    Some(handle.snapshot())
}

/// Publish `counters` as the live tally. Last writer wins: a lane that rebuilds its agent gets the
/// newer numbers rather than a stale one's.
pub fn register_live_stats(counters: Arc<EmptyStreamCounters>) {
    *LIVE_STATS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(counters);
}

/// Write the session-exit line, at most once per process, and return whether a line was written.
///
/// Silent when the session never saw the fault: the exit line exists so an operator can grep for
/// trouble, and a line saying "zero" on every healthy session would be noise, not evidence.
pub fn emit_session_exit(stats: EmptyStreamStats) -> bool {
    if !stats.saw_the_fault() {
        return false;
    }
    if SESSION_EXIT_EMITTED.swap(true, Ordering::AcqRel) {
        return false;
    }
    jack_provider::debug::log(&stats.debug_line());
    true
}

/// One process, one exit line. The session-end site can legitimately run twice for one process.
static SESSION_EXIT_EMITTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retry_and_a_stranding_are_counted_separately() {
        let counters = EmptyStreamCounters::default();
        assert_eq!(counters.snapshot(), EmptyStreamStats::default());
        counters.note_retry();
        counters.note_retry();
        counters.note_stranded();
        assert_eq!(
            counters.snapshot(),
            EmptyStreamStats {
                retries: 2,
                stranded: 1
            },
            "two discards, one of which was stranded"
        );
    }

    #[test]
    fn a_clean_session_reports_no_line() {
        assert!(
            !EmptyStreamStats::default().saw_the_fault(),
            "zero retries is not the fault"
        );
        assert!(!emit_session_exit(EmptyStreamStats::default()));
    }

    #[test]
    fn the_line_names_both_counters() {
        let line = EmptyStreamStats {
            retries: 3,
            stranded: 1,
        }
        .debug_line();
        assert_eq!(line, "empty-stream retries=3 stranded=1");
    }

    #[test]
    fn the_live_handle_reads_the_same_cell_it_registered() {
        let counters = Arc::new(EmptyStreamCounters::default());
        register_live_stats(Arc::clone(&counters));
        assert_eq!(live_stats(), Some(EmptyStreamStats::default()));
        counters.note_retry();
        assert_eq!(
            live_stats(),
            Some(EmptyStreamStats {
                retries: 1,
                stranded: 0
            }),
            "the watch must see a retry that happens after registration"
        );
    }
}
