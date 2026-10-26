//! #306 S2: the production stall watcher — the one runtime caller of
//! [`jack_core::tasks::TaskRegistry::mark_stalled`].
//!
//! The predicate carries two clocks and names the clock that expired ([`StallCause`]), but a
//! session that never asks it would carry that verdict nowhere. Silence is the event this
//! watcher exists to notice: a wedged generation, or a call that never produced its first chunk,
//! emits no callback, so an event-driven check would never run after the last sign of life.
//! A timer asks the predicate on a fixed cadence and renders each transition once.
//!
//! Each transition becomes a **trace line** (the `--debug` sink, when armed) and a **notice**
//! through the caller's sink — a TUI notice in the interactive session, a stderr line headless.
//! The line names the cause (`no-first-chunk` vs `wedged-mid-stream`) so the two failures are
//! legible at runtime rather than collapsed into one "stalled" word.
//!
//! Stall stays a flag: this module only asks the registry to flip `Running -> Stalled` and
//! reports it. It never cancels, kills, or interrupts a child.

use std::sync::Arc;
use std::time::{Duration, Instant};

use jack_core::tasks::{stall_limit_from_env, ttfb_budget_from_env, StallCause, TaskRegistry};

/// How often the watcher asks the predicate. Silence must be sampled, and this is fast enough to
/// report a 300s stall within a fraction of a window while costing one small registry lock per
/// tick. It is not derived from the thresholds: a user who sets both budgets to an hour still
/// wants the flag the moment one expires.
pub(crate) const STALL_POLL: Duration = Duration::from_secs(15);

/// One stall transition, ready to render.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StallNotice {
    /// The child that transitioned.
    pub id: String,
    /// Seconds the predicate attributed to the expired clock (the payload `mark_stalled` returns).
    pub idle_secs: u64,
    /// Which clock expired.
    pub cause: StallCause,
}

impl StallNotice {
    /// The one line this transition renders. Both causes and their labels are part of the text,
    /// so a trace reader can tell "never started" from "started, then wedged".
    pub(crate) fn line(&self) -> String {
        format!(
            "teammate {} stalled [cause={}]: {}; idle {}s",
            self.id,
            self.cause.label(),
            self.cause.description(),
            self.idle_secs
        )
    }
}

/// Start the watcher on the current runtime. The task lives for the process's life; dropping the
/// runtime (normal exit) stops it.
///
/// `emit` is called on the runtime task, once per transition, with the already-rendered cause.
pub(crate) fn spawn<F>(registry: Arc<TaskRegistry>, emit: F)
where
    F: Fn(StallNotice) + Send + Sync + 'static,
{
    let limit = stall_limit_from_env();
    let ttfb = ttfb_budget_from_env();
    let emit = Arc::new(emit);
    // Detached by design: the session owns no shutdown handshake for it, and it holds only the
    // registry and the emitter.
    let _handle = tokio::spawn(async move {
        loop {
            tokio::time::sleep(STALL_POLL).await;
            for (id, idle_secs, cause) in registry.mark_stalled(limit, ttfb, Instant::now()) {
                emit(StallNotice {
                    id,
                    idle_secs,
                    cause,
                });
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice(cause: StallCause) -> String {
        StallNotice {
            id: "child-a".into(),
            idle_secs: 310,
            cause,
        }
        .line()
    }

    #[test]
    fn the_two_causes_render_distinct_notice_lines() {
        let never_started = notice(StallCause::NoFirstChunk);
        let wedged = notice(StallCause::WedgedMidStream);

        assert_ne!(
            never_started, wedged,
            "one 'stalled' word cannot carry two clocks"
        );
        assert!(never_started.contains("cause=no-first-chunk"));
        assert!(never_started.contains("JACK_TTFB_SECS"));
        assert!(wedged.contains("cause=wedged-mid-stream"));
        assert!(wedged.contains("JACK_STALL_SECS"));
        assert!(
            !never_started.contains("wedged-mid-stream") && !wedged.contains("no-first-chunk"),
            "the renderings must not leak into one another"
        );
        assert!(never_started.contains("idle 310s"));
        assert!(wedged.contains("idle 310s"));
    }
}
