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
use jack_provider::ProviderError;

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

/// #797: the tool result a **continuation** that outlived its budget returns.
///
/// The same contract as [`promoted_text`] — the work continues without the lead, the reply arrives
/// on the report channel, and the lead must not re-send what it already sent — but this one is a
/// `SendMessage` to a name, so the way to reach the child again is by name rather than by a spawn
/// id.
#[must_use]
pub fn detached_continuation_text(name: &str, budget: Duration) -> String {
    format!(
        "{PROMOTED_MARKER} The sub-agent \"{name}\" is still working on the message after {}s, so the \
         continuation has been moved to the background. It keeps running without you and its reply \
         will arrive as a teammate notification attributed to this continuation. Do not send the \
         message again — wait for the reply.",
        budget.as_secs()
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
    let boxed: RunFut<F::Output> = Box::pin(work);
    let Some(hint) = thresholds.hint else {
        return race_boxed(boxed, thresholds.promote).await;
    };
    match race_boxed(boxed, hint).await {
        // Finished inside the hint: the run never had to be told it was slow.
        Ok(value) => Ok(value),
        Err(suspended) => {
            on_hint();
            race_boxed(suspended, thresholds.promote.saturating_sub(hint)).await
        }
    }
}

/// #797: an operator prompt arriving is the **other** reason a foreground run stops being
/// foreground.
///
/// The promote budget alone is blind to what the operator is doing: on 2026-12-22 a lead sat inside
/// one foreground `Agent` call for 2 h 23 min while a stop request typed at 10:40 stayed "queued —
/// the model sees it at the next tool call". There was no next tool call. A message the operator
/// typed is a reason to hand the lead back its turn *now*, not in 120 s, so it joins the budget as a
/// second detachment trigger.
///
/// Asked "is an operator prompt waiting that no agent has delivered yet", NOT compared against a
/// snapshot of the queue: the `delivered` marks already tell the two cases apart. A prompt folded
/// before the spawn is marked, so it stays put; one typed during the run is unmarked, so it fires
/// at once. A baseline snapshot gets this wrong twice over -- it misses a prompt typed while the
/// model was still producing the `Agent` call (the prompt is already in the queue when the spawn
/// snapshots, so it never fires), and it reads a folded prompt as new.
pub struct OperatorWatch {
    queue: crate::agent::PromptQueue,
}

impl OperatorWatch {
    /// Watch a queue for an operator prompt that has not been delivered to any agent yet.
    #[must_use]
    pub fn new(queue: crate::agent::PromptQueue) -> Self {
        Self { queue }
    }

    /// Is such a prompt waiting? See the type doc for why a delivered mark, not a snapshot.
    #[must_use]
    fn fired(&self) -> bool {
        self.queue.has_undelivered_operator()
    }
}

/// Why a foreground run was taken out of the foreground.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detach {
    /// The promote budget expired with nothing said.
    Budget,
    /// The operator typed something while the run was in the foreground.
    Operator,
}

/// Which side of [`race_preempted`] fired.
enum Shot<T> {
    Done(T),
    Preempt,
    Elapsed,
}

/// [`race_boxed`] against an [`OperatorWatch`] as well as the budget.
///
/// The run is polled **first** for the reason [`race_boxed`] documents, and the operator condition
/// before the timer: a prompt arriving at the same instant the budget expires is attributed to the
/// operator, which is the more informative of the two reasons. Both arms hand the **same untaken
/// box** back, so a caller adopting it continues the run where it stands whichever fired.
///
/// A `None` watch is exactly [`race_boxed`] — no second poll source, so a runner with no queue pays
/// nothing for this.
pub async fn race_preempted<T>(
    mut work: RunFut<T>,
    budget: Duration,
    watch: Option<&OperatorWatch>,
) -> Result<T, (RunFut<T>, Detach)> {
    let mut timer = Box::pin(after(budget));
    let shot = futures_util::future::poll_fn(|cx: &mut std::task::Context<'_>| {
        if let std::task::Poll::Ready(value) = work.as_mut().poll(cx) {
            return std::task::Poll::Ready(Shot::Done(value));
        }
        if let Some(watch) = watch {
            // Registered every poll, so a prompt enqueued mid-wait re-polls this future instead of
            // waiting out the timer.
            watch.queue.register_waker(cx.waker());
            if watch.fired() {
                return std::task::Poll::Ready(Shot::Preempt);
            }
        }
        if timer.as_mut().poll(cx).is_ready() {
            return std::task::Poll::Ready(Shot::Elapsed);
        }
        std::task::Poll::Pending
    })
    .await;
    match shot {
        Shot::Done(value) => Ok(value),
        Shot::Preempt => Err((work, Detach::Operator)),
        Shot::Elapsed => Err((work, Detach::Budget)),
    }
}

