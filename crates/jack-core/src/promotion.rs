//! Parity gap #2 (#572, issue #576): **auto-background** — a foreground sub-agent that crosses a
//! threshold detaches, the lead's turn continues, and the result arrives through the
//! background-report path that already exists.
//!
//! This is **promotion, not stopping**. [`crate::child_bound`] (#441) *stops* a child at 45 min /
//! 600 calls and ends the run as [`crate::TurnOutcome::ChildBound`]. Promotion leaves the run
//! alone: it is the same run, so the child-bound clock keeps measuring from its own start and is
//! never reset by detaching.
//!
//! The pinned behaviour is `docs/AGENTIC_HARNESS_SPEC.md` §11.3: *"A sync run auto-promotes to
//! background after 120 s (a 'running in background' hint after 2 s); on promotion the foreground
//! iterator closes cleanly (1 s cleanup) and the run continues detached."*
//!
//! # How the run is handed over, and why it is not re-dispatched
//!
//! The obvious implementation — start a background job when the threshold passes —
//! [`crate::BackgroundDispatcher::dispatch`] starts a child **from its initial prompt**. That would
//! redo every step already taken and discard the accumulated transcript, which is not "the run
//! continues detached" but a second, unrelated child.
//!
//! So the run future is built **once**, by jack-core ([`crate::agents`]), and raced against the
//! threshold here by [`race`]. `race` returns the future itself when the timer wins, still
//! suspended and never restarted, and jack-core hands that future to the dispatcher
//! ([`crate::BackgroundDispatcher::adopt`]). There is exactly one owner of the run at every
//! instant, which is what makes the report exactly-once without any arbitration state: the caller
//! either receives the result and renders it inline, or it gives the future away and renders
//! nothing.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::task::AtomicWaker;

/// How long a foreground sub-agent run may take before it moves to the background. The
/// compile-time **default**; the live value comes from [`thresholds`], which honours the operator
/// override [`PROMOTE_ENV`].
pub const PROMOTE_SECS: u64 = 120;

/// How long a foreground run may take before the lead is told it is still going. The compile-time
/// **default**; the live value comes from [`thresholds`], which honours [`HINT_ENV`].
pub const HINT_SECS: u64 = 2;

/// §11.3's "1 s cleanup" budget for closing the foreground iterator on promotion.
///
/// Recorded so a reader comparing this module against §11.3 can find the number, and deliberately
/// **not wired to anything**. The cleanup it budgets for is tearing down a half-polled foreground
/// stream; under the hand-over seam there is no such stream — [`race`] returns the future still
/// suspended and the dispatcher resumes it — so the step is structurally a no-op rather than a
/// timer that must fire.
pub const CLEANUP_MS: u64 = 1000;

/// The environment variable an operator sets to override [`PROMOTE_SECS`] for a session.
pub const PROMOTE_ENV: &str = "JACK_CHILD_PROMOTE_SECS";

/// The environment variable an operator sets to override [`HINT_SECS`] for a session.
pub const HINT_ENV: &str = "JACK_CHILD_PROMOTE_HINT_SECS";

/// The marker a promoted run's tool result carries, in the same spirit as
/// [`crate::SPAWNED_MARKER`]: the lead must be able to tell "this child moved to the background"
/// from "this child answered", because the two call for opposite behaviour (wait for a report
/// rather than read an answer, and never redo the work).
pub const PROMOTED_MARKER: &str = "[subagent moved to background]";

/// The two thresholds one promotable run is bounded by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Thresholds {
    /// How long the run may stay in the foreground. On crossing it the lead is told the run is now
    /// in the background and its report will arrive on the channel.
    pub promote: Duration,
    /// When to tell the lead the run is still going, **before** promotion. `None` disables the
    /// hint — see [`thresholds_from`] for the one rule that produces it.
    pub hint: Option<Duration>,
}

