//! #470: the adopt seam's poll witness.
//!
//! An adopted background helper was visible in `--debug` by exactly ONE line: the
//! `subagent-bg-start … adopted` row written in [`crate::subagents`] before its run future was
//! handed to the dispatcher. After that row the log could stay silent for good, and two very
//! different facts read as the same absence:
//!
//! * the spawned task was **never polled** (the runtime held it, or it was dropped first), and
//! * it **was** polled and parked in an await that never fired (a model stream, a tool call, a
//!   lock, a peer wait).
//!
//! The evidence in issue #470 could not tell those apart: the 2026-12-17 incident shows
//! `subagent-bg-start spawn_id=aa5b42a2-… adopted` and then not one line naming that helper again
//! — no tool call, no model call, no round line, no end row.
//!
//! This wrapper closes that gap with two lines, both keyed on the spawn id so a single
//! `grep <spawn_id>` in the debug log answers the question:
//!
//! * [`first_poll_line`] — written the first time the run future is polled: `outcome=pending`
//!   means it was polled and is now parked in some await (the next line naming this helper is the
//!   await's own), `outcome=ready` means the run finished on its first poll;
//! * [`dropped_line`] — written when the future is dropped: `polled=no` is the proof of "never
//!   polled"; `landed=yes` is a finished run, `landed=no` a cancelled one.
//!
//! Neither line carries prompt text, a tool argument or a report — the #501 constraint the
//! tool-call row keeps. A spawn id and two fixed tokens are all that is written.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

/// The row written the first time an adopted run future is polled, naming what that poll left it
/// in. `outcome` is `pending` (parked in an await) or `ready` (finished on its first poll).
#[must_use]
pub fn first_poll_line(spawn_id: &str, ready: bool) -> String {
    format!(
        "subagent-bg-poll spawn_id={spawn_id} outcome={}",
        if ready { "ready" } else { "pending" }
    )
}

/// The row written when an adopted run future is dropped. `polled=no` is the proof that the
/// spawned task never ran at all; `landed=yes` is a run that finished, `landed=no` one that was
/// cancelled while parked.
#[must_use]
pub fn dropped_line(spawn_id: &str, polled: bool, landed: bool) -> String {
    format!(
        "subagent-bg-drop spawn_id={spawn_id} polled={} landed={}",
        if polled { "yes" } else { "no" },
        if landed { "yes" } else { "no" }
    )
}

/// Wraps an adopted task future so its first poll and its drop are both named in `--debug`.
///
/// Transparent to the inner future: the poll, the output and the cancellation (`Drop`) path are
/// the inner future's own. The inner future is held behind a `Pin<Box<_>>`, so the projection is
/// ordinary pinned-box access — no `unsafe` pin projection — and a task future that is not
/// `Unpin` (an `async move` block is not) still works.
pub struct AdoptProbe<F: Future> {
    spawn_id: String,
    inner: Pin<Box<F>>,
    polled: bool,
    landed: bool,
}

impl<F: Future> AdoptProbe<F> {
    /// Wrap `inner` so the first poll and the drop of the adopted task are logged under `spawn_id`.
    pub fn new(spawn_id: impl Into<String>, inner: F) -> Self {
        Self {
            spawn_id: spawn_id.into(),
            inner: Box::pin(inner),
            polled: false,
            landed: false,
        }
    }
}

impl<F: Future> Future for AdoptProbe<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let this = self.get_mut();
        let first = !this.polled;
        let poll = this.inner.as_mut().poll(cx);
        if first {
            this.polled = true;
            jack_provider::debug::log(&first_poll_line(&this.spawn_id, poll.is_ready()));
        }
        if poll.is_ready() {
            this.landed = true;
        }
        poll
    }
}

impl<F: Future> Drop for AdoptProbe<F> {
    fn drop(&mut self) {
        jack_provider::debug::log(&dropped_line(&self.spawn_id, self.polled, self.landed));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `--debug` sink is process-wide and FIRST-WINS, so this test module reads the one
    /// `jack-cli` already installs for its other `--debug` assertions (see
    /// `crate::deferred::tests::debug_sink`) rather than racing a second sink.
    ///
    /// `jack_provider::debug::log` is a no-op when no sink is installed, so every test must
    /// install it BEFORE the probe under test logs anything: `prime_sink` does that.
    fn prime_sink() {
        let _ = crate::deferred::tests::captured_lines();
    }

    fn lines_naming(spawn_id: &str) -> Vec<String> {
        crate::deferred::tests::captured_lines()
            .into_iter()
            .filter(|line| line.contains(spawn_id))
            .collect()
    }

    #[test]
    fn the_first_poll_of_an_adopted_task_is_logged_with_its_spawn_id() {
        prime_sink();
        let spawn_id = "aa5b42a2-c500-4e58-a72d-2202b4650e0b";
        let mut probe = Box::pin(AdoptProbe::new(spawn_id, std::future::pending::<()>()));
        let waker = futures_util::task::noop_waker();
        let mut cx = Context::from_waker(&waker);
        assert!(probe.as_mut().poll(&mut cx).is_pending());
        let lines = lines_naming(spawn_id);
        let expected = format!("subagent-bg-poll spawn_id={spawn_id} outcome=pending");
        assert!(
            lines.iter().any(|line| *line == expected),
            "the first poll of the adopted task must be named, keyed on the spawn id: {lines:?}"
        );
    }

    #[test]
    fn a_dropped_never_polled_task_is_logged_as_not_polled() {
        prime_sink();
        let spawn_id = "d8f8ed6f-111a-406f-8d9f-696f94ae3a4d";
        drop(AdoptProbe::new(spawn_id, std::future::pending::<()>()));
        let lines = lines_naming(spawn_id);
        let expected = format!("subagent-bg-drop spawn_id={spawn_id} polled=no landed=no");
        assert!(
            lines.iter().any(|line| *line == expected),
            "a task dropped before its first poll must say so: {lines:?}"
        );
    }

    #[test]
    fn a_landed_run_is_logged_as_polled_and_landed() {
        prime_sink();
        let spawn_id = "8a92f317-control-0000-0000-000000000000";
        let mut probe = Box::pin(AdoptProbe::new(spawn_id, std::future::ready(7u8)));
        let waker = futures_util::task::noop_waker();
        let mut cx = Context::from_waker(&waker);
        assert_eq!(probe.as_mut().poll(&mut cx), Poll::Ready(7));
        drop(probe);
        let lines = lines_naming(spawn_id);
        let expected_poll = format!("subagent-bg-poll spawn_id={spawn_id} outcome=ready");
        assert!(
            lines.iter().any(|line| *line == expected_poll),
            "a run that finishes on its first poll says so: {lines:?}"
        );
        let expected_drop = format!("subagent-bg-drop spawn_id={spawn_id} polled=yes landed=yes");
        assert!(
            lines.iter().any(|line| *line == expected_drop),
            "a landed run's drop says polled and landed: {lines:?}"
        );
    }
}