/// [`race_with_hint`] with an [`OperatorWatch`] as a third source, for the #797 spawn hand-off.
///
/// The hint is only ever announced on the budget crossing: a run the operator preempted left the
/// foreground just as early as one that finished, so "it will move to the background after 120 s"
/// would be stale by the time the lead read it.
pub async fn race_preempted_with_hint<F: Future + Send + 'static>(
    work: F,
    thresholds: Thresholds,
    watch: Option<&OperatorWatch>,
    on_hint: impl FnOnce(),
) -> Result<F::Output, (RunFut<F::Output>, Detach)>
where
    F::Output: Send + 'static,
{
    let boxed: RunFut<F::Output> = Box::pin(work);
    let Some(hint) = thresholds.hint else {
        return race_preempted(boxed, thresholds.promote, watch).await;
    };
    match race_preempted(boxed, hint, watch).await {
        Ok(value) => Ok(value),
        // The operator spoke inside the hint window: say nothing, just hand it over.
        Err((suspended, Detach::Operator)) => Err((suspended, Detach::Operator)),
        Err((suspended, Detach::Budget)) => {
            on_hint();
            race_preempted(suspended, thresholds.promote.saturating_sub(hint), watch).await
        }
    }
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

/// Shared state between the worker polling a run and the future the lead awaits (#921).
struct Slot<T> {
    out: std::sync::Mutex<Option<T>>,
    work: std::sync::Mutex<Option<RunFut<T>>>,
    /// Set once the first poll has RETURNED (see the comment at its store).
    entered: AtomicBool,
    /// Woken when `entered` flips, so the caller need not spin for it.
    enter_waker: AtomicWaker,
    fallback: AtomicBool,
    /// Set by [`Abandon`]'s drop: the worker must stop at its next opportunity.
    abandoned: AtomicBool,
    /// #797 N1: cleared at the STORE, on the worker, before the result is published.
    ///
    /// This lived in [`Abandon`] and only the lead's poll disarmed it, so a drop between the
    /// worker's store and the lead's next poll found it still armed and cancelled a token
    /// belonging to a helper that had already finished — the runner reads `is_cancelled()`
    /// afterwards and recorded a completed helper `Cancelled`. Disarming at the store closes that
    /// window: after it, the only thing a drop can still do is set `abandoned`, which is true
    /// anyway. It is in `Slot` and not in `Abandon` because the worker has no `Abandon`.
    armed: AtomicBool,
    waker: AtomicWaker,
    /// #921 review (2): the waker of the poll **in flight** on the worker, registered there.
    ///
    /// `waker` above is the lead's own, and the worker is not parked on it — it sits inside
    /// `block_on` polling the run. With no token there is nothing else to reach the worker with, so
    /// a run parked on a future that never wakes kept its thread for ever. Waking the run's own
    /// waker makes `block_on` re-poll, the poll sees `abandoned` and returns, and the run is dropped.
    work_waker: AtomicWaker,
}

/// #921: stop a run on the way out. Dropping the returned future is how a torn-down turn, an Esc
/// and a `ctrl+k` abort reach the run — before this issue, dropping the future stopped the child
/// because the child *was* the future on the caller's stack. A worker keeps polling regardless, so
/// without this a cancelled helper would go on editing files.
///
/// The child's own token stops the round **in flight** (`Bash` kills its process group), and
/// `abandoned` stops the next poll and drops the run at the worker's next opportunity. A future that
/// is *taken* by `adopt` is not dropped and so is not abandoned: it has merely changed executor.
struct Abandon<T> {
    slot: Arc<Slot<T>>,
    token: Option<crate::tasks::CancelToken>,
}

impl<T> Drop for Abandon<T> {
    fn drop(&mut self) {
        self.slot.abandoned.store(true, Ordering::SeqCst);
        // #921 review (1): only while ARMED. The returned future is dropped on the way out of a
        // normal finish too — `poll_fn` is dropped after it has gone `Ready` — so cancelling here
        // unconditionally cancelled a token belonging to a child that had finished all its work.
        // The runner reads `is_cancelled()` after that drop, so every completed helper was recorded
        // `Cancelled` (and a helper kept for `continue_named` could not take another round). A
        // disarmed drop leaves the token alone; only a real stop cancels.
        // #797 N1: the flag is the SLOT's, and the worker clears it at the store, so a drop during
        // window between that store and the lead's next poll is a finish too.
        if self.slot.armed.load(Ordering::SeqCst) {
            if let Some(token) = &self.token {
                token.cancel();
            }
        }
        self.slot.waker.wake();
        // #921 review (2): reach the worker too. `slot.waker` is the LEAD's waker and the worker is
        // not parked on it — it is inside `block_on`, parked on the run's own waker. With no token
        // nothing else can wake it, so a run suspended on a future that never wakes kept its thread
        // for ever. This re-polls the run, its poll sees `abandoned` and returns, and the run drops.
        self.slot.work_waker.wake();
    }
}

impl<T> Abandon<T> {
    /// A run that has returned is not being abandoned, so its token stays uncancelled.
    fn disarm(&self) {
        self.slot.armed.store(false, Ordering::SeqCst);
    }
}

/// #921: poll a run on a thread of its own, so the lead's own poll never enters it.
///
/// The race above can only hand a run back while **the lead is polling** — and a run whose body
/// blocks (the wire's own `recv()`, a `Bash` sitting in `try_wait`) never returns to the runtime, so
/// neither the timer arm nor the operator arm is ever reached and the lead is frozen for the whole
/// command. Moving the poll itself off the lead's thread is what makes those arms reachable: this
/// future returns `Pending` on the first poll and wakes when the worker is done, so what the lead
/// waits on is a waker, never the child's stack.
///
/// The run is expected to pair its **child with the outcome** ([`catch_panics`] is what makes that
/// safe), because the foreground path records a named spawn after the report and the detach path
/// hands the child to the dispatcher — the child must outlive the run either way.
///
/// A worker thread that cannot be started falls back to an inline poll, so the only cost of the
/// fallback is the very blocking this issue is about — never a lost run.
pub fn off_thread<T>(
    work: RunFut<T>,
    token: Option<crate::tasks::CancelToken>,
) -> impl Future<Output = T>
where
    T: Send + 'static,
{
    /// How long the caller waits for the run to be OPENED before it hands its own turn back. The
    /// first poll returns in microseconds for a child that reaches its provider immediately, so this
    /// is a ceiling, not a cost: only a first poll that blocks (a `Bash` in `try_wait`) spends it,
    /// and it is bounded so such a child still hands the lead its turn.
    const OPEN_WAIT: Duration = Duration::from_millis(100);
    let slot = Arc::new(Slot::<T> {
        out: std::sync::Mutex::new(None),
        work: std::sync::Mutex::new(Some(work)),
        entered: AtomicBool::new(false),
        enter_waker: AtomicWaker::new(),
        fallback: AtomicBool::new(false),
        abandoned: AtomicBool::new(false),
        armed: AtomicBool::new(true),
        waker: AtomicWaker::new(),
        work_waker: AtomicWaker::new(),
    });
    // The run may reach `tokio::spawn` (a named continuation does), so the worker needs a runtime —
    // the same current-thread shape the background dispatcher uses. `enable_all` is not optional: a
    // run polled inline used to inherit the caller's runtime, and that is where its timer driver
    // came from — without one here, any child that awaits `tokio::time` never wakes.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok();
    // A current-thread runtime drives only the futures `block_on` polls; what the child hands to
    // `tokio::spawn` (a named continuation, a background `Bash`, a memory commit) would then be
    // dropped with this runtime and never run. Entering the SESSION's handle means those spawns land
    // on the session's own runtime and outlive the child, exactly as they did while the child was
    // polled on the lead's thread. `None` when the caller is outside a runtime, which is the only
    // case where the worker's own runtime has to serve.
    let handle = tokio::runtime::Handle::try_current().ok();
    // #921: `peer_origin` and the child-bound test window are **thread-local**, so a run moved to a
    // worker would read `Operator` (and authorise a tool nothing should have authorised, #419) and
    // would not see the caller's cap override. Both are captured here, on the caller's thread, and
    // installed on the worker before the run is polled for the first time. Taking them up front
    // rather than in the worker is the point: by then the calling frame is gone.
    // #921 review (5): `capture()` answers `None` for "no scope on this thread", which
    // `enter_captured` reads as `UntrustedPeer` — fail-closed, and right for a pool worker, but the
    // caller HERE is a live turn, and an ordinary operator turn with no latch holds no scope. Read
    // without the fallback, every helper spawned by a clean operator turn landed on the strictest
    // origin and was refused anything outside the workspace. `current_origin()` is what the rest of
    // the turn reads on this thread, so it is the honest answer for a caller that is a turn.
    //
    // #797 N2: that fallback is only as good as its callers. `current_origin()` reads whatever the
    // CALLING thread happens to hold, so if a caller ever reaches `off_thread` on a thread that is
    // not a turn — a pool worker, a timer, a plain `thread::spawn` — the helper inherits that
    // thread's origin, up to and including `Operator`, and can be authorised for tools the run had
    // no claim to (#419). It never fails closed on its own. The safety therefore rests on **every
    // caller installing a scope** on its thread before it spawns: with a scope installed `capture()`
    // answers and the fallback is not reached at all. A new call site that cannot promise a turn
    // must install one, or take the strict reading deliberately.
    let captured = jack_perm::peer_origin::capture().or_else(|| {
        Some((
            jack_perm::peer_origin::current_origin(),
            jack_perm::peer_origin::UntrustedText::default(),
        ))
    });
    #[cfg(test)]
    let window = crate::child_bound::test_env::held();
    #[cfg(not(test))]
    let window = false;
    // Started HERE rather than on the first poll, so the child is already being driven: the lead's
    // first poll then only waits on a waker, never on the child's own stack.
    let started = match runtime {
        Some(runtime) => {
            let worker = Arc::clone(&slot);
            std::thread::Builder::new()
                .name("jack-child".to_owned())
                .spawn(move || {
                    // #921: installed on the worker BEFORE the first poll, so the child's very
                    // first tool call already reads the lead's latch rather than `Operator`.
                    let _scope = jack_perm::peer_origin::enter_captured(captured);
                    // Held across the whole run, so every `tokio::spawn` the child makes lands on
                    // the session runtime instead of dying with this worker's own.
                    let _session = handle.as_ref().map(tokio::runtime::Handle::enter);
                    if window {
                        // #921: the cap override is a thread-local window, so the worker must hold
                        // it too — otherwise the child reads the shipped defaults and runs to its
                        // safety valve instead of the bound under test.
                        #[cfg(test)]
                        crate::child_bound::test_env::mark_held();
                    }
                    let Some(work) = worker.work.lock().ok().and_then(|mut held| held.take())
                    else {
                        return;
                    };
                    let mut work = Box::pin(work);
                    let mut first = true;
                    runtime.block_on(futures_util::future::poll_fn(
                        |cx: &mut std::task::Context<'_>| {
                            // #921 review (3): `block_on` ENTERS THE WORKER'S OWN runtime, which
                            // shadows the `_session` guard held for the thread body — so a
                            // `tokio::spawn` the run makes lands on this worker and is dropped with
                            // it. Entering the session handle around the poll itself puts it back
                            // for exactly the window the run is executing in.
                            let _session = handle.as_ref().map(tokio::runtime::Handle::enter);
                            // #921 review (2): keep the in-flight waker where the drop can reach
                            // it. `block_on` parks on THIS waker, so waking it is the only way to
                            // re-poll a run that suspended on a future which never wakes.
                            worker.work_waker.register(cx.waker());
                            let polled = work.as_mut().poll(cx);
                            // #921: the run counts as OPENED once its first poll has RETURNED —
                            // not as it begins. Beginning is not enough: a preemption at that
                            // point would hand over a run that had not yet reached its provider,
                            // and a re-dispatch would then open it a second time.
                            if first {
                                first = false;
                                worker.entered.store(true, Ordering::SeqCst);
                                worker.enter_waker.wake();
                            }
                            if let std::task::Poll::Ready(pair) = polled {
                                // #797 N1: disarm BEFORE publishing, so that from here on a drop
                                // is a finish. Doing it after the store would leave the very
                                // window this fixes: stored but not yet disarmed.
                                worker.armed.store(false, Ordering::SeqCst);
                                if let Ok(mut held) = worker.out.lock() {
                                    *held = Some(pair);
                                }
                                return std::task::Poll::Ready(());
                            }
                            // #921: a dropped run stops HERE — the poll in flight has already been
                            // asked to stop through the child's token; this ends the loop before
                            // the next round can start, and the boxed run is dropped below.
                            if worker.abandoned.load(Ordering::SeqCst) {
                                return std::task::Poll::Ready(());
                            }
                            std::task::Poll::Pending
                        },
                    ));
                    drop(work);
                    worker.waker.wake();
                })
                .map(|_| ())
                .map_err(|_| ())
        }
        // No runtime either: the run is untouched in the slot, so the inline path below takes it.
        None => Err(()),
    };
    // A refused start leaves the run in the slot and it is polled inline by the caller.
    if started.is_err() {
        slot.fallback.store(true, Ordering::SeqCst);
    }
    // #921: dropping this future is how Esc, ctrl+k and a torn-down turn reach the child. Moved into
    // the closure so it lives exactly as long as the future does — and NOT dropped when `adopt`
    // takes the future over, which is why handing a run to another executor is not a stop.
    let abandon = Abandon {
        slot: Arc::clone(&slot),
        token,
    };
    let mut waited = false;
    futures_util::future::poll_fn(move |cx: &mut std::task::Context<'_>| {
        let _guard = &abandon;
        if let Some(out) = slot.out.lock().ok().and_then(|mut out| out.take()) {
            // The run has returned, so this is a finish, not a stop.
            abandon.disarm();
            return std::task::Poll::Ready(out);
        }
        if slot.fallback.load(Ordering::SeqCst) {
            // Nothing is on a worker: poll it here, exactly as it was before this issue.
            let polled = slot
                .work
                .lock()
                .ok()
                .and_then(|mut held| held.as_mut().map(|work| work.as_mut().poll(cx)));
            return match polled {
                Some(std::task::Poll::Ready(pair)) => {
                    abandon.disarm();
                    std::task::Poll::Ready(pair)
                }
                _ => std::task::Poll::Pending,
            };
        }
        slot.waker.register(cx.waker());
        // Re-check after registering: the worker may already be done, and a `Pending` over a filled
        // slot would never be woken.
        if let Some(out) = slot.out.lock().ok().and_then(|mut out| out.take()) {
            abandon.disarm();
            return std::task::Poll::Ready(out);
        }
        // #921 review (6): wait for the run to be OPENED, but at most ONCE per spawn. This used to
        // park the session's own executor for up to `OPEN_WAIT` on EVERY poll until the first poll
        // returned, so a child whose first call blocks for minutes cost 100 ms per wake on the
        // lead's thread. The worker drives the run regardless, so only the first hand-over needs the
        // open guaranteed — after that a bare `Pending` is answered by the worker's wake, not a clock.
        if !waited {
            waited = true;
            if !slot.entered.load(Ordering::SeqCst) {
                let deadline = std::time::Instant::now() + OPEN_WAIT;
                while !slot.entered.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                    std::thread::park_timeout(Duration::from_millis(2));
                }
            }
        }
        std::task::Poll::Pending
    })
}

