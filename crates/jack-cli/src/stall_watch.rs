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

/// The longest the watcher waits between asks when the caller names no cadence.
///
/// Silence must be sampled, so the poll is not derived from the thresholds (a user who sets both
/// budgets to an hour still wants the flag the moment one expires) — but it also must not be
/// *slower* than the budget it is watching. A hard 15s floor meant `JACK_STALL_SECS=2` was only
/// ever noticed 15s later, which is why #331's stalled-child row could never see its notice inside
/// the window it observes. [`poll_for`] clamps the real cadence down to the smaller budget.
pub(crate) const STALL_POLL: Duration = Duration::from_secs(15);

/// The cadence for a given pair of budgets: never slower than the smaller one, so a short budget is
/// noticed while it is still news, and never faster than `STALL_POLL` when the budgets are long (the
/// tick costs one small registry lock, and there is nothing to see sooner than a budget expiring).
#[must_use]
pub(crate) fn poll_for(limit: Duration, ttfb: Duration) -> Duration {
    let smallest = limit.min(ttfb);
    // A budget of zero would poll in a tight loop; one second is the floor a human can use anyway.
    let floor = Duration::from_secs(1);
    smallest.max(floor).min(STALL_POLL)
}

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
    ///
    /// A shell says "no output for" rather than "idle", because that is the thing that is true: a
    /// shell prints, it does not stream deltas, and calling its silence idle is what made an
    /// operator read a quiet `cargo test` as a hanging model call (#259).
    pub(crate) fn line(&self) -> String {
        let silence = match self.cause {
            StallCause::ShellSilent => format!("no output for {}s", self.idle_secs),
            _ => format!("idle {}s", self.idle_secs),
        };
        format!(
            "teammate {} stalled [cause={}]: {}; {}",
            self.id,
            self.cause.label(),
            self.cause.description(),
            silence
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
    let cadence = poll_for(limit, ttfb);
    let emit = Arc::new(emit);
    // Detached by design: the session owns no shutdown handshake for it, and it holds only the
    // registry and the emitter.
    let _handle = tokio::spawn(async move {
        loop {
            tokio::time::sleep(cadence).await;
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

    /// #259: a shell's notice must read as SHELL silence, not a hanging model call.
    ///
    /// The reported defect was wording: `cause=no-first-chunk` plus "the model call was
    /// dispatched" sent the supervisor to check the gateway while the lane's real model calls were
    /// answering in 2–4 s. So the shell line must (a) carry its own token, (b) say "no output",
    /// (c) name the shell's state, and (d) never mention a model call or a TTFB budget.
    #[test]
    fn shell_silence_reads_as_output_silence_not_a_model_call() {
        let shell = notice(StallCause::ShellSilent);

        assert!(shell.contains("cause=shell-silent"), "{shell}");
        assert!(shell.contains("no output for 310s"), "{shell}");
        assert!(
            shell.contains("still running"),
            "the notice must carry the shell's own state: {shell}"
        );
        assert!(
            !shell.contains("no-first-chunk"),
            "the model token must not leak onto a shell: {shell}"
        );
        assert!(
            !shell.contains("model call was dispatched") && !shell.contains("JACK_TTFB_SECS"),
            "a shell makes no model call, so the TTFB budget must not be named: {shell}"
        );
    }

    /// The three causes stay mutually distinct in their renderings — one "stalled" word cannot
    /// carry them, and the shell must not be confused with either model failure.
    #[test]
    fn the_three_causes_render_distinct_notice_lines() {
        let never_started = notice(StallCause::NoFirstChunk);
        let wedged = notice(StallCause::WedgedMidStream);
        let shell = notice(StallCause::ShellSilent);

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
        // The shell's silence is worded differently from a model's idle.
        assert!(!shell.contains("idle 310s"));
    }

    /// #331: the cadence must be able to SEE the budget it watches. A fixed 15s poll turned a
    /// configured `JACK_STALL_SECS=2` into a 15s detection floor, so a child silent for 2s was
    /// reported (at best) 13s after the budget said so — outside any window a test or a user would
    /// consider "noticeable". The smaller of the two budgets is the one that expires first, so it
    /// is the one the cadence has to keep up with.
    #[test]
    fn the_poll_keeps_up_with_the_smaller_budget() {
        assert_eq!(
            poll_for(Duration::from_secs(2), Duration::from_secs(30)),
            Duration::from_secs(2),
            "a 2s stall budget must be polled at least every 2s"
        );
        assert_eq!(
            poll_for(Duration::from_secs(300), Duration::from_secs(5)),
            Duration::from_secs(5),
            "the TTFB budget can expire first too, and must not be outrun"
        );
        assert_eq!(
            poll_for(Duration::from_secs(300), Duration::from_secs(300)),
            STALL_POLL,
            "two long budgets need no faster tick than the default"
        );
        assert_eq!(
            poll_for(Duration::ZERO, Duration::ZERO),
            Duration::from_secs(1),
            "a zero budget must not turn the watcher into a busy loop"
        );
    }
}