impl Thresholds {
    /// The shipped §11.3 values (120 s to promote, a 2 s hint).
    pub const DEFAULT: Self = Self {
        promote: Duration::from_secs(PROMOTE_SECS),
        hint: Some(Duration::from_secs(HINT_SECS)),
    };
}

/// The live thresholds: the shipped defaults unless an operator override holds a positive integer.
///
/// Read per spawn rather than cached, so a caller that changes the variable between runs sees its
/// value — the same shape as [`crate::child_bound::caps`].
///
/// Deliberately **not** behind `child_bound`'s `test_env` window. That window exists because a test
/// there *writes* the `JACK_CHILD_MAX_*` variables and would otherwise bound children other tests
/// are running. No test writes this module's variables: the thresholds are injectable through
/// [`crate::SubagentRunner::with_auto_background`], and the rules themselves are tested on the pure
/// [`thresholds_from`]. A future test that does write these variables must extend that window
/// rather than race on the process environment.
#[must_use]
pub fn thresholds() -> Thresholds {
    thresholds_from(
        std::env::var(PROMOTE_ENV).ok().as_deref(),
        std::env::var(HINT_ENV).ok().as_deref(),
    )
}

/// The pure half of [`thresholds`], so the fallback rules are testable without touching the
/// process environment.
///
/// [`crate::child_bound::caps_from`]'s rule, with one case this feature needs and that module has
/// no analogue for:
///
/// - unset, unparseable and **zero** keep the shipped default. Zero is refused on purpose: a zero
///   *promote* threshold would move every foreground call to the background, which is a far worse
///   failure than a long wait, so a malformed override must never be able to reach it.
/// - a hint at or after the promote threshold is **dropped**. A hint that fires at or after
///   promotion *is* the promotion; saying both would tell the lead two contradictory things about
///   one run.
/// - the two axes are independent, so a bad hint leaves a good promote (and vice versa) intact.
#[must_use]
pub fn thresholds_from(promote: Option<&str>, hint: Option<&str>) -> Thresholds {
    let default = Thresholds::DEFAULT;
    let promote = positive_u64(promote).unwrap_or(default.promote.as_secs());
    // Unset AND unparseable both fall back to the shipped default. Mapping an invalid override to
    // `None` would silently *disable* the hint, which is a different thing from "I could not read
    // your value" — the first is a setting, the second is a mistake the operator must not be able
    // to make by typo.
    let hint = positive_u64(hint).map(Duration::from_secs).or(default.hint);
    Thresholds {
        promote: Duration::from_secs(promote),
        hint: hint.filter(|hint| *hint < Duration::from_secs(promote)),
    }
}

/// A positive `u64` in `raw`; `None` for unset, unparseable, or zero.
fn positive_u64(raw: Option<&str>) -> Option<u64> {
    raw.map(str::trim)
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|n| *n > 0)
}

/// The §11.3 "still running" hint, raised a little before promotion so the lead is not surprised by
/// the hand-off. Display-only: it never enters the lead's transcript as a report.
#[must_use]
pub fn hint_text(description: &str, promote: Duration) -> String {
    format!(
        "The sub-agent (\"{description}\") is still running; it will move to the background after \
         {}s if it has not finished.",
        promote.as_secs()
    )
}

/// The tool result a promoted spawn returns: the lead is told the work continues without it, that
/// the report will arrive on the channel, and — explicitly — not to start the same work again.
#[must_use]
pub fn promoted_text(spawn_id: &str, description: &str, promote: Duration) -> String {
    format!(
        "{PROMOTED_MARKER} The sub-agent (\"{description}\", spawn {spawn_id}) is still running \
         after {}s, so it has been moved to the background. It continues without you; its report \
         will arrive as a teammate notification attributed to this spawn. Do not start this work \
         again — wait for the report.",
        promote.as_secs()
    )
}