/// Run `work`, turning a panic in it into an ordinary [`ProviderError::Panicked`].
///
/// A child's run is polled off the lead's thread (#921), where an unwind can no longer travel up the
/// lead's own stack and end its turn. Catching **per poll** is what lets that happen: a child's
/// state is not `UnwindSafe`, so `catch_unwind` cannot wrap the `.await`, but it can wrap each poll
/// — the future is dropped once it has unwound, and the caller's frame, which owns the child,
/// carries on and still hands it back.
pub fn catch_panics<F>(work: F) -> impl Future<Output = Result<F::Output, ProviderError>>
where
    F: Future,
{
    let mut work = Box::pin(work);
    let mut caught = false;
    futures_util::future::poll_fn(move |cx: &mut std::task::Context<'_>| {
        if caught {
            return std::task::Poll::Ready(Err(ProviderError::Panicked("panic".to_owned())));
        }
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work.as_mut().poll(cx))) {
            Ok(std::task::Poll::Ready(value)) => std::task::Poll::Ready(Ok(value)),
            Ok(std::task::Poll::Pending) => std::task::Poll::Pending,
            Err(payload) => {
                caught = true;
                std::task::Poll::Ready(Err(ProviderError::Panicked(panic_text(&payload))))
            }
        }
    })
}

