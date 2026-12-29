//! #612 Stage 3 (RFC #609 §8) — N workers over one persisted graph.
//!
//! Stage 1 made the claim a **compare-and-swap** rather than a mutex: `claim` is an exclusive
//! create, so the kernel decides which worker wins a row and no lock manager, daemon or extra
//! dependency is needed. That is what makes N workers possible with no redesign, and this module is
//! the loop that turns it on. §8 states the constraint the loop has to keep: the graph is the
//! single universal substrate, so there is no second "mode" behind a flag — one worker and many
//! workers run the *same* code, and one worker is simply that loop with nothing to contend with.
//!
//! ## Why no worker ever retries a claim
//!
//! A lost CAS is ordinary, not an error: every worker but one is told `AlreadyClaimed` on each row
//! it attempts, and the loop moves on. A retry loop here would be worse than wasteful — it would
//! turn a fair race into a spin, and (the reason it is avoided outright) it would let a broken CAS
//! hide, because two workers "retrying" would each eventually win and the second execution would
//! read as ordinary scheduling instead of as a defect. One attempt per row per worker, so the
//! attempt arithmetic is itself the evidence that the store decided who ran.
//!
//! ## Why the store clock is injected
//!
//! `claims.rs` never reads a system clock: expiry is decided by the `now_ms` the caller passes, so
//! a worker whose clock runs fast cannot expire a live peer's lease. The same discipline continues
//! here — [`Pace`] is the *only* place this module asks what time it is, and a test hands in a
//! virtual clock so the heartbeat and the expiry boundary are exercised at exact millisecond
//! resolution with no `sleep` deciding the verdict.
//!
//! ## The lease that is lost mid-execution
//!
//! A lease can be swept while its holder is still working: the holder stops heartbeating (a
//! stalled thread, a slow tool) and [`Claims::sweep`] reclaims the row for someone else. Detecting
//! that is possible — the next heartbeat is refused with `NotHolder` — but *undoing* the work is
//! not: an execution is an opaque closure, and there is no cancellation in safe Rust. So this
//! module takes the only honest option: on the first refused heartbeat it stops renewing, throws
//! the result away rather than recording it, and reports the row as [`Outcome::Lost`]. It never
//! writes the row's new state — that would overwrite the new holder's record, which is exactly the
//! double execution the whole design exists to prevent.
//!
//! ## The §9 measurement
//!
//! §9 compares the engine at N > 1 workers against one worker on **steps / tokens / cost per
//! task**, and that comparison is worth nothing unless both sides are the same instrument. So
//! nothing here asks how many workers it has: the executor returns what one subtask spent, and
//! [`Pool::run`] sums those rows wherever the workers produced them. The single-worker figure is
//! therefore the *same* arithmetic over a one-thread pool rather than a second path that could
//! drift from it, and a report whose per-task rows do not add up to its own totals is a defect the
//! caller can see instead of one it has to trust.
//!
//! Steps and tokens are what the executor reports, because only it sees the model calls. Cost is
//! carried the same way and is never derived here: this tree has no pricing table (the same gap
//! `jack-tui`'s `total_cost_usd` records), so a price computed from tokens would be a fabrication
//! in a cost column rather than a measurement of one.
//!
//! ## Resuming an interrupted run
//!
//! A killed pool leaves two things behind. In the claim directory, one file per subtask that was
//! in flight, carrying its holder's token, pid and expiry. In the journal, a `running` record for
//! every row a worker won and a `done`/`open`/`exhausted` record for every row it finished — so
//! the rows carrying a `running` record and nothing after it are exactly the work the kill cut
//! short.
//!
//! A resumed run sweeps once, on the store clock, before any worker starts, and the two cases part
//! there. A lease that has **expired** belongs to a worker that is gone: the sweep drops the file
//! and the row is recorded `open`, so a worker in this run claims it and executes it — once, under
//! a new token. A lease that has **not** expired may still belong to a live worker in another
//! process: the sweep leaves it, every worker here is refused `AlreadyClaimed` and moves on, and
//! the row is not executed a second time. Either way the row ends the resume with exactly one
//! holder — reclaimed by this run, or still held by the run that owns it.
//!
//! What this loop deliberately does not do is decide *which* rows to offer a resumed run. The
//! planner replays the journal, drops what is already `done`, and passes the rest; a completed row
//! leaves no claim file, so the CAS would hand it out again quite happily. That filter is the
//! planner's, exactly as choosing the rows in the first place is.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::claims::{
    retry_state_for, ClaimError, Claims, Failure, Lease, DEFAULT_HEARTBEAT_MS, DEFAULT_LEASE_MS,
};
use crate::{GraphError, GraphEvent, Journal, NodeState};

/// The size a pool gets when nothing asks for more: one worker.
///
/// One, and the default is load-bearing rather than a placeholder: at one worker there is nothing
/// to contend with, so the loop behaves exactly as today's single-worker path and asking for more
/// is the only thing that changes it.
///
/// Since #609 there is **no on/off switch behind this**. Whether the graph pilot runs is decided
/// once in `jack-core`'s `planner::GraphSwitch` (from `JACK_GRAPH`); this constant is only the size
/// a pool gets when nothing asks for more. A pool constructed directly may set any size up to
/// [`MAX_WORKERS`] with [`Pool::with_workers`]; a pool the frontier drives is sized per round by
/// `jack-core`'s `graph_workers::planned_width`, capped by [`max_width_from_env`].
pub const DEFAULT_WORKERS: usize = 1;

/// The **hard ceiling** on a pool this tree will ever stand up (#609): eight.
///
/// A pool larger than this on a single machine spends the host before anyone notices, and the
/// measured work does not reward it — the width that matters is "how many subtasks are genuinely
/// independent", which is a small number on any real plan. So the cap is both the default and the
/// ceiling: `JACK_GRAPH_MAX_WORKERS` may lower it and may never raise it. Clamped rather than
/// rejected, so a typo falls back to the default instead of taking the session down.
pub const MAX_WORKERS: usize = 8;

/// The default cap on a pool's width (#609): [`MAX_WORKERS`].
pub const DEFAULT_MAX_WORKERS: usize = MAX_WORKERS;

/// Read the cap on a pool's **width** from `JACK_GRAPH_MAX_WORKERS`, clamped to `1..=MAX_WORKERS`.
///
/// This is a **cap, not a size** (#609). The pool size is computed per frontier from how many
/// ready subtasks are mutually independent (see `jack-core`'s `graph_workers::planned_width`); this
/// setting can only lower the ceiling that computation is bounded by. It is the one knob an
/// operator has for "run fewer workers", and there is no way to ask for more than
/// [`MAX_WORKERS`].
///
/// It replaces the pre-#609 `JACK_GRAPH_WORKERS` **size** parse, which is gone: a fixed size is a
/// preference the frontier cannot honour, so it is no longer a product knob. That name survives
/// only as the graph pilot's deprecated off-alias in `jack-core`'s `planner::GraphSwitch`, where it
/// can turn the pilot OFF and nothing else.
///
/// Read the way this tree's other knobs are read — trim, parse, default, clamp.
#[must_use]
pub fn max_width_from_env() -> usize {
    max_width_from(std::env::var("JACK_GRAPH_MAX_WORKERS").ok().as_deref())
}

/// The parse behind [`max_width_from_env`], split out so it is testable without touching the
/// process environment (which every test in the binary shares).
#[must_use]
pub fn max_width_from(value: Option<&str>) -> usize {
    value
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(DEFAULT_MAX_WORKERS)
        .min(MAX_WORKERS)
}

/// Where this module gets the time and how it waits.
///
/// The two are one trait because they are one question: a heartbeat paced by a clock that is not
/// the clock deciding expiry would renew a lease on a different timeline than the sweep reads it
/// on. Keeping them together lets a test advance both at once.
pub trait Pace: Sync {
    /// The store's current time, in milliseconds.
    fn now_ms(&self) -> u64;

    /// Wait approximately `ms` milliseconds.
    fn wait(&self, ms: u64);

    /// Wait out one cadence, and report whether the subtask finished before the cadence did.
    ///
    /// This is separate from [`Self::wait`] for the one reason #666 measured: a worker that has
    /// finished its subtask must not keep the row open for the rest of a cadence. A bare `wait`
    /// meant the heartbeat loop slept a whole [`DEFAULT_HEARTBEAT_MS`] after the executor had
    /// already returned, so every graph subtask cost up to 15 s of dead time and a turn running
    /// several subtasks paid it once each.
    ///
    /// The default is the honest one for a clock that cannot be interrupted: look at `finished`
    /// first, then pay the wait in full. A virtual clock inherits exactly that, so its cadence
    /// arithmetic and its wait count still describe one beat per call and the lease tests keep
    /// their meaning without being rewritten around the new seam. [`RealTime`] overrides it with a
    /// wait that returns the moment the executor finishes.
    fn wait_for(&self, ms: u64, finished: &Finished) -> bool {
        if finished.is_done() {
            return true;
        }
        self.wait(ms);
        finished.is_done()
    }
}

/// The one piece of state the executor and the heartbeat share: whether the subtask has finished.
///
/// A condvar rather than a flag the heartbeat polls (#666). The heartbeat asks exactly one question
/// of this value — may I stop sleeping early — and a condvar answers it the instant the executor
/// marks the work done, instead of on the next tick of a poll interval. It also keeps the module's
/// contract intact: the mutex is taken to read or set one `bool` and is never held across the work.
pub struct Finished {
    done: Mutex<bool>,
    woke: Condvar,
}

impl Finished {
    fn new() -> Self {
        Self {
            done: Mutex::new(false),
            woke: Condvar::new(),
        }
    }

    /// Mark the subtask finished and wake any heartbeat waiting on it. Idempotent.
    ///
    /// Called from a drop guard, so it runs on the panic path too; marking twice would only wake
    /// the same waiter for a second look at a value that has not changed.
    fn mark(&self) {
        *self.done.lock().expect("finished lock") = true;
        self.woke.notify_all();
    }

    /// Whether the subtask has finished.
    ///
    /// Public because [`Pace::wait_for`] is: a clock implemented outside this crate receives a
    /// `&Finished` and must be able to ask it something, or the trait could not be implemented at
    /// all outside `jack-graph`.
    pub fn is_done(&self) -> bool {
        *self.done.lock().expect("finished lock")
    }

    /// Sleep up to `timeout`, returning `true` early if the subtask finishes meanwhile.
    ///
    /// `wait_timeout_while` is the whole point: it cannot miss the wake-up, because the predicate
    /// is re-checked against the locked value both before sleeping and after waking. A bare
    /// `notify` racing ahead of the wait would leave this thread asleep for the full cadence, which
    /// is the #666 defect in miniature.
    pub fn wait_until(&self, timeout: Duration) -> bool {
        let guard = self.done.lock().expect("finished lock");
        // Bound in its own statement so the chain below is one link long: rustfmt has no decision
        // to make about it, and the line stays well inside the width on its own.
        let waited = self.woke.wait_timeout_while(guard, timeout, |done| !*done);
        let (guard, _) = waited.expect("finished lock");
        *guard
    }
}

/// The real clock, for a real session.
#[derive(Debug, Clone, Copy, Default)]
pub struct RealTime;

impl Pace for RealTime {
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
    }

    fn wait(&self, ms: u64) {
        thread::sleep(Duration::from_millis(ms));
    }

    /// Sleep the cadence, waking the moment the subtask finishes.
    ///
    /// This is the #666 fix in one line: the worker that returns in milliseconds no longer makes
    /// the pool wait out the remaining fourteen seconds of a cadence it has no use for.
    fn wait_for(&self, ms: u64, finished: &Finished) -> bool {
        finished.wait_until(Duration::from_millis(ms))
    }
}

static REAL_TIME: RealTime = RealTime;

/// What one subtask's execution used — §9's per-task row, in the units the executor can actually
/// observe.
///
/// Returned by the executor rather than counted by the pool: only the closure sees the model calls
/// whose steps and tokens these are, and a pool that estimated them would be reporting its own
/// guess in a measurement column. `cost_micros` is carried, never computed — a price derived from
/// tokens would be fabricated, because this tree ships no pricing table.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Spent {
    /// Model calls the subtask took.
    pub steps: u64,
    /// Prompt tokens across those calls.
    pub input_tokens: u64,
    /// Completion tokens across those calls.
    pub output_tokens: u64,
    /// What the executor was charged, in millionths of a currency unit — so the column stays
    /// integer arithmetic like the token counts beside it.
    pub cost_micros: u64,
    /// Wall time the subtask took, in milliseconds.
    ///
    /// #612 §9 asks for tokens **and** wall time per row, and only the second half is reachable
    /// from every executor: a sub-agent dispatch returns a `ToolOutput`, which carries no usage,
    /// so an executor built on it can report time but not tokens. A field the caller always fills
    /// is worth more than an honest `0`, and this one makes the §9 duration column real today.
    pub wall_ms: u64,
}

impl Spent {
    /// Add another row's usage, saturating so a pathological provider cannot wrap the total.
    fn add(&mut self, other: Self) {
        self.steps = self.steps.saturating_add(other.steps);
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.cost_micros = self.cost_micros.saturating_add(other.cost_micros);
        self.wall_ms = self.wall_ms.saturating_add(other.wall_ms);
    }
}

/// How one subtask ended, so a caller can account for every row it offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The execution succeeded and the claim was retired.
    Done,
    /// A transient failure: the subtask is back to `Open` and may be handed out again.
    Retried,
    /// A hard failure: the subtask is `Exhausted` and must not be handed out again.
    Exhausted,
    /// Still running out of sight (#973): the subtask is `Paused`, not failed and not done.
    Parked,
    /// The lease was swept mid-execution, so the result was discarded rather than recorded.
    Lost,
}

/// One subtask's line in a [`RunReport`]: how it ended and what it spent getting there.
///
/// A `Lost` row's usage is still recorded. The work really did happen — the pool just may not
/// claim it — and dropping the number would make a pool that loses leases look cheaper than one
/// that does not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskReport {
    /// The subtask.
    pub id: String,
    /// How it ended, or `None` when another worker held it and this run never executed it.
    pub outcome: Option<Outcome>,
    /// What its execution used; zero for a row this run did not execute.
    pub spent: Spent,
}

/// Everything one run did.
///
/// A tally rather than a log: a caller explaining a run can add these up and see that every row it
/// offered was accounted for. `tasks` is the per-row detail behind the totals — §9's measurement
/// is read from those rows, so the same run yields the N>1 and the single-worker figures with no
/// second code path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunReport {
    /// Rows this run's workers won.
    pub claimed: usize,
    /// Rows that finished successfully.
    pub done: usize,
    /// Rows returned to `Open` after a transient failure.
    pub retried: usize,
    /// Rows moved to `Exhausted` after a hard failure.
    pub exhausted: usize,
    /// Rows parked in `Paused` because the work is still running out of sight (#973).
    ///
    /// Counted apart from `exhausted` on purpose: nothing failed here, so a caller must not read a
    /// parked row as a give-up — it is the plan's next step, still in flight elsewhere.
    pub parked: usize,
    /// Attempts refused because someone else held the row.
    pub already_claimed: usize,
    /// Rows whose lease was reclaimed while they were executing.
    pub lost: usize,
    /// Expired leases reclaimed by the sweep before any worker claimed.
    pub swept: usize,
    /// The **widest number of subtasks this run executed at the same instant** — measured, never
    /// the requested worker count (#609).
    ///
    /// This is deliberately not `workers`: a pool can be asked for eight and still run one at a
    /// time because only one row was ready, or because every execution failed fast. Reporting the
    /// request would make a linear run look parallel. So each execution brackets itself with an
    /// in-flight counter, and the peak of that counter is what lands here.
    ///
    /// `1` is the single-executor path; `0` means nothing ran. On a linear plan this is `1` in
    /// every trial, which is the invariant the #609 A/B predicts.
    pub max_width_used: usize,
    /// Every subtask this run was offered, one row each, sorted by id — including the ones it
    /// never executed, so a caller can see a refusal as a row rather than as a missing one.
    pub tasks: Vec<TaskReport>,
    /// Why each failed row failed, as `(subtask id, the executor's own words)` (#723 a).
    ///
    /// The tally says *that* a row ended `Exhausted`; this says **why**, which is what the issue
    /// asks the parent to see ("failed, reason: read budget"). It cannot ride [`Spent`] — that is a
    /// cost, not a cause — and it must not be written as an `Observation`, which is the opposite
    /// defect: a successor deriving findings from a task that produced none.
    pub reasons: Vec<(String, String)>,
    /// Ready subtasks still open when this call returned (#723 d).
    ///
    /// A frontier can need more than one round, and the caller runs the pool once per turn, so a
    /// non-zero value here is the exact number the parent is still **waiting on** — the fact that
    /// lets a renderer say "parent waiting on N subtasks" instead of showing the parent as if it
    /// were doing the work. It is read from the graph after the last round rather than assumed, so
    /// a row another writer holds is counted like any other open one.
    pub pending: usize,
}