/// **#797**: why a foreground wait gave up and handed the run away.
///
/// Both arms detach the same way; they differ only in what the lead is told. The distinction is
/// kept because the two want opposite follow-ups — [`Self::Budget`] says "wait for the report",
/// an operator interrupt says "answer me first, the report is still coming".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// The promote budget ran out — the §11.3 hand-off.
    Budget,
    /// The operator spoke while the run was streaming: their message outranks the wait, so the run
    /// detaches at once and the lead gets the message without waiting out a 2 h call (#797).
    Operator,
}

/// **#797**: the tool result when the wait was given up for one of the two [`Stop`] reasons.
///
/// The connectives differ because the causes do. A budget hand-off explains the budget; an operator
/// hand-off says the operator interrupted, which is why this call returned early at all — otherwise
/// a 40 s `Agent` call returning its `[subagent moved to background]` marker with no budget named
/// reads as the tool having broken.
#[must_use]
pub fn moved_text(spawn_id: &str, description: &str, promote: Duration, stop: Stop) -> String {
    let why = match stop {
        Stop::Budget => format!("is still running after {}s", promote.as_secs()),
        Stop::Operator => "is still running and the operator has sent a message".to_string(),
    };
    format!(
        "{PROMOTED_MARKER} The sub-agent (\"{description}\", spawn {spawn_id}) {why}, so it has \
         been moved to the background. It continues without you; its report will arrive as a \
         teammate notification attributed to this spawn. {}. Do not start this work again — wait \
         for the report.",
        match stop {
            Stop::Budget => "Answer the operator first",
            Stop::Operator => "Read the operator's message and carry on",
        }
    )
}

/// Which side of a [`race`] finished first.
pub enum Race<F: Future> {
    /// The work finished inside the budget.
    Finished(F::Output),
    /// The budget expired. The work is returned **suspended** — exactly where it was — so the
    /// caller can hand it to another executor without restarting it.
    Elapsed(Pin<Box<F>>),
}

/// Run `work` against a `budget`, returning whichever side finished first.
///
/// The future is boxed so it can be returned still-suspended: moving the box does not move the
/// future it points at, so a run handed over here resumes at the exact await it reached and never
/// restarts. That is the whole mechanism behind "the run continues detached".
///
/// Polling order matters: the work is polled before the timer, so a run that completes at the same
/// instant the budget expires is reported as finished — the lead keeps the result inline rather
/// than being told to wait for a report that is already in hand.
pub async fn race<F: Future>(work: F, budget: Duration) -> Race<F> {
    let mut work = Box::pin(work);
    let mut timer = Box::pin(after(budget));
    let finished = futures_util::future::poll_fn(|cx: &mut std::task::Context<'_>| {
        if let std::task::Poll::Ready(value) = work.as_mut().poll(cx) {
            return std::task::Poll::Ready(Some(value));
        }
        if let std::task::Poll::Ready(()) = timer.as_mut().poll(cx) {
            return std::task::Poll::Ready(None);
        }
        std::task::Poll::Pending
    })
    .await;
    match finished {
        Some(value) => Race::Finished(value),
        None => Race::Elapsed(work),
    }
}

/// A boxed, sendable run — the shape a run must take to be handed to another executor.
pub type RunFut<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// [`race`] for an already-boxed run, giving the **same box** back when the budget expires.
///
/// `race` boxes on the caller's behalf and returns `Pin<Box<F>>` on elapse, so racing a `RunFut`
/// through it would nest one box inside another at every stage a run is raced against. A promoted
/// run can cross two thresholds, so it keeps one box for its whole life instead.
pub async fn race_boxed<T>(mut work: RunFut<T>, budget: Duration) -> Result<T, RunFut<T>> {
    let mut timer = Box::pin(after(budget));
    let ready = futures_util::future::poll_fn(|cx: &mut std::task::Context<'_>| {
        // Work before timer, for the same reason `race` documents: a run that finishes at the
        // instant the budget expires is finished, not promoted.
        if let std::task::Poll::Ready(value) = work.as_mut().poll(cx) {
            return std::task::Poll::Ready(Some(value));
        }
        if timer.as_mut().poll(cx).is_ready() {
            return std::task::Poll::Ready(None);
        }
        std::task::Poll::Pending
    })
    .await;
    match ready {
        Some(value) => Ok(value),
        None => Err(work),
    }
}