/// The payload a panic carried, as text. A payload in neither form `panic!` produces reads `panic`.
fn panic_text(payload: &Box<dyn std::any::Any + Send>) -> String {
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
        .unwrap_or_else(|| "panic".to_owned())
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

    /// #921: dropping the future is how Esc, `ctrl+k` and a torn-down turn reach a child that no
    /// longer shares the lead's stack. Before this issue the child WAS the future, so a drop stopped
    /// it for free; a worker keeps polling regardless, and without [`Abandon`] a cancelled helper
    /// would go on editing files.
    ///
    /// Two claims, both required: the child's token is cancelled (the round in flight is killed) and
    /// the run stops being polled (no next round starts). The counter is the witness — only the
    /// second claim can be seen at all, and a token cancel alone would leave the run running.
    #[tokio::test]
    async fn dropping_the_future_stops_the_run_on_the_worker() {
        let token = crate::tasks::CancelToken::new();
        let polls = Arc::new(AtomicU8::new(0));
        let counter = Arc::clone(&polls);
        let work: RunFut<()> = Box::pin(async move {
            loop {
                counter.fetch_add(1, Ordering::SeqCst);
                after(Duration::from_millis(2)).await;
            }
        });
        let mut fut = Box::pin(off_thread(work, Some(token.clone())));
        // One poll: this is what opens the run on the worker.
        futures_util::future::poll_fn(|cx| {
            let _ = std::future::Future::poll(fut.as_mut(), cx);
            std::task::Poll::Ready(())
        })
        .await;
        // Let it run a few rounds, so "stopped" below is measured against a run that was really
        // going rather than one that had not started yet.
        std::thread::sleep(Duration::from_millis(50));
        let before = polls.load(Ordering::SeqCst);
        assert!(before >= 2, "the run never started on the worker: {before}");

        drop(fut);
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            token.is_cancelled(),
            "the drop must cancel the child's token — a round already in flight is stopped by it"
        );
        let after_drop = polls.load(Ordering::SeqCst);
        // A round polled between the drop and the worker's next check can add one; a run still
        // going adds one every 2 ms, so 100 ms of silence is decisive.
        assert!(
            after_drop <= before + 2,
            "the run went on being polled after the drop ({before} -> {after_drop}), so a cancelled \
             helper would keep working"
        );
    }

    /// #921 review (2): with no token the drop wakes only the CALLER's waker, which the worker is
    /// not parked on — so a run sitting on a future that never wakes keeps its thread for ever.
    /// The row above cannot see this: its run re-polls every 2 ms by itself.
    ///
    /// The witness is a drop flag INSIDE the run, set only when the run itself is dropped. The run
    /// parks on `pending()`, so nothing but the worker can ever wake it.
    #[tokio::test]
    async fn a_dropped_run_with_no_token_is_stopped_without_waiting_for_the_child() {
        let dropped = Arc::new(AtomicBool::new(false));
        struct Flag(Arc<AtomicBool>);
        impl Drop for Flag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let flag = Flag(Arc::clone(&dropped));
        let work: RunFut<()> = Box::pin(async move {
            let _flag = flag;
            std::future::pending::<()>().await;
        });
        // No token at all: `Abandon` has nothing to cancel, so only a waker of the worker's own
        // can reach it.
        let mut fut = Box::pin(off_thread(work, None));
        futures_util::future::poll_fn(|cx| {
            let _ = std::future::Future::poll(fut.as_mut(), cx);
            std::task::Poll::Ready(())
        })
        .await;
        std::thread::sleep(Duration::from_millis(50));
        drop(fut);
        let deadline = Instant::now() + Duration::from_millis(100);
        while !dropped.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            dropped.load(Ordering::SeqCst),
            "the run was still parked after the drop: with no token the worker is never woken, so \
             a child that suspends on a future that does not wake holds its thread for ever"
        );
    }

    /// #797 N1: the run can finish on the worker and store its result while the lead has not yet
    /// polled again. A drop during that window is a FINISHED helper, not a stop — but the disarm lived
    /// only in the lead's poll, so such a drop still found the guard armed and cancelled the token,
    /// and the runner read `is_cancelled()` afterwards and recorded a completed helper `Cancelled`.
    ///
    /// The window is only reachable when nothing polls between the store and the drop, which is
    /// exactly what a detached turn's teardown does. The fix is to disarm on the WORKER at the
    /// store, so this row takes the result away without ever polling it.
    #[tokio::test]
    async fn a_drop_after_the_worker_stored_the_result_does_not_cancel_it() {
        let token = crate::tasks::CancelToken::new();
        let returned = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&returned);
        let work: RunFut<u8> = Box::pin(async move {
            flag.store(true, Ordering::SeqCst);
            7u8
        });
        let fut = Box::pin(off_thread(work, Some(token.clone())));
        // The worker is started at construction, so the run finishes and is stored without a poll
        // of ours. Wait for the run body, then a short beat for the store that follows it in the
        // same poll closure.
        let deadline = Instant::now() + Duration::from_millis(500);
        while !returned.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            returned.load(Ordering::SeqCst),
            "the run never finished on the worker"
        );
        std::thread::sleep(Duration::from_millis(20));

        // No poll first: take the finished run away exactly as a torn-down turn would.
        drop(fut);
        assert!(
            !token.is_cancelled(),
            "the helper had already finished and stored its result, so the drop must not cancel it \
             — the runner reads `is_cancelled()` and records a completed helper as `Cancelled`"
        );
    }

    /// #921 review (3): a run may reach `tokio::spawn`. `Runtime::block_on` enters its own runtime,
    /// so inside the run `Handle::current()` is the WORKER's — a task spawned there dies with it
    /// when the run returns. Entering the session handle only around the thread body is shadowed by
    /// `block_on`'s own enter, which is why this needs the session handle inside the poll closure.
    #[tokio::test]
    async fn a_task_the_run_spawns_outlives_the_run() {
        let done = Arc::new(AtomicBool::new(false));
        let worker_done = Arc::clone(&done);
        let work: RunFut<u8> = Box::pin(async move {
            tokio::spawn(async move {
                after(Duration::from_millis(50)).await;
                worker_done.store(true, Ordering::SeqCst);
            });
            // Return at once: a spawn that did not leave the worker's runtime is dropped here.
            7
        });
        assert_eq!(off_thread(work, None).await, 7);
        // Yield to the SESSION's runtime instead of blocking on it. The spawned task belongs there
        // now, and a `#[tokio::test]` runtime is current-thread: a `std::thread::sleep` in this
        // loop blocks the only thing that could drive the task, so its timer never fires and the
        // assertion fails on a machine where the 300 ms simply ran out. Awaiting drives it — and
        // keeps the test honest, since a task wrongly left on the worker's own runtime would still
        // never run here.
        for _ in 0..60 {
            if done.load(Ordering::SeqCst) {
                break;
            }
            after(Duration::from_millis(10)).await;
        }
        assert!(
            done.load(Ordering::SeqCst),
            "the spawned task never finished: it was left on the worker's runtime and dropped with \
             it, exactly as a named continuation or a background command would be"
        );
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