impl RunReport {
    /// What the run's executions used in total — the sum of [`Self::tasks`].
    ///
    /// Summed from the rows rather than accumulated beside them: a separate running total is a
    /// second place for the same number to live, and the two could disagree.
    #[must_use]
    pub fn spent(&self) -> Spent {
        let mut total = Spent::default();
        for task in &self.tasks {
            total.add(task.spent);
        }
        total
    }
}

/// A run stopped for a reason outside the two retry classes — a store failure, not a task failure.
#[derive(Debug)]
pub enum PoolError {
    /// The claim store failed while claiming, heartbeating or releasing.
    Claim(ClaimError),
    /// The journal could not record a state transition.
    Journal(GraphError),
}

impl std::fmt::Display for PoolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Claim(err) => write!(f, "claim store: {err}"),
            Self::Journal(err) => write!(f, "graph journal: {err}"),
        }
    }
}

impl std::error::Error for PoolError {}

impl From<ClaimError> for PoolError {
    fn from(err: ClaimError) -> Self {
        Self::Claim(err)
    }
}

impl From<GraphError> for PoolError {
    fn from(err: GraphError) -> Self {
        Self::Journal(err)
    }
}

/// #924 (4)/#932: the operator's two controls over a running pool, in one cell.
///
/// * [`Self::stop`] (ctrl+k): END the round. Every worker stops at its next claim, and a row still
///   in flight is put back to `Open` rather than being recorded `Done` or `Exhausted` — the operator
///   stopped a child, so its row is unproven, not finished. A run's lead gets control back at once.
/// * [`Self::clear`] (an empty `TodoWrite`): retire the pass for good, because the rows it was
///   built from are gone. It does NOT lift the operator's stop: a model call may retire a pool,
///   never resume one the operator stopped.
///
/// #932: the stop is a MARK (the operator prompt sequence at the instant of the key), never a flag a
/// worker waits on. A backlog is a `while` loop over a 25 ms cadence; a mark is one compare. It also
/// carries the answer to "may a pool start again?" — only once the lead has READ an operator
/// message that came after the key, which is the delivered-prompt watermark the dispatch seam
/// compares against. Merely submitting that message is not enough: at the submit the lead has not
/// read it, and starting a row on it is the very bug (#932) this replaces.
///
/// The retiring half is a generation counter, not a second flag: a worker captures the generation
/// when it starts its pass and compares before each claim, so a bump retires it at the next claim
/// without any state to keep in step.
#[derive(Debug, Default)]
pub struct PoolHold {
    /// The `seq` of the last operator prompt issued when ctrl+k was pressed, or `0` for "not
    /// stopped". A prompt issued after the key has a strictly greater `seq`, so `0` cannot name a
    /// real stop and needs no separate flag.
    stopped_at: AtomicU64,
    generation: AtomicU64,
    /// #932: the highest `seq` of an operator prompt the LEAD has read, `0` when none. The stop is
    /// lifted by the lead's own plan act, and the writer of that act is `jack-tools`' `TodoWrite`,
    /// which cannot see the prompt queue — so the watermark is mirrored here and the tool asks
    /// this cell whether the act is allowed yet.
    read_seq: AtomicU64,
    /// #942 point 5: the run ids the KEY itself ended — a pooled subtask's, a `run_in_background`
    /// shell's, a live `Monitor`'s. A completion report whose `handle.id` is here is a report
    /// nobody is waiting for: the operator ended the run and it is folded into a later turn rather
    /// than opening a turn of its own.
    ///
    /// By ID and not by the stop state, which is what the issue rules: the stop stands for the
    /// whole time the operator writes nothing, so `is_stopped()` alone would swallow every
    /// unrelated report — another still-running helper, a monitor event, a finished shell, a peer
    /// wake, a schedule — for hours. Only the runs this very key ended are held.
    ///
    /// RETIRED BY THE END OF THE RUN ([`Self::spend_stopped_run`]): a monitor reports a live window
    /// per sample, so suppressing every report of a held id for the life of the stop would mute a
    /// watch that outlives the key — but the id must stay held until its run is OVER, not until its
    /// first report, or the terminal report (the result) is lost behind the progress window.
    ended: std::sync::Mutex<Vec<String>>,
    /// #942: bumped by every ctrl+k, never reset. An answer reads it when its request goes out and
    /// compares before each call, so a key landing mid-answer ends THAT ANSWER'S ROUND — nothing
    /// further of what was already in flight runs. The turn itself does not end: the next request
    /// goes out carrying the stop line, and the calls of that one run normally. A counter rather
    /// than a flag, because the stop outlives the answer — `is_stopped()` stays true for hours
    /// while the operator writes nothing, and a flag would also stop every answer that came after.
    answer_stop: AtomicU64,
    /// #942: how many requests THIS TURN has forced out since the press. The first one exists to
    /// answer the key and may still act; from the second on the lead is only relaying, so it starts
    /// nothing new and the turn ends.
    ///
    /// Per TURN, not per press (#942 review 6): a stop stands for hours while the operator writes
    /// nothing, and a turn opened by somebody else in that time — a peer message, a schedule, a watch
    /// — used to find the count already spent and had every call of every request skipped without a
    /// word. Each turn now starts its own count at [`Self::begin_turn`], so a turn that finds the
    /// stop in force is answered exactly as the keyed one is: the sentence once, two requests, then
    /// the turn ends.
    ///
    /// A counter rather than a flag because the state FLIPS once, and only the number of requests
    /// that followed the key says when. Reset by the press, by `resume`, and by a turn start.
    admitted: AtomicU64,
    /// #942 review (6): the sentence has been written to this turn already. Once per TURN — so a turn
    /// opened by somebody else while the stop stands (a peer message, a schedule, a watch) is told
    /// the stop once and not on both of its two requests. Cleared by [`Self::begin_turn`].
    turn_told: AtomicBool,
    /// #942 review (2): the reply to the request now in flight was TEXT ONLY — nothing asked for a
    /// tool. A plain answer ENDS the turn there, whatever the count: without this a claims check, a
    /// done check or an open-row steer sent the lead back and it went on working under a key that was
    /// meant to end it. Cleared at every send, set when the reply is parsed.
    turn_reply_was_text: AtomicBool,
    /// #1044: what the key actually ended, and what it kept from starting, as it stood at the PRESS.
    ///
    /// The pool works rows, not calls of the lead: a claimed row's command runs with no tool call the
    /// lead made, and its result is exactly what the key cancels. So the lead was asked to report
    /// "from what you already know" about work it never saw, and answered — twice, word for word —
    /// "nothing ran", while two commands had been running for ten seconds. These are the facts of
    /// that moment, read from the registry BEFORE the first cancel, so the sentence can state them
    /// instead of the model guessing.
    stop_facts: std::sync::Mutex<Option<StopFacts>>,
    /// #1064: the press counter. Bumped the instant a press starts, BEFORE any kill, so a request
    /// assembling 30–400 ms later can name the press it has to wait for. Without it the request read
    /// whatever the slot held — nothing on the first press (the bare sentence over a command that had
    /// been running), the PREVIOUS press's facts on the second — because `set_stop_facts` ran only
    /// after the whole kill.
    facts_seq: AtomicU64,
    /// #1064: the last press whose facts are COMPLETE. A request waits until this reaches the press
    /// it saw, bounded by what the kill can take at most.
    facts_done: AtomicU64,
    /// #1064: wakes the waiting request when a press completes. Paired with `stop_facts`'s lock.
    facts_cond: std::sync::Condvar,
}

/// #1044: one run the key ended — closed here at the press and only THEN worked, which is exactly
/// what makes it reportable: taken from the snapshot, the row is still `Running` with its command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EndedRun {
    /// The row's title, already flattened to one line.
    pub title: String,
    /// The command it had running — a background shell's brief, a monitor's script. A child's brief
    /// is prose and is not repeated here.
    pub command: Option<String>,
    /// Whole seconds it had been running when the key landed.
    pub secs: u64,
    /// The run was already ending on its own when the key landed, so its cancel was refused. It is
    /// still a run the key found — it is named, and it is NOT a row that never started.
    pub ending: bool,
}

/// #1044: the moment of the press as a value — what the key ended.
///
/// `None` is "the key has not been pressed". Kept apart from an empty value because the two
/// sentences (name the runs / say nothing ran) must not be confused, and a lead told nothing ran
/// must not be guessing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StopFacts {
    pub ended: Vec<EndedRun>,
    /// Every source the press reads — helpers, background shells, monitors, held waits, the lead's
    /// own foreground command — was empty, and the press neither cancelled nor killed nor stopped
    /// anything. ONLY then may the sentence say nothing was running: a key that ended the lead's own
    /// foreground command fills no registry row, and a first draft read that absence as "nothing
    /// ran" over a command that was running.
    pub found_nothing: bool,
    /// Titles of open rows the stop kept from STARTING — read from the graph journal, where a row is
    /// `Open` (or unstarted) until a worker claims it.
    ///
    /// Deliberately not "the entries whose `cancel()` was refused": a refused cancel is a run that
    /// was already ending or had just finished, which DID run. The first draft said `NEVER STARTED,
    /// no command of theirs ran` over those, which is false for both.
    pub not_started: Vec<String>,
    /// #1064 point 2: processes the key could not end, named by command and pid.
    ///
    /// The kill is bounded, so a command can survive it — a child in uninterruptible sleep, one
    /// forked after the last round, a `setsid`ing daemon. The walk used to throw that list away, so
    /// the lead was told "nothing is running" over a process still on the machine.
    pub still_running: Vec<StillRunning>,
}

/// #1064 point 2: one process the key could not end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StillRunning {
    pub command: String,
    pub pid: u32,
}

impl StopFacts {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ended.is_empty() && self.not_started.is_empty() && self.still_running.is_empty()
    }
}

/// #942: what the operator's stop allows of the request about to go out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopVerdict {
    /// No stop in force, or the lead has read a newer operator message: ordinary rules.
    Free,
    /// The first request after the key. It answers the key, so it may still act — but it starts
    /// nothing new and the turn ends with it.
    NewWork,
    /// A later request in the same stop: relaying only, so no call of it runs.
    LeadOn,
}

impl PoolHold {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// ctrl+k: stop every pool, and record where in the operator's stream the stop landed.
    /// `at_seq` is the sequence of the most recent operator prompt (see [`Self::stopped_at`]).
    ///
    /// Returns the PRESS NUMBER: from here on a request can wait for this press's facts
    /// ([`Self::wait_for_facts`]) instead of reading a slot the kill has not filled yet.
    pub fn stop(&self, at_seq: u64) -> u64 {
        // #1064: numbered FIRST, before any cancel or kill. The request is assembled 30–400 ms
        // later, inside the kill's grace and its walks, and used to find the slot still holding the
        // PREVIOUS press's facts (or nothing at all on the first press) because publication happened
        // only once the kill was over: the fast requests went out with the wrong material and the
        // sentences said `never started` / `Nothing ran` over commands that had been running for
        // seconds.
        let press = self.facts_seq.fetch_add(1, Ordering::SeqCst) + 1;
        // #942 review M2: the second press ADDS, it clears nothing. `ended` is written a task later
        // in the reactor (`stop_running_agents`), not here, so a clear at this point would wipe the
        // first press's ids — or the ones it was about to note — and un-lodge runs the operator
        // meant to end, whose reports would then open turns again. Pressing twice because the first
        // seemed not to work is the normal human thing to do. An id is retired only by the end of
        // its run ([`Self::spend_stopped_run`]), a new session, or `'go on'` ([`Self::resume`]).
        self.stopped_at.store(at_seq, Ordering::SeqCst);
        // #942: a new press starts its own count, so its first request is the answer to it.
        self.admitted.store(0, Ordering::SeqCst);
        // #942: and end the answer this key lands in. Bumped LAST, after the mark and the set are
        // in place, so a loop that reads the new number and stops can never see a half-made stop.
        self.answer_stop.fetch_add(1, Ordering::SeqCst);
        press
    }

    /// #942: the answer-stop counter, read at the start of a round. Hand this value back to
    /// [`Self::answer_was_stopped`] before each call of that round.
    #[must_use]
    pub fn answer_stop_generation(&self) -> u64 {
        self.answer_stop.load(Ordering::SeqCst)
    }

    /// #1064: the press is COMPLETE — the kill has landed and `still_running` is known. Publishes the
    /// rest and wakes any request waiting on `press`.
    ///
    /// `still_running` REPLACES rather than merges (it is a state, see [`Self::set_stop_facts`]), and
    /// it is written here rather than at the press because only the kill can answer it. The rows are
    /// published at the press instead (see [`Self::stop`] and `set_stop_facts`), so a request built
    /// during the kill already carries them.
    pub fn finish_stop_facts(&self, press: u64, facts: StopFacts) {
        self.set_stop_facts(facts);
        self.facts_done.fetch_max(press, Ordering::SeqCst);
        // The lock is taken only so the wait cannot miss the notification between its check and its
        // sleep: `Condvar` releases it atomically.
        let _held = self.stop_facts.lock();
        self.facts_cond.notify_all();
    }

    /// #1064: the press counter as it stands, for the cell THIS hold is.
    ///
    /// A request asks the cell its agent holds, not the process-wide one: as soon as an agent carries
    /// its own hold, a wait on the process cell is a wait on a different press, and a row that presses
    /// its own cell would have the request waiting out the process cell's stale pending number.
    #[must_use]
    pub fn press_generation(&self) -> u64 {
        self.facts_seq.load(Ordering::SeqCst)
    }

    /// #1064: whether the facts of `press` are still incomplete, WITHOUT blocking, on this cell.
    #[must_use]
    pub fn facts_pending(&self, press: u64) -> bool {
        self.facts_done.load(Ordering::SeqCst) < press
    }