/// Race `work` against **both** of §11.3's budgets, calling `on_hint` if the run outlives the hint.
///
/// The hint fires only when the run is still going after it, and the promote budget that follows is
/// the **remainder** of the run's time, not a fresh one. A second full budget would leave a run in
/// the foreground for `hint + promote`, which is not what "auto-promotes to background after 120 s"
/// says to anyone reading it.
pub async fn race_with_hint<F>(
    work: F,
    thresholds: Thresholds,
    on_hint: impl FnOnce(),
) -> Result<F::Output, RunFut<F::Output>>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    match race_with_watch(work, thresholds, on_hint, None).await {
        Ok(value) => Ok(value),
        Err((suspended, _)) => Err(suspended),
    }
}

/// **#797**: [`race_with_hint`] with a second, outranking signal — the operator spoke.
///
/// The budget alone bounds a foreground wait in *minutes*; the operator bounds it in *seconds*,
/// which is what §797 asks for. Without `watch` this is exactly [`race_with_hint`] (the quiet path
/// — an embedder with no queued-prompt channel pays nothing and sees no behavioural change), and
/// with it, a prompt arriving mid-run detaches the child and hands the lead to the message instead
/// of holding the lead inside a tool call that can run for hours.
///
/// `watch` is a **boxed** future because the caller builds it only sometimes: boxing is the one
/// way to carry "some future, or none" through a signature without a second monomorphised copy.
/// The operator arm is checked last, after the work, so a run that finishes at the same instant a
/// message arrives still keeps its result inline.
pub async fn race_with_watch<F>(
    work: F,
    thresholds: Thresholds,
    on_hint: impl FnOnce(),
    watch: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
) -> Result<F::Output, (RunFut<F::Output>, Stop)>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let boxed: RunFut<F::Output> = Box::pin(work);
    let Some(hint) = thresholds.hint else {
        return race_supervised(boxed, thresholds.promote, watch).await;
    };
    match race_supervised(boxed, hint, watch).await {
        // Finished inside the hint: the run never had to be told it was slow.
        Ok(value) => Ok(value),
        Err((suspended, Stop::Budget)) => {
            on_hint();
            race_supervised(suspended, thresholds.promote.saturating_sub(hint), None).await
        }
        // The operator outranks the hint: announcing "still running" would be telling the lead to
        // keep waiting for the very run it is being given back.
        Err((suspended, stop)) => Err((suspended, stop)),
    }
}

/// [`race_boxed`] plus the operator signal, reporting **which** arm fired.
///
/// `watch` is consumed once it fires (`Option::take`), so the same signal cannot be re-armed after
/// the caller has already been handed back — the hint stage passes `None` for exactly that reason.
async fn race_supervised<T>(
    mut work: RunFut<T>,
    budget: Duration,
    mut watch: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
) -> Result<T, (RunFut<T>, Stop)> {
    let mut timer = Box::pin(after(budget));
    let ready = futures_util::future::poll_fn(|cx: &mut std::task::Context<'_>| {
        // Work before the two signals, for the reason `race` documents.
        if let std::task::Poll::Ready(value) = work.as_mut().poll(cx) {
            return std::task::Poll::Ready(Ok(value));
        }
        if timer.as_mut().poll(cx).is_ready() {
            return std::task::Poll::Ready(Err(Stop::Budget));
        }
        if let Some(signal) = watch.as_mut() {
            if signal.as_mut().poll(cx).is_ready() {
                watch = None;
                return std::task::Poll::Ready(Err(Stop::Operator));
            }
        }
        std::task::Poll::Pending
    })
    .await;
    match ready {
        Ok(value) => Ok(value),
        Err(stop) => Err((work, stop)),
    }
}

/// **#797**: resolve once an operator prompt is waiting undelivered on `queue`.
///
/// `has_undelivered` rather than `len` — a prompt this turn already folded in is still queued until
/// the turn settles, and re-detaching on one of those would loop. `register_waker` is the same
/// [`crate::agent::PromptQueue`] seam #744 uses to make a blocked lead yield to the operator, so
/// here it does the same job for a blocked *tool call*.
pub async fn operator_spoke(queue: crate::agent::PromptQueue) {
    futures_util::future::poll_fn(|cx: &mut std::task::Context<'_>| {
        queue.register_waker(cx.waker());
        if queue.has_undelivered() {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    })
    .await;
}

/// Resolve once `delay` has elapsed.
///
/// Runtime-agnostic by construction: jack-core carries no executor (`jack-core/Cargo.toml` has tokio
/// only as a dev-dependency), so the timer is one detached thread sleeping once and waking one
/// [`AtomicWaker`] — the mechanism [`crate::tasks`]' `wait_for_task` already uses, with a single
/// sleep instead of a 20 ms poll because this budget is seconds, not milliseconds.
///
/// A zero delay must not spawn a thread: it is the one value a caller might reach by accident, and
/// it should cost nothing.
pub(crate) async fn after(delay: Duration) {
    if delay.is_zero() {
        return;
    }
    struct Alarm {
        fired: AtomicBool,
        waker: AtomicWaker,
        started: AtomicBool,
    }
    let alarm = Arc::new(Alarm {
        fired: AtomicBool::new(false),
        waker: AtomicWaker::new(),
        started: AtomicBool::new(false),
    });
    futures_util::future::poll_fn(|cx: &mut std::task::Context<'_>| {
        alarm.waker.register(cx.waker());
        if alarm.fired.load(Ordering::SeqCst) {
            return std::task::Poll::Ready(());
        }
        if !alarm.started.swap(true, Ordering::SeqCst) {
            let alarm = Arc::clone(&alarm);
            std::thread::spawn(move || {
                std::thread::sleep(delay);
                alarm.fired.store(true, Ordering::SeqCst);
                alarm.waker.wake();
            });
        }
        // Re-check after registering: the thread may already have fired between the first load and
        // the registration, and a `Pending` returned over a fired alarm would never wake.
        if alarm.fired.load(Ordering::SeqCst) {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU8;
    use std::time::Instant;

    #[test]
    fn the_thresholds_default_when_the_variables_are_unset() {
        assert_eq!(thresholds_from(None, None), Thresholds::DEFAULT);
        assert_eq!(
            Thresholds::DEFAULT.promote,
            Duration::from_secs(PROMOTE_SECS)
        );
        assert_eq!(
            Thresholds::DEFAULT.hint,
            Some(Duration::from_secs(HINT_SECS))
        );
    }

    #[test]
    fn a_positive_override_replaces_each_default() {
        assert_eq!(
            thresholds_from(Some("7"), None).promote,
            Duration::from_secs(7)
        );
        assert_eq!(
            thresholds_from(Some(" 30 "), None).promote,
            Duration::from_secs(30),
            "surrounding space is trimmed"
        );
        assert_eq!(
            thresholds_from(None, Some("1")).hint,
            Some(Duration::from_secs(1))
        );
    }

    #[test]
    fn garbage_zero_and_unparseable_keep_the_default() {
        // A bad override must never disarm the feature, and zero would promote every call at once.
        for raw in ["", "  ", "zero", "600x", "-5", "0", "0.5"] {
            let t = thresholds_from(Some(raw), Some(raw));
            assert_eq!(
                t.promote,
                Thresholds::DEFAULT.promote,
                "`{raw}` keeps promote"
            );
            assert_eq!(t.hint, Thresholds::DEFAULT.hint, "`{raw}` keeps hint");
        }
        // One axis bad must not disturb the other.
        let t = thresholds_from(Some("7"), Some("nope"));
        assert_eq!(t.promote, Duration::from_secs(7));
        assert_eq!(t.hint, Some(Duration::from_secs(HINT_SECS)));
    }

    /// A hint at or after the threshold *is* the promotion, so it is dropped rather than announced
    /// alongside it.
    #[test]
    fn a_hint_at_or_after_the_threshold_is_dropped() {
        assert_eq!(thresholds_from(Some("10"), Some("10")).hint, None);
        assert_eq!(thresholds_from(Some("10"), Some("11")).hint, None);
        assert_eq!(
            thresholds_from(Some("10"), Some("9")).hint,
            Some(Duration::from_secs(9))
        );
    }

    #[tokio::test]
    async fn the_timer_fires_without_an_executor() {
        let started = Instant::now();
        after(Duration::from_millis(20)).await;
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(15),
            "fired early: {elapsed:?}"
        );
        assert!(elapsed < Duration::from_secs(2), "fired late: {elapsed:?}");
    }

    #[tokio::test]
    async fn a_zero_delay_is_taken_without_spinning() {
        let started = Instant::now();
        after(Duration::ZERO).await;
        assert!(
            started.elapsed() < Duration::from_millis(50),
            "a zero delay must be immediate"
        );
    }

    /// The core promise: work that finishes inside the budget is returned as its value.
    #[tokio::test]
    async fn work_inside_the_budget_is_finished() {
        let race = race(async { 7u8 }, Duration::from_secs(5)).await;
        match race {
            Race::Finished(value) => assert_eq!(value, 7),
            Race::Elapsed(_) => panic!("the work finished immediately"),
        }
    }

    /// And the one that matters for promotion: work that outlives the budget comes back
    /// **suspended but intact**, and resuming it continues from where it stopped rather than
    /// starting over. The counter is the witness — a restarted future would run it from zero.
    #[tokio::test]
    async fn work_past_the_budget_is_returned_suspended_and_resumes_where_it_stopped() {
        let polls = Arc::new(AtomicU8::new(0));
        let counter = Arc::clone(&polls);
        let work = async move {
            counter.fetch_add(1, Ordering::SeqCst);
            after(Duration::from_millis(300)).await;
            counter.fetch_add(1, Ordering::SeqCst);
            "done"
        };
        match race(work, Duration::from_millis(20)).await {
            Race::Finished(_) => panic!("the work should not have finished inside 20 ms"),
            Race::Elapsed(suspended) => {
                assert_eq!(
                    polls.load(Ordering::SeqCst),
                    1,
                    "the future must have started exactly once before the hand-off"
                );
                // Resume exactly what `race` gave back: the second half runs, the first does not.
                assert_eq!(suspended.await, "done");
                assert_eq!(
                    polls.load(Ordering::SeqCst),
                    2,
                    "resuming must continue the same run, not restart it"
                );
            }
        }
    }

    /// A run finishing at the same instant the budget expires is reported as finished: the work is
    /// polled first, so the lead keeps the result inline instead of being told to wait for a report
    /// that is already in hand.
    #[tokio::test]
    async fn a_ready_future_wins_against_a_zero_budget() {
        match race(async { "now" }, Duration::ZERO).await {
            Race::Finished(value) => assert_eq!(value, "now"),
            Race::Elapsed(_) => panic!("a ready future must win even with a zero budget"),
        }
    }

    #[test]
    fn the_hint_and_the_promotion_name_the_run_and_the_threshold() {
        let hint = hint_text("find the bug", Duration::from_secs(120));
        assert!(hint.contains("find the bug"), "{hint}");
        assert!(hint.contains("120s"), "{hint}");
        assert!(
            !hint.contains(PROMOTED_MARKER),
            "a hint must not read as a promotion: {hint}"
        );

        let promoted = promoted_text("id-1", "find the bug", Duration::from_secs(120));
        assert!(promoted.starts_with(PROMOTED_MARKER), "{promoted}");
        assert!(promoted.contains("id-1"), "{promoted}");
        assert!(promoted.contains("find the bug"), "{promoted}");
        assert!(
            promoted.contains("Do not start this work again"),
            "the lead must be told not to duplicate the work: {promoted}"
        );
    }
}