    /// #1064: wait, bounded, until the facts of press `press` are complete. `true` when they are.
    ///
    /// The bound is what a kill can take at most — its TERM grace and its KILL bound, taken for the
    /// groups ended side by side rather than one after the other, so several commands do not add up.
    /// On expiry the caller must speak the honest sentence: what is known, and that Jack is still
    /// ending the rest. It must NOT say nothing is running, which is exactly what an unwaited request
    /// used to say.
    ///
    /// This BLOCKS, so it must not be called from the thread that runs the kill. The kill is spawned
    /// onto the runtime (see `stop_running_agents`), which is what keeps the reactor free.
    #[must_use]
    pub fn wait_for_facts(&self, bound: Duration) -> bool {
        let deadline = Instant::now() + bound;
        // The press this call waits on is fixed at ENTRY: it is the newest one the request saw.
        // Re-reading it inside the loop made the wait chase every press that started later, and a
        // press whose kill never reports (in the tests, one that presses without a kill) then held
        // every request until the bound and turned a settled sentence into the still-ending one.
        let want = self.facts_seq.load(Ordering::SeqCst);
        let Ok(mut held) = self.stop_facts.lock() else {
            return false;
        };
        loop {
            if self.facts_done.load(Ordering::SeqCst) >= want {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            let Ok((next, timeout)) = self.facts_cond.wait_timeout(held, left) else {
                return false;
            };
            held = next;
            if timeout.timed_out() && self.facts_done.load(Ordering::SeqCst) < want {
                return false;
            }
        }
    }

    /// #1044: record what the press ended. Written by `stop_running_agents` from the snapshot it took
    /// before the first cancel — never by the model.
    ///
    /// It ADDS rather than replaces, by the same rule as `ended` (review M2): the second press of a
    /// stopped session usually finds nothing live, so a replace would wipe the first press's true
    /// facts and leave a lead told "nothing ran" about runs the first press ended. A row already
    /// recorded is not recorded twice.
    pub fn set_stop_facts(&self, facts: StopFacts) {
        let Ok(mut held) = self.stop_facts.lock() else {
            return;
        };
        let slot = held.get_or_insert_with(StopFacts::default);
        for run in facts.ended {
            if !slot.ended.iter().any(|had| had.title == run.title) {
                slot.ended.push(run);
            }
        }
        for title in facts.not_started {
            if !slot.not_started.contains(&title) {
                slot.not_started.push(title);
            }
        }
        // #1064 point 2: a process still on the machine after the bounded kill. NOT merged like the
        // rows: `ended` and `not_started` are history, but this is a STATE. The second press usually
        // does end the survivor, so a merge would leave the lead and the screen line claiming
        // STILL RUNNING about a process the second key killed. The newest press answers.
        slot.still_running = facts.still_running;
        // The licence to say "nothing was running" is NOT merged: it is answered by this press's own
        // counters, and the slot only stays entitled to it while nothing at all is held on record.
        // A later press that found nothing over an earlier press's ended rows must not claim it —
        // the sentence would then say nothing ran and list what did.
        slot.found_nothing = facts.found_nothing && slot.ended.is_empty();
    }

    /// #1044: the facts of the press, `None` when no key has been pressed in this stop. Cloned
    /// THROUGH the guard: the sentence is built on the request path, which must not pin the lock.
    /// `None` and an empty value stay distinct — the second is a press that found nothing running.
    #[must_use]
    pub fn stop_facts(&self) -> Option<StopFacts> {
        self.stop_facts.lock().ok().and_then(|held| held.clone())
    }

    /// #942 review (6): a turn is starting. Each turn counts its own two requests, so a turn opened
    /// by somebody else while the stop stands is treated exactly as the keyed one — told once, two
    /// requests, then over.
    pub fn begin_turn(&self) {
        self.admitted.store(0, Ordering::SeqCst);
        self.turn_told.store(false, Ordering::SeqCst);
        self.turn_reply_was_text.store(false, Ordering::SeqCst);
    }

    /// #942 review (2): record that the reply now being handled carried TEXT and no tool call. It is
    /// the reply of the request in flight, so its send cleared it — a request that DID ask for tools
    /// leaves it false and its calls are handled first.
    pub fn note_reply_was_text(&self, text_only: bool) {
        self.turn_reply_was_text.store(text_only, Ordering::SeqCst);
    }

    /// #942 review (2): was the reply to the request now in flight PLAIN TEXT? Then the turn ends
    /// there, whatever the count — see [`Self::note_reply_was_text`].
    #[must_use]
    pub fn reply_was_text(&self) -> bool {
        self.turn_reply_was_text.load(Ordering::SeqCst)
    }

    /// #942 review (6): take the turn's ONE sentence, `true` the first time. Once per turn, so a turn
    /// opened by a third party is told the stop once rather than on both of its requests.
    pub fn claim_turn_sentence(&self) -> bool {
        !self.turn_told.swap(true, Ordering::SeqCst)
    }

    /// #942: was the answer that started at `seen` ended by a ctrl+k since? `true` means nothing
    /// further of it may run: the rest of its calls are answered `stopped by the operator` and the
    /// turn ends so the operator's queued message is read at once.
    #[must_use]
    pub fn answer_was_stopped(&self, seen: u64) -> bool {
        self.answer_stop.load(Ordering::SeqCst) != seen
    }

    /// #942: may an answer call start right now, and does the request going out carry the stop
    /// sentence? The ONE place the question is decided — asked by the dispatch gate, by every call
    /// of a round, and by the request assembler that writes the line, so the three cannot drift.
    ///
    /// Counted, because "may the lead act" flips exactly once and the only thing that says when is
    /// how many requests already followed the key. The FIRST request after a press is the answer to
    /// the key: it may act (that is how a keyed answer reports) and it may start nothing new. From
    /// the second on, the lead is relaying, so no call of it runs and the turn ends.
    ///
    /// `claim` is set by the request assembler only: it is the one caller that runs once per
    /// REQUEST, and the count it takes is what remembers that this request exists. A dispatch or a
    /// call asks without claiming, so measuring can never move the count.
    ///
    /// The allowance is TWO: the first request is the answer to the key and may still act, the
    /// second reports what is open and may not, and the turn is over once that second one has been
    /// answered — which is why [`Self::stop_admitted`] is what the loop top ends on.
    pub fn answer_verdict(&self, claim: bool) -> StopVerdict {
        // A stop the lead has read past is lifted, and one that was never pressed is inert.
        if !self.is_stopped() || self.has_read_past_stop() {
            return StopVerdict::Free;
        }
        if claim {
            // Claimers count, and only they: exactly one per request that goes out.
            let this = self.admitted.fetch_add(1, Ordering::SeqCst) + 1;
            return if this == 1 {
                StopVerdict::NewWork
            } else {
                StopVerdict::LeadOn
            };
        }
        // A call is judged by the request it belongs to: while the FIRST one is in flight the key is
        // still being answered, so its call runs; from the second on it is skipped.
        if self.admitted.load(Ordering::SeqCst) >= 2 {
            StopVerdict::LeadOn
        } else {
            StopVerdict::NewWork
        }
    }

    /// #942: how many requests the current press has forced out. The turn ends once the SECOND one
    /// has been answered — two requests is the whole allowance, so a model cannot keep talking.
    #[must_use]
    pub fn stop_admitted(&self) -> u64 {
        self.admitted.load(Ordering::SeqCst)
    }

    /// #942 point 5: record one run id the key ENDED, so its completion report does not open a turn.
    /// Called for every id ctrl+k cancels while it holds the set it is building.
    pub fn note_stopped_run(&self, id: &str) {
        if let Ok(mut ended) = self.ended.lock() {
            if !ended.iter().any(|held| held == id) {
                ended.push(id.to_owned());
            }
        }
    }

    /// Drop this id's mark outright, because a NEW run is beginning under it.
    ///
    /// The mark names a run, not an id, and an id is reused: the pool starts `todo-3` again after
    /// the operator's next message. Without this the mark sat on the id for ever and the new run's
    /// report was taken for the stopped one's and held — the row stayed silent while it worked
    /// (#942, gate966/971/974). Called at the spawn, before the child begins.
    pub fn forget_stopped_run(&self, id: &str) {
        let Ok(mut ended) = self.ended.lock() else {
            return;
        };
        if let Some(at) = ended.iter().position(|held| held == id) {
            ended.remove(at);
        }
    }

    /// #942 review H1: retire this id — its RUN IS OVER, so this was its last report. Asking and
    /// spending are two things: [`Self::stopped_run_held`] is the question, this is the spend, and
    /// only a report that closes the run may spend. Spending on the FIRST report of an id dropped
    /// every later one — a watch reports a progress window and then its exit under one id, in one
    /// batch, so the terminal report, the result itself, was the one lost.
    pub fn spend_stopped_run(&self, id: &str) {
        let Ok(mut ended) = self.ended.lock() else {
            return;
        };
        if let Some(at) = ended.iter().position(|held| held == id) {
            ended.remove(at);
        }
    }

    /// Whether this id is held, WITHOUT spending it (#942 point 5). For a reader that has to decide
    /// before it commits.
    #[must_use]
    pub fn stopped_run_held(&self, id: &str) -> bool {
        self.ended
            .lock()
            .map(|ended| ended.iter().any(|held| held == id))
            .unwrap_or(false)
    }

    /// Lift the stop, so a pool may dispatch again (#932). Called from the lead's OWN PLAN ACT —
    /// a non-empty `TodoWrite` of the lead, or the planner split made for the operator's message —
    /// and never from the dispatch seam or the submit. At the submit the lead has not read the
    /// message, so starting a row there is the reported bug; at the seam the message is merely
    /// READ, and the operator's wish was "do X instead", which the old rows do not answer.
    pub fn resume(&self) {
        // #942 point 5: the stop is OVER, so the set goes with it. A report still in flight from a
        // run the key ended arrives while nothing is held and opens its turn — which is right: the
        // operator has since said something, so the lead is awake anyway.
        if let Ok(mut ended) = self.ended.lock() {
            ended.clear();
        }
        // #1044: the facts belong to the press, so they go with the stop. Left behind they would let
        // a later stop stand on a stale list, and the sentence is the whole reason they exist.
        if let Ok(mut facts) = self.stop_facts.lock() {
            *facts = None;
        }
        self.stopped_at.store(0, Ordering::SeqCst);
        // #942: the stop is over, so its count goes too — the next press and the next request
        // after a later key must start from zero rather than inherit this stop's allowance.
        self.admitted.store(0, Ordering::SeqCst);
        // #1058: and so does the "already told" flag. The lift can happen INSIDE the turn the press
        // opened — the operator's message is folded into it, the lead's `TodoWrite` lifts the stop,
        // the turn works on — so `begin_turn` never runs between the two presses. Left standing,
        // `claim_turn_sentence` answered `false` for the second key and the lead heard nothing of
        // it. Without a lift the flag stays set, so a double tap is still one sentence per turn.
        self.turn_told.store(false, Ordering::SeqCst);
    }

    /// #932: mirror the LEAD's read watermark. Written from the two places the lead reads an
    /// operator prompt — the fold, and a turn opening on one — never from a child's mark.
    pub fn note_read(&self, seq: u64) {
        self.read_seq.fetch_max(seq, Ordering::SeqCst);
    }

    /// Forget the read watermark (#942 review F-3), for a caller reusing this cell across unrelated
    /// work.
    ///
    /// [`Self::resume`] clears `stopped_at` but not this, and it only ever grows by `fetch_max`, so
    /// it survived every reset in the tests that share one process-global cell. A row that stopped
    /// and then wanted to prove "not liftable yet" could find the watermark already past its own new
    /// stop, from another row's reading, and pass for the wrong reason. The rising global
    /// `NEXT_QUEUED_SEQ` masks it most of the time, because the stop records a freshly higher number
    /// — but the two counters are independent, so the margin is incidental rather than guaranteed.
    pub fn forget_reads(&self) {
        self.read_seq.store(0, Ordering::SeqCst);
    }

    /// Forget the answer-stop counter (#942). `resume` lifts the stop but leaves the counter
    /// standing, which is right in production (it is only ever compared for a CHANGE) and wrong for
    /// a caller reusing this cell across unrelated work: a test that takes `seen` and then lets a
    /// neighbour press sees a change that neighbour caused, and answers every call `stopped by the
    /// operator`. Callers must reset it under the SAME lock the presser takes, or the press can
    /// still land between the reset and the read.
    pub fn forget_answers(&self) {
        self.answer_stop.store(0, Ordering::SeqCst);
    }

    /// #932: has the lead read an operator message issued AFTER the stop? This is the FIRST of the
    /// two conditions a plan act must meet to lift the stop; the act is the second. A plan written
    /// before the read is a plan for text still sitting in the queue.
    #[must_use]
    pub fn has_read_past_stop(&self) -> bool {
        self.is_stopped() && self.read_seq.load(Ordering::SeqCst) > self.stopped_at()
    }

    /// The empty `TodoWrite`: retire the running passes. The stop MARK is left in place, so a model
    /// that clears and re-sends its own list still does not restart a pool the operator stopped.
    pub fn clear(&self) {
        // #942 review v2: `ended` is NOT cleared here. A keyed answer that clears the plan
        // (`TodoWrite` with `[]` reaches this through `todo.rs`) would otherwise drop every id the
        // key just noted, and the stopped fleet's reports would open turns again — exactly what
        // point 5 exists to stop. Ids leave only at the end of their own run and at `resume`.
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    /// Is an operator stop in force?
    ///
    /// Only that the key was pressed — whether it may now be lifted depends on the lead having read
    /// a later operator message, which this cell cannot see (it is the prompt queue's watermark).
    #[must_use]
    pub fn is_stopped(&self) -> bool {
        self.stopped_at.load(Ordering::SeqCst) != 0
    }

    /// The sequence the stop was recorded at, `0` when not stopped. A caller holding this can ask
    /// whether a prompt with a greater sequence has been delivered.
    #[must_use]
    pub fn stopped_at(&self) -> u64 {
        self.stopped_at.load(Ordering::SeqCst)
    }

    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }
}

/// The process-wide hold both writers act on.
///
/// `jack-cli` owns the ctrl+k key and `jack-tools` owns the `TodoWrite` tool; neither crate can see
/// the other from here, so a process cell is the plumbing rather than a knob threaded through
/// `run_ready`, the spawn, and every caller between. A test that needs isolation builds its own
/// [`PoolHold`] and arms it with [`Pool::with_hold`].
static PROCESS_HOLD: PoolHold = PoolHold {
    stopped_at: AtomicU64::new(0),
    generation: AtomicU64::new(0),
    read_seq: AtomicU64::new(0),
    ended: std::sync::Mutex::new(Vec::new()),
    answer_stop: AtomicU64::new(0),
    admitted: AtomicU64::new(0),
    turn_told: AtomicBool::new(false),
    turn_reply_was_text: AtomicBool::new(false),
    stop_facts: std::sync::Mutex::new(None),
    facts_seq: AtomicU64::new(0),
    facts_done: AtomicU64::new(0),
    facts_cond: std::sync::Condvar::new(),
};

/// The process hold, for a caller arming a pool with it.
#[must_use]
pub fn process_hold() -> &'static PoolHold {
    &PROCESS_HOLD
}

/// #924 (5): the request a row being created RIGHT NOW belongs to.
///
/// A row has to carry the ask it was planned under, not whatever is current when it eventually
/// runs. Without it a row from a finished plan, resumed after the operator asked something new, is
/// told it is "one part of" the new request and reads as if it served it.
///
/// The site that creates a row is `TodoWrite` (in `jack-tools`) and the planner; the site that
/// KNOWS the request is the turn loop (in `jack-core`), which `jack-tools` cannot name. So the ask
/// travels through a process cell, exactly as the hold above does, and the row is stamped once on
/// creation — `Graph::apply` refuses a duplicate id, so later rewrites of the same row cannot
/// change it.
static CURRENT_ASK: std::sync::Mutex<Option<(String, String)>> = std::sync::Mutex::new(None);

/// Record the request the rows about to be created belong to, and its author label.
///
/// The label rides beside the text because the crate that stamps a row (`jack-tools`) cannot name
/// `jack-core`'s `AskSource`; it writes the label through verbatim and the render parses it.
pub fn set_current_ask(request: &str, source: &str) {
    if let Ok(mut held) = CURRENT_ASK.lock() {
        *held = Some((request.to_string(), source.to_string()));
    }
}

/// The request rows are currently being created under, with its author label, or `None` between
/// requests.
#[must_use]
pub fn current_ask() -> Option<(String, String)> {
    // Cloned THROUGH the guard, not cloned off it: `lock().ok()` is an `Option<MutexGuard>`, so a
    // bare `Clone::clone` would want to clone the guard, not the `Option` it holds.
    CURRENT_ASK.lock().ok().and_then(|held| held.clone())
}

/// Forget the live request — a new session's, or a turn that had no operator text.
pub fn clear_current_ask() {
    if let Ok(mut held) = CURRENT_ASK.lock() {
        *held = None;
    }
}

/// The directory the SESSION currently works in (#924 review), as a process cell.
///
/// The brief's folder was `std::env::current_dir()`, which is where jack was STARTED. A worktree
/// entry moves the session long after that, so a child was told to work in a tree the operator had
/// already left — the same defect #743 fixed for spawn roots, and what made a helper edit the main
/// checkout. The live cell is written by the tool that moves the session and read when a brief is
/// RENDERED.
///
/// #924 review (F-3): a `cd` typed INSIDE a command does **not** move this cell. `run_shell` takes
/// the directory by value and the `cd` changes only that child shell, so the cell still holds the
/// directory the session was launched in or last moved to. Only two things move it: `EnterWorktree`,
/// and the slash-command path. A row pins that
/// (`a_cd_inside_a_command_does_not_move_the_session_dir`).
///
/// #924 review (F-2): written by the LEAD only. A child is an `Agent` in the same process, so its
/// own `EnterWorktree` used to rewrite the cell the lead's next brief was rendered from.
static SESSION_DIR: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);

/// Record where the session works now. Called only where the session actually moves.
pub fn set_session_dir(dir: &std::path::Path) {
    if let Ok(mut held) = SESSION_DIR.lock() {
        *held = Some(dir.to_path_buf());
    }
}

/// The directory the session works in, or `None` before anything has moved it (the caller then
/// falls back to the process directory, which is correct for the launch tree).
#[must_use]
pub fn session_dir() -> Option<std::path::PathBuf> {
    SESSION_DIR.lock().ok().and_then(|held| held.clone())
}

/// Forget the live directory — a new session's, and beside `clear_session_brief`.
pub fn clear_session_dir() {
    if let Ok(mut held) = SESSION_DIR.lock() {
        *held = None;
    }
}

/// #932: the ctrl+k half — stop every pool in this process. `at_seq` is the `seq` of the most
/// recent operator prompt, recorded so a later one can lift the stop. Idempotent.
///
/// Returns the PRESS NUMBER, which the caller quotes back to [`finish_stop_facts`] once its kill has
/// landed. A request assembling in between waits on that number (see [`wait_for_stop_facts`]) rather
/// than reading an empty or stale slot.
#[must_use]
pub fn stop_pool(at_seq: u64) -> u64 {
    PROCESS_HOLD.stop(at_seq)
}

/// #1044: record what the press ended, on the process cell the request path reads.
pub fn set_stop_facts(facts: StopFacts) {
    PROCESS_HOLD.set_stop_facts(facts);
}

/// #1064: the press is COMPLETE — publish the rest and wake the waiting request.
pub fn finish_stop_facts(press: u64, facts: StopFacts) {
    PROCESS_HOLD.finish_stop_facts(press, facts);
}

/// #1064: the press counter as it stands. A request reads this BEFORE shaping anything, so it waits
/// only for a press that started before it and never for one that has not happened yet.
#[must_use]
pub fn press_generation() -> u64 {
    PROCESS_HOLD.facts_seq.load(Ordering::SeqCst)
}

/// #1064: wait, bounded, for the facts of the NEWEST press. See [`PoolHold::wait_for_facts`].
#[must_use]
pub fn wait_for_stop_facts(bound: Duration) -> bool {
    PROCESS_HOLD.wait_for_facts(bound)
}

/// #1064: whether the facts of `press` are still incomplete, WITHOUT blocking.
#[must_use]
pub fn stop_facts_pending(press: u64) -> bool {
    PROCESS_HOLD.facts_done.load(Ordering::SeqCst) < press
}

/// #942: the answer-stop counter as an answer's round started. Read it once per round, then ask
/// [`answer_was_stopped`] before every call in it.
#[must_use]
pub fn answer_stop_generation() -> u64 {
    PROCESS_HOLD.answer_stop_generation()
}

/// #942: did a ctrl+k land since `seen`? `true` means the answer that started at `seen` is over:
/// its remaining calls are answered `stopped by the operator`, and the next request then goes out
/// at once carrying the stop line, so the key is ANSWERED in the same turn rather than ending it.
#[must_use]
pub fn answer_was_stopped(seen: u64) -> bool {
    PROCESS_HOLD.answer_was_stopped(seen)
}

/// #942: what the operator's stop allows of the request about to go out. The one decision point —
/// asked by the dispatch gate, by every call of a round, and (claiming) by the request assembler
/// that writes the stop sentence.
#[must_use]
pub fn answer_verdict(claim: bool) -> StopVerdict {
    PROCESS_HOLD.answer_verdict(claim)
}

/// #942: how many requests this press has forced out. The turn ends once the second has been
/// answered — two requests are the whole allowance, so the lead cannot keep talking.
#[must_use]
pub fn stop_admitted() -> u64 {
    PROCESS_HOLD.stop_admitted()
}

/// Lift an operator stop, so a pool may dispatch again.
///
/// #932: called from the DISPATCH seam only, and only once the lead has READ an operator message
/// that came after the key. Not from the submit — at the submit the lead has not read it, and
/// starting a row on it is the very bug.
pub fn resume_pool() {
    PROCESS_HOLD.resume();
}

/// #932: mirror the lead's read watermark into the process cell, so the plan act can ask whether
/// the operator's message is genuinely read. Called from the lead's two read sites.
pub fn note_pool_read(seq: u64) {
    PROCESS_HOLD.note_read(seq);
}

/// #942 review F-3: forget the read watermark on the process cell, for a test reusing it.
pub fn forget_pool_reads() {
    PROCESS_HOLD.forget_reads();
}

/// #942: forget the answer-stop counter. A test that takes `seen` and then awaits a model call is
/// otherwise answered by a neighbour's ctrl+k in the same process, and reports an `Aborted` result
/// no key in that test ever pressed. Reset under the same lock the pressing tests hold.
pub fn forget_pool_answers() {
    PROCESS_HOLD.forget_answers();
}

/// #932/#942: the ONE lock every test that moves the process-wide [`PROCESS_HOLD`] takes.
///
/// Lives here rather than in a test module because the rows are spread over `agent.rs` and
/// `agents.rs`; a `static` in either would serialise only its own file. Taking it first lifts the
/// stop and clears the two leaky counters (`resume_pool` clears the stop, but neither the read
/// watermark nor the answer counter ever fall) — a leak which made an unrelated row report reads
/// refused at 29 of 40 and `Aborted` turns no key in it pressed.
///
/// This is a stand-in for the real fix: the counter and the held ids belong to the SESSION, not the
/// process, so two sessions in one process (a print-mode host, an embedded agent) stop each other.
pub fn test_serial() -> std::sync::MutexGuard<'static, ()> {
    static SERIAL: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    let guard = SERIAL
        .get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    resume_pool();
    forget_pool_reads();
    forget_pool_answers();
    guard
}

/// #932: may a plan act lift the stop? True only when a stop is in force AND the lead has read an
/// operator message issued after the mark. The plan writers (`TodoWrite`, the planner split) ask
/// this before lifting, so a plan for an unread message lifts nothing.
#[must_use]
pub fn pool_may_lift_stop() -> bool {
    PROCESS_HOLD.has_read_past_stop()
}

/// #924 (5): the empty `TodoWrite` — retire the running passes, leaving any stop in force.
pub fn clear_pool() {
    PROCESS_HOLD.clear();
}

/// #942 point 5: record a run id the operator's ctrl+k ENDED, so its report opens no turn.
pub fn note_stopped_run(id: &str) {
    PROCESS_HOLD.note_stopped_run(id);
}

/// #942 review H1: retire this id — its RUN IS OVER, so the report just delivered was its last.
/// Only a report that closes the run may spend; asking is [`stopped_run_held`].
pub fn spend_stopped_run(id: &str) {
    PROCESS_HOLD.spend_stopped_run(id);
}

/// #942: drop an id's mark because a NEW run is beginning under it. The mark names a RUN, not an
/// id, and the pool starts a stopped row's id again after the operator's next request — without
/// this the mark outlived its run and the new one's report was held. Called at the spawn.
pub fn forget_stopped_run(id: &str) {
    PROCESS_HOLD.forget_stopped_run(id);
}

/// #942 point 5: is this run held, WITHOUT spending it? For a decision taken before the commit.
pub fn stopped_run_held(id: &str) -> bool {
    PROCESS_HOLD.stopped_run_held(id)
}

/// Whether an operator stop is in force. For the dispatch gate and for a test.
#[must_use]
pub fn pool_is_stopped() -> bool {
    PROCESS_HOLD.is_stopped()
}

/// The sequence the operator's stop was recorded at, `0` when not stopped (#932). A pool may start
/// again only once the lead has read an operator prompt with a greater sequence.
#[must_use]
pub fn pool_stopped_at() -> u64 {
    PROCESS_HOLD.stopped_at()
}

/// The process hold's retirement counter. Only a clear moves it, so a caller (or a test) can tell
/// "the pass was retired" from "nothing happened" without reaching into the cell.
#[must_use]
pub fn pool_generation() -> u64 {
    PROCESS_HOLD.generation()
}

/// One worker's share of a run: what it tallied, which rows it executed, and the leases it still
/// holds when its pass over the board ends.
struct WorkerOutcome {
    tally: RunReport,
    tasks: Vec<TaskReport>,
    held: Vec<(String, Lease)>,
}

/// The N-worker run loop over one persisted graph.
///
/// Construct it, adjust a knob if the defaults are wrong, and call [`Self::run`] with the subtasks
/// to work and the closure that performs one. Claiming, executing, heartbeating and retiring are
/// all here; choosing *which* subtasks are worth handing out is the planner's job, not this loop's.
pub struct Pool<'a> {
    claims: &'a Claims,
    journal: &'a Journal,
    workers: usize,
    lease_ms: u64,
    heartbeat_ms: u64,
    pace: &'a dyn Pace,
    /// #744: set by the owner of a background round to stop the workers from claiming any further
    /// row. Checked before every claim; `None` means "never cancelled", which is what every caller
    /// that runs a round synchronously wants.
    cancel: Option<&'a AtomicBool>,
    /// #924 (4): consulted before every claim. `None` is "no hold wired"; the production path
    /// always arms it through [`Pool::with_hold`].
    hold: Option<&'a PoolHold>,
}

impl<'a> Pool<'a> {
    /// A pool at this tree's defaults: [`DEFAULT_WORKERS`] worker, a 90 s lease refreshed every
    /// 15 s, and the real clock.
    ///
    /// Deliberately **one**, not `max_width_from_env()`: a pool constructed directly has no
    /// frontier to size it, and defaulting to the cap here would make every caller that forgot to
    /// choose a width stand up eight threads. A caller that knows its width — the only production
    /// one, `jack-core`'s `run_ready` — calls [`Self::with_workers`] with the frontier's answer.
    #[must_use]
    pub fn new(claims: &'a Claims, journal: &'a Journal) -> Self {
        Self {
            claims,
            journal,
            workers: DEFAULT_WORKERS,
            lease_ms: DEFAULT_LEASE_MS,
            heartbeat_ms: DEFAULT_HEARTBEAT_MS,
            pace: &REAL_TIME,
            cancel: None,
            hold: None,
        }
    }

    /// #744: stop claiming rows once `cancel` is set.
    ///
    /// The flag is read before every claim, so a pool whose owner gave up on the round runs at most
    /// the rows it had already claimed — an in-flight execution is opaque and cannot be force-killed,
    /// so teardown waits for it to return and then claims nothing further. This is the only
    /// cancellation the pool offers, deliberately: nothing here can abort a closure.
    #[must_use]
    pub fn with_cancel(mut self, cancel: &'a AtomicBool) -> Self {
        self.cancel = Some(cancel);
        self
    }

    /// #924 (4)/#932: the hold this pool is gated on, read at the claim seam.
    ///
    /// Distinct from [`Self::with_cancel`], and the difference is the point: a cancel ends the
    /// round for good. A stop also ENDS it — nothing waits on the hold, the round returns at once and
    /// a later DISPATCHED round carries on from the frontier once the stop has been lifted. That is
    /// why a row timing a `Pace::wait` to observe a stop hangs: nothing ever waits there.
    #[must_use]
    pub fn with_hold(mut self, hold: &'a PoolHold) -> Self {
        self.hold = Some(hold);
        self
    }

    /// Run this many workers. Zero is not a pool, so it is treated as one, and the width is
    /// clamped to [`MAX_WORKERS`] — the hard ceiling holds even for a caller that asks for more.
    #[must_use]
    pub fn with_workers(mut self, workers: usize) -> Self {
        self.workers = workers.clamp(1, MAX_WORKERS);
        self
    }

    /// Use this lease length and heartbeat cadence.
    #[must_use]
    pub fn with_lease(mut self, lease_ms: u64, heartbeat_ms: u64) -> Self {
        // A cadence at or past the lease length would renew only after the lease had already
        // expired — a worker that loses its own row — so keep the cadence inside the lease.
        self.lease_ms = lease_ms.max(1);
        self.heartbeat_ms = heartbeat_ms.clamp(1, self.lease_ms);
        self
    }

    /// Decide time and pacing elsewhere — a virtual clock in a test.
    #[must_use]
    pub fn with_pace(mut self, pace: &'a dyn Pace) -> Self {
        self.pace = pace;
        self
    }

    /// Work `subtasks` with this pool, calling `execute` for each row a worker wins.
    ///
    /// Each worker attempts every candidate once; the CAS decides the split, so workers never
    /// coordinate and never need to agree on a partition. A transient failure is *not* retried
    /// inside this run — it goes back to `Open` for a later round, which is what keeps a run
    /// bounded.
    ///
    /// # Errors
    ///
    /// [`PoolError`] when the store or the journal fails. A failing *subtask* is not an error
    /// here; it is an [`Outcome`], tallied in the report.
    pub fn run<F>(&self, subtasks: &[String], execute: F) -> Result<RunReport, PoolError>
    where
        F: Fn(&str) -> Result<Spent, Failure> + Sync,
    {
        // ONE sweep, before any worker starts. Not one per worker: `sweep` lists the directory and
        // then removes what is expired, so two concurrent sweeps can both list one file and the
        // loser's `remove_file` fails — a concurrent run would report a store fault for what is
        // just two workers seeing the same dead lease. One sweep also makes "expired leases are
        // reclaimed before anything is claimed" true by construction rather than by timing.
        let swept = self.claims.sweep(self.pace.now_ms())?;
        // The sweep decides *which* leases are dead; the journal records it, so a resumed session
        // replays a reclaimed row back to `Open` rather than to a claim nobody holds.
        //
        // #328: a dead lease is not an unfinished row. A row settles `Done` (or `Exhausted`) and KEEPS
        // its lease until the pass ends, so a leaked lease on a finished row expires and is swept on
        // the next run — and recording `Open` over `Done` re-arms it. `ready_subtasks` filters `Done`
        // faithfully; the sweep was putting the row back on the frontier behind it, which is the
        // re-offer of a succeeded subtask. Only a row still unfinished is reopened.
        for id in &swept {
            let current = self.journal.replay().ok().and_then(|g| g.state(id));
            if matches!(current, Some(NodeState::Done) | Some(NodeState::Exhausted)) {
                continue;
            }
            self.record_state(id, NodeState::Open)?;
        }

        // The journal is one append-only file, and `append` writes a line, flushes and syncs.
        // Serialising the appends is what keeps two workers' records from landing inside each
        // other. The lock is held for that one write and never across an execution.
        let writes = Mutex::new(());

        let mut total = RunReport {
            swept: swept.len(),
            ..RunReport::default()
        };

        // #609: how many subtasks are executing at this instant, and the highest value it ever
        // took. Bracketing the execution (not the claim) is what makes this a measurement of
        // concurrency rather than of the worker count: a worker that is refused a row, or that
        // finishes in microseconds, never inflates it. The peak is read into the report at the end,
        // so a caller sees what actually happened even when it asked for `self.workers`.
        let in_flight = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        // #609: provider pressure. Set when a worker sees a `Transient` failure — the class that
        // covers 429/503 and timeouts — and read before every claim. One refusal is enough to stop
        // the rest of the pool widening the pressure: the guard has to be in code, because the
        // model cannot see the provider's state and a prompt could not enforce it.
        let backoff = AtomicBool::new(false);

        // A scope, not detached threads: every worker is joined before the report returns, so a
        // caller that sees `Ok` knows nothing is still running behind it.
        thread::scope(|scope| -> Result<(), PoolError> {
            let mut handles = Vec::with_capacity(self.workers);
            for worker in 0..self.workers {
                let claims = self.claims;
                let journal = self.journal;
                let writes = &writes;
                let pace = self.pace;
                let in_flight = &in_flight;
                let peak = &peak;
                let backoff = &backoff;
                // Copied rather than read through `self` inside the closure: back-off is scoped to
                // a pool with width to lose, and the closure must not borrow `self` to decide it.
                let pool_width = self.workers;
                let (lease_ms, heartbeat_ms) = (self.lease_ms, self.heartbeat_ms);
                let cancel = self.cancel;
                let hold = self.hold;
                // #924 (5): the generation this worker's pass was built at. A bump retires the
                // pass; captured here, once, so a clear that lands mid-pass is seen next claim.
                let pass_generation = hold.map(PoolHold::generation);
                let execute = &execute;
                handles.push(scope.spawn(move || -> Result<WorkerOutcome, PoolError> {
                    let mut tally = RunReport::default();
                    // Every offered subtask gets a row. A row this worker executed carries its
                    // outcome and spend; a row it was refused gets a row with no outcome, so a
                    // refusal shows up in the report instead of as a missing subtask.
                    let mut tasks: BTreeMap<String, TaskReport> = BTreeMap::new();
                    // Leases still held when this pass ends, released by the caller after every
                    // worker has finished. A release here would put the row back on offer while a
                    // peer is still making its own attempt, and that peer would win it and run the
                    // work a second time.
                    let mut held: Vec<(String, Lease)> = Vec::new();
                    // A rotated start, so worker 0 begins at the first row and worker 1 at the
                    // second: the workers meet on the same rows early instead of neatly
                    // partitioning the board, which would be a split decided by iteration order
                    // rather than by the CAS.
                    let stride = worker % subtasks.len().max(1);
                    let order = subtasks.iter().cycle().skip(stride).take(subtasks.len());
                    for id in order {
                        // #609: provider pressure must not be WIDENED. Once any worker sees a
                        // `Transient` failure (429/503, timeout), the peers that have not claimed
                        // yet stop taking new rows, so the pool does not push more concurrent
                        // requests at a provider that is already refusing them.
                        //
                        // Scoped to `> 1` on purpose: backing off is a reduction in WIDTH, and a
                        // pool of one has no width to reduce. Stopping there would not be a smaller
                        // pool, it would be a pool that abandons the rest of its frontier — the rows
                        // behind a retried one are still work to do, and a single executor is
                        // exactly the case that must keep going.
                        if pool_width > 1 && backoff.load(Ordering::SeqCst) {
                            break;
                        }
                        // #744: the owner of a background round gave up on it. Stop claiming, but
                        // let a row already claimed finish: an execution is opaque and cannot be
                        // aborted, and the rows this worker DID claim are still settled and
                        // released below rather than stranded.
                        if cancel.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
                            break;
                        }
                        // #924 (4)/#932: the operator's keys, read HERE — before the claim.
                        //
                        // ctrl+k ENDS the round, so a stopped pool hands out no further row; what
                        // makes it a stop rather than a cancel is the settle arm below, which puts
                        // an already-running row back to `Open`. A later DISPATCH starts the next
                        // round; the mark is lifted only once the lead has read an operator message
                        // that came after the key (checked at the dispatch seam, not here).
                        if let Some(hold) = hold {
                            // (5) The plan was cleared: this pass is built from rows that no longer
                            // exist, so retire it rather than let it claim into the next plan.
                            if Some(hold.generation()) != pass_generation {
                                break;
                            }
                            if hold.is_stopped() {
                                break;
                            }
                        }
                        match claims.claim(id, pace.now_ms(), lease_ms) {
                            Ok(lease) => {
                                tally.claimed += 1;
                                // #782 (a): the CAS is the one moment a row is genuinely IN FLIGHT,
                                // so it is the moment to say so in the graph. `Running` had no writer
                                // on this path at all — `TodoWrite`'s `in_progress` was the only one
                                // in the tree, and only for `todo-*` rows — so a planner-minted row
                                // never read `Running`, `Frontier`'s ready count could not leave 0 on
                                // a pool, and its `ready_total() > 1` branch arm was unreachable by
                                // construction: `ready=0 stalled=1` was a fixed point, not a
                                // transient.
                                //
                                // Written AFTER the CAS, never before: a row another worker won is
                                // already `Running` and must not be described twice. Every settle arm
                                // below overwrites it (`Done`, or `retry_state_for`'s `Open` /
                                // `Exhausted`), so this record only ever describes a run that is
                                // still going and never fights a settle write. `Lost` writes nothing,
                                // correctly: the peer that took the row owns its state. The one way
                                // it can outlive the run is a `?` return, and the next run's sweep
                                // reclaims that to `Open`.
                                record(journal, writes, id, NodeState::Running)?;
                                // #609: bracket the EXECUTION, and take the peak before the `?`
                                // so a failing run still releases its slot rather than leaving a
                                // phantom worker counted.
                                let concurrent = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                                peak.fetch_max(concurrent, Ordering::SeqCst);
                                let ran =
                                    work(id, claims, pace, lease_ms, heartbeat_ms, &lease, execute);
                                in_flight.fetch_sub(1, Ordering::SeqCst);
                                let (outcome, spent) = ran?;
                                // #609: a transient failure is provider pressure (429/503,
                                // timeout). Record it for the WHOLE pool before continuing, so the
                                // peers that have not claimed yet back off too.
                                if outcome == Outcome::Retried {
                                    backoff.store(true, Ordering::SeqCst);
                                }
                                tasks.insert(
                                    id.clone(),
                                    TaskReport {
                                        id: id.clone(),
                                        outcome: Some(outcome),
                                        spent,
                                    },
                                );
                                match outcome {
                                    Outcome::Done => {
                                        // #932: a STOP during the row outranks the row's own
                                        // result. The operator stopped the helpers, so what this
                                        // child produced is unproven: the row goes back to `Open`
                                        // rather than recording a `Done` nobody is waiting on, and
                                        // it stays out of the `done` tally for the same reason.
                                        if hold.is_some_and(PoolHold::is_stopped) {
                                            record(journal, writes, id, NodeState::Open)?;
                                            held.push((id.clone(), lease));
                                            tally.retried += 1;
                                        } else {
                                            record(journal, writes, id, NodeState::Done)?;
                                            held.push((id.clone(), lease));
                                            tally.done += 1;
                                        }
                                    }
                                    Outcome::Retried => {
                                        // Back to `Open` AND held to the end: the state is what
                                        // tells the planner it may hand the row out again, and
                                        // holding the lease keeps it from being re-run inside this
                                        // run, which the module's contract says it never is.
                                        record(
                                            journal,
                                            writes,
                                            id,
                                            retry_state_for(&Failure::Transient),
                                        )?;
                                        held.push((id.clone(), lease));
                                        tally.retried += 1;
                                    }
                                    Outcome::Exhausted => {
                                        // #932: same rule as `Done` above — a stop leaves the row
                                        // `Open`, not `Exhausted`. Every stopped row must come back
                                        // as work still to do, so a stop cannot quietly spend the
                                        // row's hard-failure budget on a round nobody read.
                                        if hold.is_some_and(PoolHold::is_stopped) {
                                            record(journal, writes, id, NodeState::Open)?;
                                            held.push((id.clone(), lease));
                                            tally.retried += 1;
                                        } else {
                                            record(
                                                journal,
                                                writes,
                                                id,
                                                retry_state_for(&Failure::Hard),
                                            )?;
                                            held.push((id.clone(), lease));
                                            tally.exhausted += 1;
                                        }
                                    }
                                    Outcome::Parked => {
                                        // #973: the row is still running out of sight, so it is
                                        // parked rather than retired. Held like every other row so
                                        // this run cannot hand it out again, and counted apart from
                                        // `exhausted` because nothing failed.
                                        //
                                        // #932's stop rule does not apply: a row that moved to the
                                        // background is not a row a stop interrupted, it is a row a
                                        // stop left exactly where the sequence wants it.
                                        record(
                                            journal,
                                            writes,
                                            id,
                                            retry_state_for(&Failure::Parked),
                                        )?;
                                        held.push((id.clone(), lease));
                                        tally.parked += 1;
                                    }
                                    Outcome::Lost => {
                                        // The sweep gave the row to someone else. Record nothing —
                                        // the row is no longer ours to describe — and do not
                                        // release, since the token would be refused anyway.
                                        tally.lost += 1;
                                    }
                                }
                            }
                            // Ordinary contention. Move on to the next row.
                            Err(ClaimError::AlreadyClaimed { .. }) => {
                                tally.already_claimed += 1;
                                tasks.entry(id.clone()).or_insert_with(|| TaskReport {
                                    id: id.clone(),
                                    outcome: None,
                                    spent: Spent::default(),
                                });
                            }
                            Err(err) => return Err(PoolError::Claim(err)),
                        }
                    }
                    Ok(WorkerOutcome {
                        tally,
                        tasks: tasks.into_values().collect(),
                        held,
                    })
                }));
            }
            let mut merged: BTreeMap<String, TaskReport> = BTreeMap::new();
            let mut all_held: Vec<(String, Lease)> = Vec::new();
            for handle in handles {
                let outcome = handle.join().expect("a worker thread panicked")?;
                let tally = outcome.tally;
                total.claimed += tally.claimed;
                total.done += tally.done;
                total.retried += tally.retried;
                total.exhausted += tally.exhausted;
                // #973: parked is its own bucket, not folded into either neighbour — a parked row
                // neither finished (`done`) nor gave up (`exhausted`), and a caller that reads only
                // the failure counts would otherwise see a round that ran and report nothing.
                total.parked += tally.parked;
                total.already_claimed += tally.already_claimed;
                total.lost += tally.lost;
                for task in outcome.tasks {
                    // An execution outranks a refusal: the row really did run, so its row wins
                    // over the "never executed" row a refusing worker contributed for the same id.
                    let replace = match merged.get(&task.id) {
                        None => true,
                        Some(existing) => existing.outcome.is_none() && task.outcome.is_some(),
                    };
                    if replace {
                        merged.insert(task.id.clone(), task);
                    }
                }
                all_held.extend(outcome.held);
            }
            // Every worker has finished attempting every row, so no peer can re-offer a row
            // released here — the exactly-once guarantee this loop exists to provide.
            for (id, lease) in &all_held {
                release_held(self.claims, id, lease)?;
            }
            total.tasks = merged.into_values().collect();
            // #609: the measured peak, read only after every worker has been joined — so the
            // number is final rather than a snapshot of a run that was still going.
            total.max_width_used = peak.load(Ordering::SeqCst);
            Ok(())
        })?;

        Ok(total)
    }

    /// Append one state record outside a worker (used for the sweep's reclamations).
    fn record_state(&self, id: &str, state: NodeState) -> Result<(), PoolError> {
        self.journal.append(&GraphEvent::State {
            id: id.to_string(),
            state,
            ts: 0,
        })?;
        Ok(())
    }
}

/// Release a lease this run still holds, after every worker has finished its pass.
///
/// A `NotHolder` here is not a fault: the sweep may have reclaimed the row between the last worker
/// finishing and this release, in which case the row already belongs to someone else and there is
/// nothing left to give back. Anything else is a real store failure.
fn release_held(claims: &Claims, id: &str, lease: &Lease) -> Result<(), PoolError> {
    match claims.release(id, &lease.token) {
        Ok(()) | Err(ClaimError::NotHolder { .. }) | Err(ClaimError::NotClaimed(_)) => Ok(()),
        Err(err) => Err(PoolError::Claim(err)),
    }
}

/// Append one state transition, serialised against the other workers.
fn record(
    journal: &Journal,
    writes: &Mutex<()>,
    id: &str,
    state: NodeState,
) -> Result<(), PoolError> {
    let _serialised = writes.lock().expect("journal write lock");
    journal.append(&GraphEvent::State {
        id: id.to_string(),
        state,
        ts: 0,
    })?;
    Ok(())
}

/// Run one claimed subtask with its lease kept alive, and classify how it ended.
///
/// The execution and the heartbeat run on two threads because they are two different clocks: the
/// closure blocks for however long the work takes, while the heartbeat has to fire on a fixed
/// cadence regardless. `thread::scope` guarantees the executor is joined before this returns, and
/// the flag they share is atomic, so no lock is ever held across the work.
fn work<F>(
    id: &str,
    claims: &Claims,
    pace: &dyn Pace,
    lease_ms: u64,
    heartbeat_ms: u64,
    lease: &Lease,
    execute: &F,
) -> Result<(Outcome, Spent), PoolError>
where
    F: Fn(&str) -> Result<Spent, Failure> + Sync,
{
    // The executor sets it once, on the way out, and the heartbeat only reads it — so the lock is
    // never held across the work, and the condvar carries the one wake a cadence can be spared.
    let finished = Finished::new();
    let result: Mutex<Option<Result<Spent, Failure>>> = Mutex::new(None);
    // Set when a heartbeat is refused, which means the sweep already gave the row away.
    let lost = AtomicBool::new(false);

    thread::scope(|scope| -> Result<(), PoolError> {
        scope.spawn(|| {
            // The signal must be set even when the work PANICS. Without this, a panicking
            // executor leaves the heartbeat loop below waiting for a thread that has already died:
            // the signal is never marked, every cadence finds the work unfinished, and the pool
            // hangs instead of unwinding. The guard runs on the panic path too, so the loop always
            // terminates; `thread::scope` then re-raises the panic once the loop has broken.
            struct MarkDoneOnDrop<'a>(&'a Finished);
            impl Drop for MarkDoneOnDrop<'_> {
                fn drop(&mut self) {
                    self.0.mark();
                }
            }
            let _finished = MarkDoneOnDrop(&finished);
            let outcome = execute(id);
            *result.lock().expect("result lock") = Some(outcome);
        });

        // Wait one cadence before the first heartbeat: the claim was just written, so the lease is
        // brand new, and renewing immediately would only spend store writes.
        //
        // #666: the wait is abandoned as soon as the subtask finishes, and the pre-check below
        // catches a subtask that finished before the loop was even reached. Before this, a worker
        // that returned in milliseconds still slept a full cadence before noticing, and each such
        // subtask added up to 15 s of dead time to the turn that dispatched it.
        loop {
            // Pre-check: a settled executor has nothing to renew, so do not start a cadence at
            // all. This is what makes a subtask that returns in milliseconds cost nothing — it
            // would otherwise pay a whole cadence just to discover it was already done.
            if finished.is_done() {
                break;
            }
            // The wait itself also returns early, so a subtask that finishes mid-cadence stops
            // costing the rest of it. Either way a settled executor must not beat: that write
            // would renew a row about to be retired.
            if pace.wait_for(heartbeat_ms, &finished) {
                break;
            }
            match claims.heartbeat(id, &lease.token, pace.now_ms(), lease_ms) {
                // Renewed. Keep waiting for the work.
                Ok(_) => {}
                // The sweep took the row while we were still working it. Stop renewing at once:
                // the row now belongs to someone else, and a renewal would be this worker
                // resurrecting a lease it no longer holds.
                Err(ClaimError::NotHolder { .. } | ClaimError::NotClaimed(_)) => {
                    lost.store(true, Ordering::Release);
                    break;
                }
                Err(err) => return Err(PoolError::Claim(err)),
            }
        }
        Ok(())
    })?;

    // The executor has been joined by the scope above, so the result is settled. Taken out of the
    // mutex first: a guard held across the `match` would still be borrowed when `result` drops.
    let settled = result.lock().expect("result lock").take();
    let spent = match &settled {
        Some(Ok(spent)) => *spent,
        // The work happened even when its result is discarded, so the spend is still reported.
        Some(Err(_)) | None => Spent::default(),
    };

    // Lost is decided by the STORE, not by whether a heartbeat happened to observe the sweep.
    //
    // The heartbeat loop above can miss the loss entirely: it only looks once per cadence, and if
    // the execution finishes between two beats it breaks on `done` without ever asking. A flag
    // that only a refused heartbeat sets would therefore make `Lost` a race — and the wrong way
    // round, because a subscription whose lease was reclaimed would be reported `Done` and its
    // result written over the new holder's row. Asking the store here is the one check that is
    // true regardless of timing, and it is cheap: one read of a file this worker just held.
    let still_held = claims.holds(id, &lease.token).map_err(PoolError::Claim)?;
    if lost.load(Ordering::Acquire) || !still_held {
        return Ok((Outcome::Lost, spent));
    }
    let outcome = match settled {
        Some(Ok(_)) => Outcome::Done,
        // The two classes differ in the STATE they record, and `retry_state_for` is the one place
        // that decides which — this function must not re-derive it, or the two would drift.
        Some(Err(Failure::Transient)) => Outcome::Retried,
        Some(Err(Failure::Hard)) => Outcome::Exhausted,
        // #973: still running out of sight. Not a failure, so not `Exhausted` — the row must stay
        // the plan's next step rather than being retired.
        Some(Err(Failure::Parked)) => Outcome::Parked,
        // No result without a panic, and a panic would already have propagated. Treat it as a hard
        // failure rather than as success.
        None => Outcome::Exhausted,
    };
    Ok((outcome, spent))
}

/// The lease the split tests run under, instead of the 90 s default.
///
/// A [`VirtualClock`] is shared by every worker and its `wait` charges a whole
/// [`DEFAULT_HEARTBEAT_MS`] cadence per beat, so a pool of instant executors expires a live lease
/// on store time it never spent on work (#857). The widest case here is `workers × rows` beats of
/// one cadence — 4 x 12 x 15 s = 720 s — so this is sized from that, not tuned to a passing run.
#[cfg(test)]
const SPLIT_LEASE_MS: u64 = 720_000;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NodeKind;
    use serde_json::Value;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU64;
    use std::sync::Arc;
    use std::time::Instant;

    /// A clock that only moves when something waits on it.
    ///
    /// This is the whole reason [`Pace`] exists: the tests drive a claim to the exact millisecond
    /// of its expiry without sleeping, so the verdict is arithmetic rather than however many
    /// milliseconds the machine happened to take.
    struct VirtualClock {
        now: AtomicU64,
        waits: AtomicU64,
    }

    impl VirtualClock {
        fn new(start: u64) -> Self {
            Self {
                now: AtomicU64::new(start),
                waits: AtomicU64::new(0),
            }
        }

        fn waits(&self) -> u64 {
            self.waits.load(Ordering::Relaxed)
        }
    }

    impl Pace for VirtualClock {
        fn now_ms(&self) -> u64 {
            self.now.load(Ordering::Relaxed)
        }

        fn wait(&self, ms: u64) {
            self.now.fetch_add(ms, Ordering::Relaxed);
            self.waits.fetch_add(1, Ordering::Relaxed);
            // No sleep: waiting on this clock costs nothing and moves time deterministically.
        }
    }

    /// #924 review (F-3): a `cd` typed INSIDE a command moves only the child shell, so the cell a
    /// brief is rendered from keeps the directory the session actually works in. Pinned at the root
    /// cause — the directory is handed to the child by value — rather than through the tool.
    #[test]
    fn a_cd_inside_a_command_does_not_move_the_session_dir() {
        let here = scratch("cd-here");
        let there = scratch("cd-there");
        set_session_dir(&here);
        let out = std::process::Command::new("sh")
            .args(["-c", &format!("cd {} && pwd", there.display())])
            .current_dir(&here)
            .output()
            .expect("sh runs");
        assert!(
            String::from_utf8_lossy(&out.stdout).trim() == there.display().to_string(),
            "precondition: the CHILD shell did move, which is the trap this row guards"
        );
        assert_eq!(
            session_dir(),
            Some(here.clone()),
            "the session's cell still holds the directory the session works in"
        );
        clear_session_dir();
        let _ = std::fs::remove_dir_all(&here);
        let _ = std::fs::remove_dir_all(&there);
    }

    fn scratch(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("jack-workers-{tag}-{}-{seq}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    /// Journal a subtask so the state records the pool writes are accepted by the fold.
    fn seed(journal: &Journal, ids: &[&str]) {
        for id in ids {
            journal
                .append(&GraphEvent::Node {
                    id: (*id).to_string(),
                    kind: NodeKind::Subtask,
                    ts: 0,
                    fields: Value::Null,
                })
                .expect("journal the subtask");
        }
    }

    /// The width cap parse: it defaults to the ceiling, may only lower it, and never raises it.
    ///
    /// #609 replaced the fixed-size `JACK_GRAPH_WORKERS` parse with this one, so the invariant to
    /// pin is the direction of the clamp: `9999` must land on [`MAX_WORKERS`], never above it, and
    /// every unparseable value must fall back to the default rather than failing the session.
    #[test]
    fn the_width_cap_defaults_to_the_ceiling_and_clamps_what_it_accepts() {
        assert_eq!(max_width_from(None), DEFAULT_MAX_WORKERS);
        assert_eq!(max_width_from(Some("1")), 1);
        assert_eq!(max_width_from(Some("4")), 4);
        assert_eq!(
            max_width_from(Some(" 8 ")),
            8,
            "surrounding space is trimmed"
        );
        // Zero is not a pool, and the cap may not be lower than one worker.
        assert_eq!(max_width_from(Some("0")), DEFAULT_MAX_WORKERS, "zero");
        assert_eq!(max_width_from(Some("-3")), DEFAULT_MAX_WORKERS, "negative");
        assert_eq!(
            max_width_from(Some("many")),
            DEFAULT_MAX_WORKERS,
            "not a number"
        );
        assert_eq!(max_width_from(Some("")), DEFAULT_MAX_WORKERS, "empty");
        assert_eq!(
            max_width_from(Some("9999")),
            MAX_WORKERS,
            "the ceiling holds — this knob can only lower it"
        );
        assert_eq!(
            MAX_WORKERS, 8,
            "the hard ceiling is eight; a larger pool is not a supported configuration"
        );
    }

    // ---- #924: the operator's two controls over a running pool -------------------------------
    //
    // Both arm a PRIVATE hold in an `Arc`, so a row is independent of the process cell and of every
    // other test in the binary. Nothing parks on a hold since #932 — a stopped round RETURNS — so a
    // row drives the seam itself (a second round, or a clear) rather than waking a parked worker.

    /// #924 (4)/#932: ctrl+k stops the pool CLAIMING, and a later DISPATCH round carries on.
    ///
    /// The reported shape is what this pins: the operator stopped a child, the planner started the
    /// next row at once, so ctrl+k could only ever stop one. A stopped pool must hand out nothing —
    /// and, since #932, it does that by ENDING the round at the claim seam instead of parking a
    /// worker there. So the first round returns AT ONCE with nothing claimed, and a SECOND round,
    /// taken once the seam has lifted the mark, hands out both rows. That two-round shape is the
    /// correction: the old row waited on a park that no longer happens and hung on CI for it.
    #[test]
    fn a_stopped_pool_claims_nothing_and_the_next_round_does() {
        let dir = scratch("held");
        let claims = Claims::new(dir.join("claims"));
        let journal = Journal::new(dir.join("graph.jsonl"));
        seed(&journal, &["one", "two"]);

        let clock = Arc::new(VirtualClock::new(1_000));
        let hold = Arc::new(PoolHold::new());
        let pool = Pool::new(&claims, &journal)
            .with_workers(1)
            .with_pace(clock.as_ref())
            .with_hold(hold.as_ref());

        // Held BEFORE the round starts, so it cannot win a row on its way into the first claim.
        // A real sequence: `0` is the "not stopped" sentinel, so `stop(0)` would read as no stop.
        hold.stop(1);

        // No resumer thread: the round simply ENDS at the seam. This is the whole behaviour change —
        // nobody parks a worker on a hold, so a row that waited for a `Pace::wait` hung for ever.
        let stopped = pool
            .run(&["one".to_string(), "two".to_string()], |_id| {
                Ok(Spent::default())
            })
            .expect("the pool must run");
        assert_eq!(stopped.claimed, 0, "a stopped round hands out no row");
        assert_eq!(stopped.done, 0);
        for id in ["one", "two"] {
            assert_eq!(
                journal.replay().expect("replay").state(id),
                None,
                "{id} is untouched, so the next plan still finds it"
            );
        }

        // The seam lifts the mark (what the lead reading a later operator message does), and the
        // next round, taken afresh, hands both rows out.
        hold.resume();
        let resumed = pool
            .run(&["one".to_string(), "two".to_string()], |_id| {
                Ok(Spent::default())
            })
            .expect("the pool must run");

        assert_eq!(resumed.claimed, 2, "both rows run once the stop is lifted");
        assert_eq!(resumed.done, 2);
        let graph = journal.replay().expect("replay");
        for id in ["one", "two"] {
            assert_eq!(
                graph.state(id),
                Some(NodeState::Done),
                "{id} survived the stop — a stop is not a cancel"
            );
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// #932: a stop that lands DURING a row puts the row back to `Open`, never `Done`.
    ///
    /// This is the half of the reported bug the hold alone cannot cover. Stopping only the claim
    /// still records whatever was in flight as finished, so the operator's key spends the row: the
    /// child's work was never read, yet the frontier loses it. Every stopped row has to come back as
    /// work still to do, and it must not be counted done either.
    #[test]
    fn a_stop_during_a_row_returns_it_to_open_rather_than_done() {
        let dir = scratch("stopped-mid-row");
        let claims = Claims::new(dir.join("claims"));
        let journal = Journal::new(dir.join("graph.jsonl"));
        seed(&journal, &["inflight"]);

        let clock = Arc::new(VirtualClock::new(1_000));
        let hold = Arc::new(PoolHold::new());
        let pool = Pool::new(&claims, &journal)
            .with_workers(1)
            .with_pace(clock.as_ref())
            .with_hold(hold.as_ref());

        // Stopped from INSIDE the execution, which is the only place the row is genuinely in
        // flight: the claim has already been taken, so this key cannot stop the row being started —
        // it has to stop it being settled instead.
        let presser = Arc::clone(&hold);
        let report = pool
            .run(&["inflight".to_string()], move |_id| {
                presser.stop(9);
                Ok(Spent::default())
            })
            .expect("the pool must run");

        assert_eq!(report.claimed, 1, "the row had already been claimed");
        assert_eq!(
            report.done, 0,
            "a stopped row is unproven, so it is not tallied finished"
        );
        assert_eq!(
            report.retried, 1,
            "it is tallied back to the frontier instead"
        );
        assert_eq!(
            journal.replay().expect("replay").state("inflight"),
            Some(NodeState::Open),
            "the next plan must find the row again"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// #924 (5): an empty `TodoWrite` retires the running pass and does NOT lift the operator's stop.
    ///
    /// Distinct from the stop above, and the difference is the point: the plan the pass was built
    /// from is gone, so letting it carry on would claim rows into a plan nobody re-sent. Since #932
    /// the pass already ENDS at the claim seam, so the retirement is observable as the generation
    /// bump rather than as a parked worker waking up — and the row also pins that a clear is not a
    /// resume: the mark survives it, so the next round, taken while the stop is still in force,
    /// still hands out nothing, while the rows stay claimable by the plan after that.
    ///
    /// The mark is bound to the RUN, not to the id: a NEW run under the same id starts unheld.
    ///
    /// The pool starts `todo-3` again after the operator's next request. With the mark left on the
    /// id, that fresh run's report matched a stop that had already been folded and was held — the
    /// row went silent while it worked (#942, gate966/971/974).
    #[test]
    fn a_new_run_under_the_same_id_is_not_held() {
        let hold = PoolHold::new();
        hold.note_stopped_run("todo-3");
        assert!(hold.stopped_run_held("todo-3"), "the stopped run is held");

        // The spawn of the NEXT run under that id forgets it.
        hold.forget_stopped_run("todo-3");
        assert!(
            !hold.stopped_run_held("todo-3"),
            "a new run under a reused id must not be taken for the stopped one"
        );

        // And the stop itself is untouched: only the id's mark goes.
        hold.stop(7);
        assert!(hold.is_stopped() && hold.stopped_at() == 7);
        hold.forget_stopped_run("todo-3");
        assert!(hold.is_stopped(), "forgetting an id does not lift the stop");
    }

    /// #1058: a LIFT inside one turn must give the sentence back to the next press.
    ///
    /// The operator's message is folded into the turn the first key opened, the lead's `TodoWrite`
    /// lifts the stop, the turn works on, and the operator keys again — still in the same turn, so
    /// `begin_turn` does not run between the two presses. `resume` clears the facts and the count
    /// but left `turn_told` standing, so the second key's sentence was claimed-then-dropped and the
    /// lead was never told what the second key ended.
    #[test]
    fn a_press_after_a_lift_is_told_again() {
        let hold = PoolHold::new();
        hold.stop(1);
        assert!(hold.claim_turn_sentence(), "the first press is told");

        // The operator speaks, the plan act lifts the stop; the turn runs on with no new begin_turn.
        hold.note_read(2);
        hold.resume();

        hold.stop(3);
        assert!(
            hold.claim_turn_sentence(),
            "the second press is a different stop and must be told"
        );
    }

    /// The other half of #1058: with NO lift in between, two presses stay ONE sentence per turn.
    ///
    /// That is the #942 review (6) rule and it must not be lost to the fix above — the second key of
    /// a genuinely double tap adds to the same stop, and the lead is told once, not twice.
    #[test]
    fn a_second_press_without_a_lift_stays_untold() {
        let hold = PoolHold::new();
        hold.stop(1);
        assert!(hold.claim_turn_sentence(), "the first press is told");
        hold.stop(2);
        assert!(
            !hold.claim_turn_sentence(),
            "a second press inside the same stop is the same sentence"
        );
    }

    /// #1064 point 2: `still_running` is a STATE; the rows are history.
    ///
    /// The second key usually does end the survivor. A merge kept the first press's pid, so the lead
    /// and the screen line went on saying STILL RUNNING about a process the second press had killed.
    /// `ended` is history and must keep BOTH presses' rows.
    #[test]
    fn a_second_press_replaces_still_running_and_keeps_the_rows() {
        let hold = PoolHold::new();
        hold.stop(1);
        hold.set_stop_facts(StopFacts {
            ended: vec![EndedRun {
                title: "helper-a".into(),
                command: Some("sleep 7".into()),
                secs: 0,
                ending: false,
            }],
            found_nothing: false,
            not_started: Vec::new(),
            still_running: vec![StillRunning {
                command: "sleep 7".into(),
                pid: 7,
            }],
        });

        hold.stop(2);
        hold.set_stop_facts(StopFacts {
            ended: vec![EndedRun {
                title: "helper-b".into(),
                command: Some("sleep 8".into()),
                secs: 0,
                ending: false,
            }],
            found_nothing: false,
            not_started: Vec::new(),
            still_running: Vec::new(),
        });

        let facts = hold.stop_facts().expect("a press is recorded");
        assert!(
            facts.still_running.is_empty(),
            "the newest press is the state and it found nothing left: {:?}",
            facts.still_running
        );
        assert_eq!(
            facts.ended.len(),
            2,
            "the rows are history and keep both presses: {:?}",
            facts.ended
        );
    }

    #[test]
    fn a_clear_retires_the_running_pass_without_lifting_the_stop() {
        let dir = scratch("cleared");
        let claims = Claims::new(dir.join("claims"));
        let journal = Journal::new(dir.join("graph.jsonl"));
        seed(&journal, &["stale", "stale2"]);

        let clock = Arc::new(VirtualClock::new(1_000));
        let hold = Arc::new(PoolHold::new());
        let pool = Pool::new(&claims, &journal)
            .with_workers(1)
            .with_pace(clock.as_ref())
            .with_hold(hold.as_ref());

        // A REAL sequence: `stop(0)` stores 0, which `is_stopped` reads as "not stopped", so the
        // "the mark survives" assertion below would pass for the wrong reason (#932).
        hold.stop(7);

        let stopped = pool
            .run(&["stale".to_string(), "stale2".to_string()], |_id| {
                Ok(Spent::default())
            })
            .expect("the pool must run");
        assert_eq!(
            stopped.claimed, 0,
            "a stopped pass claims none of the rows it was built from"
        );

        // The empty list: release AND retire. The generation is what proves the retire landed.
        let before = hold.generation();
        hold.clear();
        assert_eq!(
            hold.generation(),
            before + 1,
            "a clear retires the pass it was built from"
        );

        // Not a resume: the mark is still in force, so another round hands out nothing.
        let after_clear = pool
            .run(&["stale".to_string(), "stale2".to_string()], |_id| {
                Ok(Spent::default())
            })
            .expect("the pool must run");
        assert_eq!(after_clear.claimed, 0, "a clear must not lift the stop");
        assert!(
            hold.is_stopped() && hold.stopped_at() == 7,
            "a clear retires the pass but must NOT lift the operator's stop: only the lead \
             reading a later operator message may, and a model call cannot"
        );

        // Never claimed, so the fold still has no state for it; `None` reads as open, which is the
        // frontier the next plan must find. A claim that was then undone would show `Open` instead.
        assert!(matches!(
            journal.replay().expect("replay").state("stale"),
            None | Some(NodeState::Open)
        ));
        assert!(
            claims.claim("stale", 2_000, DEFAULT_LEASE_MS).is_ok(),
            "the row is claimable again by the next plan"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// #924: a cancel and a stop together still END the pass — neither wedges it, and the row is
    /// not spent.
    ///
    /// A teardown used to be the thing that unstuck a parked worker. Nothing parks now, so the row
    /// pins the pair instead: a pass that is both cancelled and stopped returns AT ONCE with
    /// nothing claimed, leaves the row `Open` (unclaimed, so the next plan finds it), and — with
    /// the stop then lifted and the cancel cleared — the next round runs it. Both controls stay
    /// live, and neither can wedge the pool against the other.
    #[test]
    fn a_cancel_and_a_stop_still_end_the_pass_instead_of_wedging_it() {
        let dir = scratch("held-cancel");
        let claims = Claims::new(dir.join("claims"));
        let journal = Journal::new(dir.join("graph.jsonl"));
        seed(&journal, &["stuck"]);

        let clock = Arc::new(VirtualClock::new(1_000));
        let hold = Arc::new(PoolHold::new());
        let cancel = AtomicBool::new(false);
        let pool = Pool::new(&claims, &journal)
            .with_workers(1)
            .with_pace(clock.as_ref())
            .with_cancel(&cancel)
            .with_hold(hold.as_ref());

        // A real sequence: `0` is the "not stopped" sentinel, so `stop(0)` stops nothing (#932).
        hold.stop(1);
        cancel.store(true, Ordering::SeqCst);
        let report = pool
            .run(&["stuck".to_string()], |_id| Ok(Spent::default()))
            .expect("the pool must run");

        assert_eq!(report.claimed, 0, "a held row is never claimed");
        assert_eq!(
            journal.replay().expect("replay").state("stuck"),
            None,
            "and it is left for the next plan, not spent"
        );

        // Both controls released: the row is picked up again, so the pass above merely returned.
        cancel.store(false, Ordering::SeqCst);
        hold.resume();
        let after = pool
            .run(&["stuck".to_string()], |_id| Ok(Spent::default()))
            .expect("the pool must run");
        assert_eq!(after.claimed, 1, "the row runs once both controls release");
        assert_eq!(after.done, 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A heartbeat keeps a lease alive past the instant it would otherwise have expired.
    ///
    /// The executor blocks until enough cadences have passed to carry the store clock beyond the
    /// lease's FIRST expiry, so the renewal is proven to have happened *while* the work was still
    /// running — the case that matters, because a worker that renews only after it finishes has
    /// already lost the lease it was working under.
    #[test]
    fn a_heartbeat_keeps_a_lease_alive_past_its_original_expiry() {
        let dir = scratch("alive");
        let claims = Claims::new(dir.join("claims"));
        let journal = Journal::new(dir.join("graph.jsonl"));
        seed(&journal, &["long"]);

        const START_MS: u64 = 1_000;
        // Enough cadences to carry the clock strictly past START + lease.
        let cadences_past_expiry = DEFAULT_LEASE_MS / DEFAULT_HEARTBEAT_MS + 1;
        let clock = Arc::new(VirtualClock::new(START_MS));

        let pool = Pool::new(&claims, &journal)
            .with_workers(1)
            .with_lease(DEFAULT_LEASE_MS, DEFAULT_HEARTBEAT_MS)
            .with_pace(clock.as_ref());

        let watch = Arc::clone(&clock);
        let report = pool
            .run(&["long".to_string()], move |id| {
                assert_eq!(id, "long");
                // Bounded on WALL-CLOCK, not just on the cadence count. The count only advances
                // while the heartbeat loop is running, so if the heartbeat stops early — precisely
                // what this test exists to catch, e.g. a renewal that leaves the lease expired —
                // an unbounded spin would never reach it and the run would HANG instead of
                // failing. A broken heartbeat must produce a red assertion, not a stuck suite.
                let deadline = Instant::now() + Duration::from_secs(10);
                while watch.waits() < cadences_past_expiry && Instant::now() < deadline {
                    thread::yield_now();
                }
                Ok(Spent::default())
            })
            .expect("the pool must run");

        assert_eq!(report.claimed, 1);
        assert_eq!(
            report.done, 1,
            "the work finished after its lease was renewed"
        );
        assert_eq!(report.lost, 0, "a heartbeated lease is never swept");
        // The store clock really did cross the original expiry while the row was held.
        assert!(
            clock.now_ms() > START_MS + DEFAULT_LEASE_MS,
            "the run must outlive the original expiry to prove anything: reached {}",
            clock.now_ms()
        );
        // Retired, so the claim file is gone.
        assert_eq!(claims.holder("long").expect("read"), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A worker whose lease is swept mid-execution discards its result instead of recording it.
    ///
    /// A tiny lease against an equally tiny cadence, so the store clock passes the expiry while the
    /// work is still running — the case a `sweep` from another process creates. The assertion that
    /// matters is the *negative* one: the pool must not write `Done` for a row it no longer holds,
    /// because that record is what a resumed session would replay as a completed subtask.
    #[test]
    fn a_lease_swept_mid_execution_discards_the_result_rather_than_recording_it() {
        let dir = scratch("swept");
        let claims = Claims::new(dir.join("claims"));
        let journal = Journal::new(dir.join("graph.jsonl"));
        seed(&journal, &["contended"]);

        let clock = Arc::new(VirtualClock::new(1_000));
        let pool = Pool::new(&claims, &journal)
            .with_workers(1)
            .with_lease(5, 5)
            .with_pace(clock.as_ref());

        let watch = Arc::clone(&clock);
        let peer = claims.clone();
        let report = pool
            .run(&["contended".to_string()], move |_id| {
                // Another process reclaims the row while this worker is still working it.
                //
                // The store time is well past the expiry, so the verdict is not a race: a lease
                // that has lapsed cannot be renewed (`Claims::heartbeat` refuses it), so this
                // sweep really is the one that decides the row is dead, at any instant the two
                // threads reach it.
                peer.sweep(watch.now_ms() + 1_000)
                    .expect("the peer's sweep reclaims the expired lease");
                // One cadence is guaranteed — the heartbeat loop waits before it does anything
                // else — so waiting for exactly one always terminates. Waiting for two would not:
                // the first heartbeat can be refused now that an expired lease is not renewable,
                // and the loop would break without ever reaching a second cadence. Bounded anyway,
                // so a cadence comment that goes stale cannot hang CI.
                let deadline = Instant::now() + Duration::from_secs(5);
                while watch.waits() < 1 {
                    assert!(
                        Instant::now() < deadline,
                        "the heartbeat never waited a cadence"
                    );
                    thread::yield_now();
                }
                Ok(Spent::default())
            })
            .expect("the pool must run");

        assert_eq!(report.claimed, 1, "this worker did win the row");
        assert_eq!(report.lost, 1, "…and then lost it to the sweep");
        assert_eq!(report.done, 0, "a lost row must never be reported done");
        // The journal must not claim the subtask finished: nothing was recorded for it, so the row
        // is still whatever it was before the run.
        let graph = journal.replay().expect("the journal still replays");
        assert_ne!(
            graph.state("contended"),
            Some(NodeState::Done),
            "a discarded execution must not be journalled as Done"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The two retry classes end in different states, and neither touches its neighbour's row.
    #[test]
    fn the_two_retry_classes_end_in_different_states() {
        let dir = scratch("retry");
        let claims = Claims::new(dir.join("claims"));
        let journal = Journal::new(dir.join("graph.jsonl"));
        seed(&journal, &["flaky", "broken", "fine"]);

        let clock = Arc::new(VirtualClock::new(1_000));
        let pool = Pool::new(&claims, &journal)
            .with_workers(1)
            .with_lease(DEFAULT_LEASE_MS, DEFAULT_HEARTBEAT_MS)
            .with_pace(clock.as_ref());

        let report = pool
            .run(
                &[
                    "flaky".to_string(),
                    "broken".to_string(),
                    "fine".to_string(),
                ],
                |id| match id {
                    "flaky" => Err(Failure::Transient),
                    "broken" => Err(Failure::Hard),
                    _ => Ok(Spent::default()),
                },
            )
            .expect("the pool must run");

        assert_eq!(report.claimed, 3);
        assert_eq!(report.done, 1, "the healthy subtask finished");
        assert_eq!(report.retried, 1, "the transient failure is retryable");
        assert_eq!(report.exhausted, 1, "the hard failure is not");

        let graph = journal.replay().expect("replay");
        assert_eq!(graph.state("fine"), Some(NodeState::Done));
        assert_eq!(
            graph.state("flaky"),
            Some(NodeState::Open),
            "transient → Open, via retry_state_for"
        );
        assert_eq!(
            graph.state("broken"),
            Some(NodeState::Exhausted),
            "hard → Exhausted"
        );
        assert_ne!(
            graph.state("flaky"),
            graph.state("broken"),
            "the two retry classes must not collapse into one state"
        );

        // Both slots were released — they differ by recorded state, not by a stranded claim file —
        // so a later round can claim the retryable one, and the exhausted one stays out of
        // circulation by its state alone.
        assert_eq!(claims.holder("flaky").expect("read"), None);
        assert_eq!(claims.holder("broken").expect("read"), None);
        assert!(
            claims.claim("flaky", 2_000, DEFAULT_LEASE_MS).is_ok(),
            "an Open row is claimable again"
        );
        assert!(
            claims.claim("broken", 2_000, DEFAULT_LEASE_MS).is_ok(),
            "the claim slot is free on an exhausted row too; only the state refuses it"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// #609: a single executor does NOT abandon its frontier when one row's provider refuses.
    ///
    /// Backing off is a reduction in width, so it is meaningless at width one — a pool of one has no
    /// concurrency to shed. The rows behind a retried one are still work to do, and this is exactly
    /// the case that must keep going: this test asserts the same contract as the pre-existing
    /// `the_two_retry_classes_end_in_different_states`, which a pool-wide `break` used to break.
    #[test]
    fn a_single_executor_keeps_working_after_a_transient_failure() {
        let dir = scratch("backoff-one");
        let claims = Claims::new(dir.join("claims"));
        let journal = Journal::new(dir.join("graph.jsonl"));
        seed(&journal, &["pressured", "behind", "behind2"]);

        let clock = Arc::new(VirtualClock::new(1_000));
        let pool = Pool::new(&claims, &journal)
            .with_workers(1)
            .with_pace(clock.as_ref());

        let report = pool
            .run(
                &[
                    "pressured".to_string(),
                    "behind".to_string(),
                    "behind2".to_string(),
                ],
                |id| match id {
                    "pressured" => Err(Failure::Transient),
                    _ => Ok(Spent::default()),
                },
            )
            .expect("the pool must run");

        assert_eq!(report.retried, 1, "the pressure was observed");
        assert_eq!(
            report.claimed, 3,
            "one worker has no width to shed, so it keeps taking rows"
        );
        assert_eq!(report.done, 2, "and the rows behind it still ran");

        let graph = journal.replay().expect("replay");
        assert_eq!(
            graph.state("pressured"),
            Some(NodeState::Open),
            "transient → Open, so a later round can retry it"
        );
        for id in ["behind", "behind2"] {
            assert_eq!(
                graph.state(id),
                Some(NodeState::Done),
                "{id} was executed despite the refusal beside it"
            );
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// #609: at a real width, pressure stops the peers that have not claimed yet.
    ///
    /// The exact `claimed` count is a race — a peer may win its row before the failing one reports —
    /// so this asserts the INVARIANT that holds whatever the schedule: no row is lost. Every offered
    /// row ends up either executed (`Done`) or back on offer (`Open`) with no lease still held, which
    /// is what makes "back off this round" safe rather than "drop this work".
    ///
    /// # Why the lease is [`BACKOFF_LEASE_MS`] and not the default (#857)
    ///
    /// [`VirtualClock`] is ONE clock shared by both workers, and its `wait` adds a whole
    /// [`DEFAULT_HEARTBEAT_MS`] cadence per beat in place of the sleep it never takes. The executors
    /// here return in microseconds, so the pool beats far more often than a real run and the shared
    /// store clock — the one every lease is judged on — runs ahead of the work by the whole pool's
    /// activity. At the 90 s default a row that is still being worked can therefore have its
    /// heartbeat refused (`NotHolder`), come back [`Outcome::Lost`], and be left recorded `Running`
    /// by the claim that `Lost` deliberately does not overwrite — which is the assert below firing
    /// on `Some(Running)`, a state the run has already left behind.
    ///
    /// Not a race in the back-off: the row is claimed exactly once and no state is corrupted, only
    /// the lease-liveness verdict. Sized from the same arithmetic the split test uses — `workers ×
    /// rows` beats of one cadence, 2 × 4 × 15 s = 120 s — not tuned to a passing run.
    #[test]
    fn pressure_at_a_real_width_loses_no_row() {
        const WORKERS: usize = 2;
        const ROWS: usize = 4;
        /// The whole pool's worst-case virtual burn, one cadence per attempt.
        const BACKOFF_LEASE_MS: u64 = WORKERS as u64 * ROWS as u64 * DEFAULT_HEARTBEAT_MS;
        let dir = scratch("backoff-many");
        let claims = Claims::new(dir.join("claims"));
        let journal = Journal::new(dir.join("graph.jsonl"));
        seed(&journal, &["pressured", "peer", "peer2", "peer3"]);

        let clock = Arc::new(VirtualClock::new(1_000));
        let pool = Pool::new(&claims, &journal)
            .with_workers(WORKERS)
            .with_lease(BACKOFF_LEASE_MS, DEFAULT_HEARTBEAT_MS)
            .with_pace(clock.as_ref());

        let report = pool
            .run(
                &[
                    "pressured".to_string(),
                    "peer".to_string(),
                    "peer2".to_string(),
                    "peer3".to_string(),
                ],
                |id| match id {
                    "pressured" => Err(Failure::Transient),
                    _ => Ok(Spent::default()),
                },
            )
            .expect("the pool must run");

        let graph = journal.replay().expect("replay");
        assert_eq!(
            graph.state("pressured"),
            Some(NodeState::Open),
            "the refusal is retryable, never exhausted"
        );
        for id in ["peer", "peer2", "peer3"] {
            // `None` is the never-recorded state, and it reads as open — a row the back-off left
            // alone was never written to, which is the "still offered" case, not a lost one.
            let state = graph.state(id);
            assert!(
                matches!(state, None | Some(NodeState::Done) | Some(NodeState::Open)),
                "{id} must be either finished or still offered, never lost: got {state:?}"
            );
            assert_eq!(
                claims.holder(id).expect("read"),
                None,
                "{id} holds no lease once the pool has returned"
            );
        }
        assert_eq!(
            report.lost, 0,
            "the pool outlived no lease: a lapsed one leaves its row recorded `Running`"
        );
        assert!(
            (1..=ROWS).contains(&report.claimed),
            "every claim is one of the four rows: {}",
            report.claimed
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// One worker is the single-worker path: every offered row is claimed and finished, none is
    /// refused — the CAS has nothing to refuse.
    #[test]
    fn with_one_worker_every_row_is_claimed_and_nothing_is_contended() {
        let dir = scratch("single");
        let claims = Claims::new(dir.join("claims"));
        let journal = Journal::new(dir.join("graph.jsonl"));
        let subtasks: Vec<String> = (0..6).map(|i| format!("s{i}")).collect();
        let borrowed: Vec<&str> = subtasks.iter().map(String::as_str).collect();
        seed(&journal, &borrowed);

        let clock = Arc::new(VirtualClock::new(1_000));
        let pool = Pool::new(&claims, &journal)
            .with_workers(1)
            .with_pace(clock.as_ref());
        let report = pool
            .run(&subtasks, |_id| Ok(Spent::default()))
            .expect("the pool must run");

        assert_eq!(report.claimed, subtasks.len());
        assert_eq!(report.done, subtasks.len());
        assert_eq!(report.already_claimed, 0, "one worker contends with nobody");
        assert_eq!(report.lost, 0);
        assert_eq!(report.swept, 0, "nothing had expired");

        let graph = journal.replay().expect("replay");
        for id in &subtasks {
            assert_eq!(
                graph.state(id),
                Some(NodeState::Done),
                "`{id}` must be Done"
            );
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// #328 acceptance: a `Done` row whose lease expired is not handed out again.
    ///
    /// A row settles `Done` and keeps its lease until the pass ends, so a leaked lease expires and
    /// is swept on the next run. The sweep used to record `Open` unconditionally, which put a
    /// finished row back on the frontier behind `ready_subtasks`' `Done` filter — the re-offer of a
    /// subtask that had already succeeded.
    #[test]
    fn a_done_row_whose_lease_expired_is_not_offered_again() {
        let dir = scratch("done-swept");
        let claims = Claims::new(dir.join("claims"));
        let journal = Journal::new(dir.join("graph.jsonl"));
        seed(&journal, &["finished"]);

        // Claimed at t=0 with a 1 ms lease, then settled `Done` without releasing it: dead from the
        // sweep's point of view, while the work is plainly finished.
        claims.claim("finished", 0, 1).expect("claim the row");
        journal
            .append(&GraphEvent::State {
                id: "finished".into(),
                state: NodeState::Done,
                ts: 0,
            })
            .expect("settle the row");

        let clock = Arc::new(VirtualClock::new(1_000));
        let pool = Pool::new(&claims, &journal).with_pace(clock.as_ref());
        let report = pool
            .run(&["finished".to_string()], |_id| Ok(Spent::default()))
            .expect("the pool must run");

        assert_eq!(report.swept, 1, "the stale lease is reclaimed");
        // `run` claims whatever list it is given, so `claimed` is 1 either way — the re-offer is
        // visible at the level above, and is pinned there. What the sweep decides HERE is the state
        // record, and that is what this test exists for: the settled row must not be written back
        // to `Open`.
        assert_eq!(
            journal.replay().expect("replay").state("finished"),
            Some(NodeState::Done),
            "the sweep must leave the row Done, not write Open over it"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The opposite control for #328: a swept row that is NOT finished is still reopened, so the fix
    /// cannot pass by simply never recording `Open`.
    #[test]
    fn a_swept_row_that_is_unfinished_is_still_reopened() {
        let dir = scratch("open-swept");
        let claims = Claims::new(dir.join("claims"));
        let journal = Journal::new(dir.join("graph.jsonl"));
        seed(&journal, &["abandoned"]);

        // Claimed and never settled: a crashed worker. The lease expires and the row is still work.
        claims.claim("abandoned", 0, 1).expect("claim the row");

        let clock = Arc::new(VirtualClock::new(1_000));
        let pool = Pool::new(&claims, &journal).with_pace(clock.as_ref());
        let report = pool
            .run(&["abandoned".to_string()], |_id| Ok(Spent::default()))
            .expect("the pool must run");

        assert_eq!(report.swept, 1, "the dead lease is reclaimed");
        assert_eq!(report.claimed, 1, "an unfinished row is offered again");
        assert_eq!(report.done, 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Many workers split the board with exactly one winner per row.
    ///
    /// The refusal arithmetic is the check that the split was decided by the CAS and not by the
    /// order the workers happened to start in: `workers × rows` attempts, exactly `rows` of which
    /// can win.
    ///
    /// # Why the lease is [`SPLIT_LEASE_MS`] and not the default (#857)
    ///
    /// [`VirtualClock`] is ONE clock shared by every worker, and its `wait` jumps a whole
    /// [`DEFAULT_HEARTBEAT_MS`] cadence per heartbeat to stand in for a sleep it does not take.
    /// The executors here return in microseconds, so the pool fires far more beats than a real run
    /// would, and the SHARED clock — hence the store time every row's lease is judged on — runs
    /// ahead of the work by the whole pool's activity, not by any one row's.
    ///
    /// At the 90 s default that is enough to expire a row that is still being worked: its
    /// heartbeat is then refused (`NotHolder`), `work` reports [`Outcome::Lost`], and the row is
    /// claimed but never `Done` — `done` comes up one short on a real split. It is not a race in
    /// the split: `claimed` stays 12 and `already_claimed` stays 36 throughout, so the CAS picked
    /// exactly one winner per row and only the lease-liveness verdict was lost. At the default
    /// lease this failed about 1 run in 200 alone and 1 in 5 under the full suite; at
    /// [`SPLIT_LEASE_MS`] it has not failed in 200 alone. Sized from the arithmetic, not tuned: the
    /// widest burn is `workers × rows` beats of one cadence, which is 720 s at 4 × 12.
    #[test]
    fn many_workers_split_the_board_with_exactly_one_winner_per_row() {
        const WORKERS: usize = 4;
        let dir = scratch("split");
        let claims = Claims::new(dir.join("claims"));
        let journal = Journal::new(dir.join("graph.jsonl"));
        let subtasks: Vec<String> = (0..12).map(|i| format!("s{i:02}")).collect();
        let borrowed: Vec<&str> = subtasks.iter().map(String::as_str).collect();
        seed(&journal, &borrowed);

        let clock = Arc::new(VirtualClock::new(1_000));
        let pool = Pool::new(&claims, &journal)
            .with_workers(WORKERS)
            .with_lease(SPLIT_LEASE_MS, DEFAULT_HEARTBEAT_MS)
            .with_pace(clock.as_ref());
        let report = pool
            .run(&subtasks, |_id| Ok(Spent::default()))
            .expect("the pool must run");

        assert_eq!(
            report.claimed,
            subtasks.len(),
            "each row is won exactly once"
        );
        // Named before `done`, so a lost lease reports WHY the rows did not all finish instead of
        // only that one is missing.
        assert_eq!(
            report.lost, 0,
            "the pool outlived no lease: every winner kept its row to the release"
        );
        assert_eq!(report.done, subtasks.len());
        assert_eq!(
            report.already_claimed,
            WORKERS * subtasks.len() - subtasks.len(),
            "every attempt that did not win was refused — contention really happened"
        );

        let graph = journal.replay().expect("replay");
        for id in &subtasks {
            assert_eq!(
                graph.state(id),
                Some(NodeState::Done),
                "`{id}` must be Done"
            );
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Each row is executed **once**, counted by the executor itself.
    ///
    /// The receipts above are store-derived, and a store that recorded one winner while two workers
    /// both ran the row would still show one `Done`. This counter is independent of the store and
    /// bumped from inside the work, so it fails if the pool ever hands a row to a second worker —
    /// including the case where a finished row is released early and re-claimed by a peer that has
    /// not reached it yet.
    ///
    /// # Blind to lease loss, which is why the lease is sized here too (#857)
    ///
    /// This test counts executor CALLS and nothing else, so a row whose lease lapsed still counts
    /// one: the closure ran before the heartbeat was refused. Measured 0/240 under parallel
    /// full-suite load at the default lease and 0/10 at a 20 s lease — not because its burn is
    /// small (4 × 12 beats × 15 s is the same 720 s the split test pays) but because it cannot see
    /// the failure. Sized from that same arithmetic so it stays correct if an outcome assert is
    /// ever added; see `pressure_at_a_real_width_loses_no_row` for the exposed shape.
    #[test]
    fn the_pool_executes_every_row_exactly_once_counted_by_the_executor() {
        const WORKERS: usize = 4;
        const ROWS: usize = 12;
        const EXECCOUNT_LEASE_MS: u64 = WORKERS as u64 * ROWS as u64 * DEFAULT_HEARTBEAT_MS;
        let dir = scratch("execcount");
        let claims = Claims::new(dir.join("claims"));
        let journal = Journal::new(dir.join("graph.jsonl"));
        let subtasks: Vec<String> = (0..12).map(|i| format!("s{i:02}")).collect();
        let borrowed: Vec<&str> = subtasks.iter().map(String::as_str).collect();
        seed(&journal, &borrowed);

        let clock = Arc::new(VirtualClock::new(1_000));
        let pool = Pool::new(&claims, &journal)
            .with_workers(WORKERS)
            .with_lease(EXECCOUNT_LEASE_MS, DEFAULT_HEARTBEAT_MS)
            .with_pace(clock.as_ref());

        let calls: std::sync::Mutex<std::collections::BTreeMap<String, usize>> =
            std::sync::Mutex::new(std::collections::BTreeMap::new());
        pool.run(&subtasks, |id| {
            *calls
                .lock()
                .expect("calls lock")
                .entry(id.to_string())
                .or_insert(0) += 1;
            Ok(Spent::default())
        })
        .expect("the pool must run");

        let counts = calls.lock().expect("calls lock");
        for id in &subtasks {
            assert_eq!(
                counts.get(id).copied().unwrap_or(0),
                1,
                "`{id}` must be executed exactly once by {WORKERS} racing workers"
            );
        }
        drop(counts);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A panic in the work must END the wait, not hang it.
    ///
    /// The heartbeat loop waits for the work to set `done`; an executor that panics without setting
    /// it would leave the loop waiting on a thread that has already died. This runs the pool on its
    /// own thread and fails on a timeout, so a regression is a red test rather than a hung suite.
    #[test]
    fn a_panicking_executor_propagates_instead_of_hanging_the_wait() {
        let (tx, rx) = std::sync::mpsc::channel();

        std::thread::spawn(move || {
            let dir = std::env::temp_dir().join(format!(
                "jack-workers-panic-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos())
            ));
            std::fs::create_dir_all(&dir).expect("scratch dir");
            let claims = Claims::new(dir.join("claims"));
            let journal = Journal::new(dir.join("graph.jsonl"));
            seed(&journal, &["boom"]);

            let clock = VirtualClock::new(1_000);
            let pool = Pool::new(&claims, &journal)
                .with_workers(1)
                // A lease far longer than one cadence, so every heartbeat RENEWS. With the guard
                // removed the loop then has no way out — it renews for ever and never sees `done`
                // — which is the hang this test must catch. A short lease here would make the
                // expiry check refuse the first heartbeat and end the loop by a different route,
                // so the test would pass whether or not the guard existed.
                .with_lease(1_000, 5)
                .with_pace(&clock);

            let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // The return value is deliberately dropped: this test asks only whether the call
                // UNWINDS. A hang is the failure, and it is caught by the timeout below.
                let _ = pool.run(&["boom".to_string()], |_id| panic!("executor blew up"));
            }))
            .is_err();

            let _ = tx.send(panicked);
            std::fs::remove_dir_all(&dir).ok();
        });

        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(panicked) => assert!(panicked, "the executor's panic must propagate out of run"),
            Err(_) => panic!("the pool hung waiting on a dead executor instead of unwinding"),
        }
    }

    /// The pre-check half of #666: a subtask that has already finished pays NO cadence.
    ///
    /// This is the deterministic measure of the defect. Before the pre-check the loop slept first
    /// and looked afterwards, so a subtask that returned in milliseconds still paid a whole
    /// cadence — the dead time #666 measured, paid once per graph subtask and so once per subtask
    /// in a turn that dispatched several.
    #[test]
    fn a_settled_subtask_pays_no_cadence_at_all() {
        let clock = VirtualClock::new(1_000);
        let finished = Finished::new();
        finished.mark();
        assert!(finished.is_done(), "a marked subtask reads as done");

        assert!(
            clock.wait_for(DEFAULT_HEARTBEAT_MS, &finished),
            "a settled subtask is done before the wait even begins"
        );
        assert_eq!(clock.waits(), 0, "a settled subtask must not pay a cadence");
        assert_eq!(
            clock.now_ms(),
            1_000,
            "and must not advance the clock that renewal is judged on"
        );
    }

    /// The other side of the same contract: an unfinished subtask pays exactly one cadence per
    /// call.
    ///
    /// The count is what keeps every existing lease test honest. A virtual clock inherits the
    /// uninterruptible default, so one loop pass is still one beat and the expiry arithmetic those
    /// tests assert on is unchanged by the new seam.
    #[test]
    fn an_unfinished_subtask_pays_one_cadence_per_call() {
        let clock = VirtualClock::new(1_000);
        let finished = Finished::new();

        assert!(
            !clock.wait_for(DEFAULT_HEARTBEAT_MS, &finished),
            "an unfinished subtask did not finish inside the cadence"
        );
        assert_eq!(clock.waits(), 1, "one call is exactly one cadence");
        assert_eq!(clock.now_ms(), 1_000 + DEFAULT_HEARTBEAT_MS);
    }

    /// A settled subtask answers its waiter at once, and one that settles while the waiter is
    /// already inside the wait wakes it early rather than at the end of the cadence.
    ///
    /// The zero timeout pins the predicate's short-circuit deterministically. The long timeout is
    /// deliberately far larger than the bound asserted on it, so a condvar that never notified
    /// shows up as a RED test after a bounded wait instead of a hung suite.
    #[test]
    fn a_marked_subtask_never_waits_out_the_cadence() {
        let settled = Finished::new();
        settled.mark();
        assert!(
            settled.wait_until(Duration::ZERO),
            "an already-marked subtask answers before sleeping"
        );

        let waiters = Finished::new();
        let started = Instant::now();
        std::thread::scope(|scope| {
            let handle = scope.spawn(|| waiters.wait_until(Duration::from_secs(30)));
            // Let the waiter enter the wait so this exercises the wake path. If it has not entered
            // yet the predicate still answers true, so the verdict is the same either way and the
            // test is not a race.
            thread::sleep(Duration::from_millis(50));
            waiters.mark();
            let woke = handle.join().expect("the waiter must not panic");
            assert!(woke, "a marked subtask reports done to its waiter");
        });
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the waiter must be woken early, not left to the full cadence: {:?}",
            started.elapsed()
        );
    }

    /// #666's headline case through the real entry point: a run of rows that finish at once must
    /// not cost a cadence each.
    ///
    /// A real clock rather than a virtual one, because the defect lives in WALL time: the old loop
    /// slept a whole cadence before it looked at `done`, and a virtual clock would only record that
    /// sleep as a number to be asserted against — it would not prove the run actually returns. The
    /// cadence is seconds rather than the 15 s default so a regression fails the bound instead of
    /// stalling the suite, and each executor takes a moment before it returns so the heartbeat
    /// thread is genuinely inside its wait when the work settles.
    ///
    /// Two rows, deliberately: the cost was paid once per claimed subtask, so a one-row test would
    /// catch it only at the margin while a two-row run exposes the per-row repetition. Without the
    /// pre-check and the wakeable wait this takes one cadence per row (about 6 s here); with them
    /// it takes the two moments the executors spend, well under a second.
    #[test]
    fn rows_that_finish_at_once_do_not_pay_a_cadence_each() {
        const CADENCE_MS: u64 = 3_000;
        let dir = scratch("fast-rows");
        let claims = Claims::new(dir.join("claims"));
        let journal = Journal::new(dir.join("graph.jsonl"));
        seed(&journal, &["quick", "quicker"]);

        let pool = Pool::new(&claims, &journal)
            .with_workers(1)
            // A lease comfortably longer than the cadence, so no heartbeat is ever refused: the
            // run must finish because the work is done, never because a lease lapsed.
            .with_lease(CADENCE_MS * 2, CADENCE_MS);

        let started = Instant::now();
        let report = pool
            .run(&["quick".to_string(), "quicker".to_string()], |_id| {
                // Long enough that the heartbeat thread reaches its wait before the mark, which is
                // the case worth testing; short enough that two of them are still far below one
                // cadence, so a run that sleeps first cannot hide inside the bound.
                thread::sleep(Duration::from_millis(100));
                Ok(Spent::default())
            })
            .expect("the pool must run");
        let elapsed = started.elapsed();

        assert_eq!(report.claimed, 2, "both rows ran");
        assert_eq!(report.done, 2, "both rows finished");
        assert_eq!(report.lost, 0, "no lease lapsed, so nothing was discarded");
        assert!(
            elapsed < Duration::from_millis(CADENCE_MS),
            "a run of finished rows must return in well under one cadence, took {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(1),
            "two 100 ms executors must not cost a second of pacing, took {elapsed:?}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// #666's other side, and the anti-papering check: a subtask that really outlives its lease
    /// still beats every cadence, and the store's expiry really moves.
    ///
    /// A "fix" that ended the heartbeat early, or that quietly lengthened the lease so no renewal
    /// was needed, would satisfy the fast case above while destroying the liveness signal this
    /// loop exists for. So this pins both halves at once: the executor runs past the ORIGINAL
    /// expiry, the store clock has really advanced beyond it, and the run still reports the row
    /// `Done` — a heartbeat that stopped would have left it `Lost`.
    #[test]
    fn a_long_subtask_keeps_beating_past_its_original_expiry() {
        const START_MS: u64 = 1_000;
        const LEASE_MS: u64 = 4_000;
        const HEARTBEAT_MS: u64 = 1_000;
        // More cadences than the lease spans, so the run cannot finish before the first expiry
        // would have arrived without a renewal.
        const BEATS: u64 = 6;

        let dir = scratch("beats");
        let claims = Claims::new(dir.join("claims"));
        let journal = Journal::new(dir.join("graph.jsonl"));
        seed(&journal, &["slow"]);

        let clock = Arc::new(VirtualClock::new(START_MS));
        let pool = Pool::new(&claims, &journal)
            .with_workers(1)
            .with_lease(LEASE_MS, HEARTBEAT_MS)
            .with_pace(clock.as_ref());

        let watch = Arc::clone(&clock);
        let store = claims.clone();
        let report = pool
            .run(&["slow".to_string()], move |_id| {
                // Bounded on wall clock as well as on the cadence count: the count only moves while
                // the heartbeat loop is running, so a heartbeat that stopped would otherwise spin
                // here for ever instead of failing. A broken lease must be a red test, not a hang.
                let deadline = Instant::now() + Duration::from_secs(10);
                while watch.waits() < BEATS && Instant::now() < deadline {
                    thread::yield_now();
                }
                // Read the store while the row is still held: this is what the renewal actually
                // did, not what the loop intended to do.
                assert!(
                    store.holder("slow").expect("read the claim").is_some(),
                    "the row must still be held at the end of the work"
                );
                assert!(
                    watch.now_ms() > START_MS + LEASE_MS,
                    "the work must outlive the original expiry to prove anything: reached {}",
                    watch.now_ms()
                );
                Ok(Spent::default())
            })
            .expect("the pool must run");

        assert_eq!(report.claimed, 1);
        assert_eq!(
            report.done, 1,
            "the row finished, so its lease was renewed while it ran"
        );
        assert_eq!(
            report.lost, 0,
            "a lease heartbeated past its original expiry is never swept"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A worker that DIES mid-work leaves its claim behind, and that claim still expires.
    ///
    /// The third contract the issue names, and the one a wakeable wait could most easily break: if
    /// the wait ended for a reason other than the work finishing, a dead worker's row might be
    /// released early — or never — and either way the other workers would disagree with the store
    /// about who may run it. So the executor here panics, and the pool unwinds without releasing
    /// anything; the row is still held afterwards, the sweep leaves it alone before its expiry, and
    /// reclaims it exactly at that instant, where a resumed run can take it.
    ///
    /// Run on its own thread and reported over a channel, so a pool that hung on the dead executor
    /// is a RED test after a bounded wait rather than a stuck suite (the same reason the panic test
    /// above is shaped this way).
    #[test]
    fn a_claim_held_by_a_dead_worker_still_expires() {
        let (tx, rx) = std::sync::mpsc::channel();

        std::thread::spawn(move || {
            let dir = std::env::temp_dir().join(format!(
                "jack-workers-dead-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos())
            ));
            std::fs::create_dir_all(&dir).expect("scratch dir");
            let claims = Claims::new(dir.join("claims"));
            let journal = Journal::new(dir.join("graph.jsonl"));
            seed(&journal, &["dead"]);

            let clock = VirtualClock::new(1_000);
            let pool = Pool::new(&claims, &journal)
                .with_workers(1)
                .with_lease(DEFAULT_LEASE_MS, DEFAULT_HEARTBEAT_MS)
                .with_pace(&clock);

            let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // Only the unwind is asked about; a hang is caught by the timeout below.
                let _ = pool.run(&["dead".to_string()], |_id| panic!("the worker died"));
            }))
            .is_err();

            // The pool unwound without releasing, so the row is still held. Its expiry is read
            // from the store rather than predicted, because the heartbeat may have renewed it
            // between the claim and the panic.
            let stranded = claims
                .holder("dead")
                .expect("read the claim")
                .expect("a dead worker must leave its claim behind, not vanish it");
            let expires_at = stranded.expires_at_ms;
            let reclaimed_before = claims
                .sweep(expires_at - 1)
                .expect("a sweep before the expiry");
            let reclaimed_at = claims.sweep(expires_at).expect("a sweep at the expiry");
            let reclaimable = claims.claim("dead", expires_at, DEFAULT_LEASE_MS).is_ok();

            tx.send((
                panicked,
                reclaimed_before,
                reclaimed_at,
                reclaimable,
                expires_at,
            ))
            .expect("report the outcome");
            std::fs::remove_dir_all(&dir).ok();
        });

        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok((panicked, before, at, reclaimable, expires_at)) => {
                assert!(panicked, "the executor's panic must propagate out of run");
                assert!(
                    before.is_empty(),
                    "a dead worker's claim must survive a sweep before its expiry: got {before:?}"
                );
                assert_eq!(
                    at,
                    vec!["dead".to_string()],
                    "the claim must be reclaimed at its expiry {expires_at}"
                );
                assert!(
                    reclaimable,
                    "a reclaimed row must be claimable by a resumed run"
                );
            }
            Err(_) => panic!("the pool hung waiting on a dead executor instead of unwinding"),
        }
    }
}
