//! #711 S1: the companion's **observation bus** — it sees every agent, and acts on nothing.
//!
//! ## What S1 is, and what it deliberately is not
//!
//! `docs/spec/dynmem/companion.md` splits the one background companion into four stages, each with
//! its own switch so each stage's effect is attributable. **S1 is the observation bus plus the
//! skeleton — logs only, no actions.** It exists for exactly one reason: to prove the *pairing*
//! claim ("the companion sees every agent") **before** any later stage is built on it. A steering
//! stage built on a bus that silently missed sub-agent failures would be confidently wrong.
//!
//! Because S1 acts on nothing, an A/B on it would measure noise — its read-out is **coverage**,
//! measured from its own log (§7): for a turn that spawns a sub-agent whose tool call fails and
//! that writes a memory, the log must contain *that* failure and *that* write, each attributed to
//! the agent that produced it. That is what [`CompanionTap`] and [`CompanionBus`] make assertable.
//!
//! ## The two invariants, and why they are load-bearing
//!
//! 1. **Never on the critical path.** Every callback in [`TurnObserver`] is synchronous and must
//!    not block (its own doc says so). The tap therefore does the cheapest possible thing: it
//!    `try_send`s an owned event onto a **bounded** channel and returns. A full channel **drops
//!    the event and counts the drop** — it never waits, because a companion that can apply
//!    backpressure to the turn loop is the coupling §1 of the design forbids outright.
//! 2. **Attributable.** Every event names the agent that produced it ([`AgentId`]). "Sees every
//!    agent" is meaningless without it: an unattributed failure cannot be told from the lead's own.
//!
//! ## Off is byte-identical
//!
//! Nothing in this module runs unless `JACK_COMPANION` resolved on **and** a bus was constructed
//! and explicitly attached. The tap is only installed by a caller that built one, so an unarmed
//! session spawns no thread, allocates no channel, and its observer chain is the one it had before.
//!
//! ## S1 makes no model call
//!
//! The consumer thread only formats and logs. The design's "use only the existing main LLM route"
//! rule applies to the stages that *reason*; S1 records what happened so those stages can later be
//! judged against a trustworthy record.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::agent::TurnObserver;
use crate::mutex::MutexExt;
use jack_provider::Message;
use serde_json::Value;

/// How many events the bus will hold before it starts **dropping** them.
///
/// Small on purpose. A long queue would let the companion lag the turn by minutes and still claim
/// to be "observing"; a short one makes the drop counter ([`CompanionBus::dropped`]) an honest
/// measure of whether the companion is keeping up. Drops are a **reported** outcome (§7), never a
/// hidden one.
pub const COMPANION_BUS_CAPACITY: usize = 1024;

/// How long [`CompanionBus::lines`] waits for the consumer to drain what was already enqueued.
///
/// A **wall-clock** bound, not a tick count (#730): draining is a lock, a push and a format per
/// event, so a live consumer finishes in microseconds and only an unscheduled one can approach
/// this. The value is sized against the slowest observed case on a CONTENDED runner, the same rule
/// `PTY_DEADLINE_SECS` follows (#209) — a fix that trips only under load is indistinguishable from
/// the flake it replaces. It bounds a broken consumer, so a truly lossy bus still reports a short
/// log instead of wedging the caller.
const LINES_WAIT_TIMEOUT: Duration = Duration::from_secs(30);

/// Which agent produced an event.
///
/// The lead's own turn and every spawned child must be distinguishable, or the S1 read-out cannot
/// show that a *sub-agent's* failure was seen rather than the lead's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentId {
    /// The lead's own turn loop.
    Turn,
    /// A sub-agent, carrying the spawn id shared with its stop/finish callbacks.
    Child(String),
}

impl AgentId {
    /// The lead's turn.
    #[must_use]
    pub fn turn() -> Self {
        Self::Turn
    }

    /// A sub-agent by spawn id.
    #[must_use]
    pub fn child(id: impl Into<String>) -> Self {
        Self::Child(id.into())
    }

    /// The identity as it appears in a log line.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Turn => "turn",
            Self::Child(id) => id,
        }
    }
}

/// One observed fact. S1 **records** these; it never derives a decision from them.
///
/// The variants are the events the S1 read-out owes plus the two termination facts (a write and a
/// turn/child settle) a later stage needs to know the record is complete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompanionEvent {
    /// A model call is being dispatched for `agent`.
    ModelCallStart {
        /// The agent whose call this is.
        agent: AgentId,
    },
    /// A tool call was requested, before it runs.
    ToolCall {
        /// The agent that requested the call.
        agent: AgentId,
        /// The provider's id for this call, which ties it to its result.
        call_id: String,
        /// The tool's advertised name.
        name: String,
        /// The call's input, so T2 can tell two calls of one tool apart (#711 T2, #696).
        ///
        /// Without it T2 saw only a tool NAME, so two `Read`s of different files were the same
        /// call — and the commonest way a run wastes rounds, reading a path it just read, was
        /// invisible to it. Carried as the raw `Value`: the reduction to an identity belongs to
        /// [`crate::companion_identity`], not to the bus.
        input: Value,
    },
    /// A tool call finished; `is_error` is the fact S1's acceptance test hinges on.
    ToolResult {
        /// The agent that ran the call.
        agent: AgentId,
        /// The id of the call this result answers.
        call_id: String,
        /// Whether the harness classified the result as a failure.
        is_error: bool,
    },
    /// A sub-agent spawn started.
    SubagentStarted {
        /// The spawned child.
        agent: AgentId,
        /// The description the spawn was given.
        label: String,
        /// The sub-agent type, or the default when none was named.
        kind: String,
    },
    /// A sub-agent reached a terminal state. `detail` is the one-line reason a failed child failed.
    SubagentFinished {
        /// The child that finished.
        agent: AgentId,
        /// Whether the child succeeded.
        ok: bool,
        /// The one-line reason when the child failed; `None` on success.
        detail: Option<String>,
    },
    /// A **memory write** happened at `seam`. S1 only records it; invalidating on it is S2's job.
    MemoryWrite {
        /// The agent the write is attributed to (see the caveat on `record_write_at_seam`).
        agent: AgentId,
        /// The write site's stable name, so a count can be traced to one seam.
        seam: &'static str,
        /// What kind of write it was (`staged` / `committed`).
        detail: String,
    },
    /// The agent's model loop stopped.
    Settled {
        /// The agent whose loop stopped.
        agent: AgentId,
        /// Whether the loop ended successfully.
        ok: bool,
    },
}

impl CompanionEvent {
    /// The agent this event is attributed to.
    #[must_use]
    pub fn agent(&self) -> &AgentId {
        match self {
            Self::ModelCallStart { agent }
            | Self::ToolCall { agent, .. }
            | Self::ToolResult { agent, .. }
            | Self::SubagentStarted { agent, .. }
            | Self::SubagentFinished { agent, .. }
            | Self::MemoryWrite { agent, .. }
            | Self::Settled { agent, .. } => agent,
        }
    }

    /// Render the one log line the S1 read-out is asserted against.
    ///
    /// Pure, so the shape is testable without a bus, a thread or a clock. One line per event,
    /// always starting `jack-companion:` and always carrying `agent=` — the attribution the
    /// coverage claim depends on.
    #[must_use]
    pub fn line(&self) -> String {
        let agent = self.agent().as_str();
        match self {
            Self::ModelCallStart { .. } => format!("jack-companion: agent={agent} event=model_call_start"),
            Self::ToolCall { call_id, name, .. } => format!(
                "jack-companion: agent={agent} event=tool_call call_id={call_id} name={name}"
            ),
            Self::ToolResult { call_id, is_error, .. } => format!(
                "jack-companion: agent={agent} event=tool_result call_id={call_id} is_error={is_error}"
            ),
            Self::SubagentStarted { label, kind, .. } => format!(
                "jack-companion: agent={agent} event=subagent_started kind={kind} label={label}"
            ),
            Self::SubagentFinished { ok, detail, .. } => match detail {
                Some(detail) => {
                    format!("jack-companion: agent={agent} event=subagent_finished ok={ok} detail={detail}")
                }
                None => format!("jack-companion: agent={agent} event=subagent_finished ok={ok}"),
            },
            Self::MemoryWrite { seam, detail, .. } => format!(
                "jack-companion: agent={agent} event=memory_write seam={seam} detail={detail}"
            ),
            Self::Settled { ok, .. } => {
                format!("jack-companion: agent={agent} event=settled ok={ok}")
            }
        }
    }
}

/// #711 S2: the companion's **memory duty** — one owner for the warm set #699 shipped as two
/// separate arms.
///
/// ## What it is
///
/// A turn-scoped hot set ([`jack_dynmem::HotSet`]) plus the counters that make its behaviour
/// **visible**: `prefetches`, `hits`, `invalidations`, `misses`. The design (§4) folds #699's
/// prefetch and hot set in as one behaviour with one owner; the counters exist because §7's
/// rule is that an inert duty must read as **zero**, not as "no effect".
///
/// ## The one correctness property
///
/// **A stale hot set is worse than a cold one**, because it answers confidently from a superseded
/// state. Two independent things clear it, and they answer different questions:
///
/// - the **epoch** ([`jack_dynmem::write_epoch_now`]) is the *freshness mechanism*: it is
///   process-global, so it covers this agent's own writes and every sub-agent's (a child shares
///   the process). Every admission compares it and a mismatch is an invalidation, not a hit.
/// - the **bus event** is the *witness* and the second path: a [`CompanionEvent::MemoryWrite`]
///   drained by the consumer clears the set here, so "invalidated on any write by any agent"
///   holds even for a seam that raised the event without the epoch moving first.
///
/// ## Never on the critical path
///
/// Every method here is bounded: the lock is taken through a **non-blocking** attempt and a
/// contended slot is treated as a **miss**. The duty may therefore lose a hit to contention but it
/// can never make a model request or a tool call *wait* — which is §6's prohibition, and the
/// property its test asserts directly.
pub struct MemoryDuty {
    slot: Mutex<DutySlot>,
    counters: DutyCounters,
}

/// The warm set and the stamps it was filled under.
#[derive(Default)]
struct DutySlot {
    set: Option<jack_dynmem::HotSet>,
    /// The write epoch the set was filled at — compared on every admission.
    epoch: u64,
    /// The turn the set belongs to; a new turn can never reuse an old set.
    turn: u64,
}

/// The per-trial counts §7 requires, so an inert duty reads as zero rather than as "no effect".
#[derive(Default)]
struct DutyCounters {
    prefetches: AtomicU64,
    hits: AtomicU64,
    invalidations: AtomicU64,
    misses: AtomicU64,
}

/// What one admission attempt did. Returned so a caller can assert *why* a set was not used
/// without re-deriving it from a counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DutyAdmit {
    /// The set covered the cue: these items are the answer.
    Hit,
    /// Nothing is held — the ordinary first-cue case.
    Cold,
    /// A writer moved the epoch since the set was filled.
    Written,
    /// The set belongs to a different turn.
    OtherTurn,
    /// Held, fresh, but nothing in it covers this cue.
    NoMatch,
    /// Another thread held the slot; treated as a miss so no caller ever waits.
    Contended,
}

impl MemoryDuty {
    /// An empty duty. Nothing is held and every counter is zero — the honest initial state.
    #[must_use]
    pub fn new() -> Self {
        Self {
            slot: Mutex::new(DutySlot::default()),
            counters: DutyCounters::default(),
        }
    }

    /// Take the slot **without waiting**. `None` means another thread held it, which the caller
    /// treats as a miss: the duty loses a hit before it loses the property that nothing waits.
    fn slot_now(&self) -> Option<std::sync::MutexGuard<'_, DutySlot>> {
        self.slot.try_lock().ok()
    }

    /// Record the recall results this turn is plausibly about to need.
    ///
    /// Called from the memo seam, which already paid for the recall, so filling costs a lock and a
    /// clone and never a search of its own.
    pub fn fill(&self, items: Vec<jack_dynmem::RecalledItem>, epoch: u64, turn: u64) {
        if items.is_empty() {
            return;
        }
        let Some(mut slot) = self.slot_now() else {
            return;
        };
        slot.set = Some(jack_dynmem::HotSet::fill(
            items,
            epoch,
            turn,
            std::time::Instant::now(),
        ));
        slot.epoch = epoch;
        slot.turn = turn;
        self.counters.prefetches.fetch_add(1, Ordering::Relaxed);
    }

    /// Invalidate the warm set. `reason` is for the log only; the counters are what §7 reads.
    ///
    /// Cheap and idempotent: an already-empty set still counts the invalidation, because the
    /// read-out is "a write arrived and the set was cleared", not "a set existed to clear".
    pub fn invalidate(&self, _reason: &'static str) {
        self.counters.invalidations.fetch_add(1, Ordering::Relaxed);
        if let Some(mut slot) = self.slot_now() {
            slot.set = None;
        }
    }

    /// Ask the warm set to answer `cue` for `turn`, given the current epoch.
    ///
    /// Re-scores against the cue (§4(b)): the set is a pool, and only the items that actually
    /// address this ask are returned. Every failure is a *reason*, not an error — a caller that
    /// gets anything but [`DutyAdmit::Hit`] takes the pre-#699 synchronous path.
    pub fn admit(
        &self,
        cue: &str,
        epoch_now: u64,
        turn_now: u64,
        ttl: std::time::Duration,
    ) -> (DutyAdmit, Vec<jack_dynmem::RecalledItem>) {
        let Some(mut slot) = self.slot_now() else {
            self.counters.misses.fetch_add(1, Ordering::Relaxed);
            return (DutyAdmit::Contended, Vec::new());
        };
        let Some(set) = slot.set.clone() else {
            self.counters.misses.fetch_add(1, Ordering::Relaxed);
            return (DutyAdmit::Cold, Vec::new());
        };
        if turn_now != slot.turn {
            slot.set = None;
            self.counters.invalidations.fetch_add(1, Ordering::Relaxed);
            self.counters.misses.fetch_add(1, Ordering::Relaxed);
            return (DutyAdmit::OtherTurn, Vec::new());
        }
        if epoch_now != slot.epoch {
            slot.set = None;
            self.counters.invalidations.fetch_add(1, Ordering::Relaxed);
            self.counters.misses.fetch_add(1, Ordering::Relaxed);
            return (DutyAdmit::Written, Vec::new());
        }
        match set.admit(cue, epoch_now, turn_now, std::time::Instant::now(), ttl) {
            jack_dynmem::HotAdmit::Hit { items } => {
                self.counters.hits.fetch_add(1, Ordering::Relaxed);
                (DutyAdmit::Hit, items)
            }
            jack_dynmem::HotAdmit::Miss(jack_dynmem::HotMiss::Written) => {
                slot.set = None;
                self.counters.invalidations.fetch_add(1, Ordering::Relaxed);
                self.counters.misses.fetch_add(1, Ordering::Relaxed);
                (DutyAdmit::Written, Vec::new())
            }
            jack_dynmem::HotAdmit::Miss(_) => {
                self.counters.misses.fetch_add(1, Ordering::Relaxed);
                (DutyAdmit::NoMatch, Vec::new())
            }
        }
    }

    /// The per-trial counts §7 reads: `(prefetches, hits, invalidations, misses)`.
    #[must_use]
    pub fn counts(&self) -> (u64, u64, u64, u64) {
        (
            self.counters.prefetches.load(Ordering::Relaxed),
            self.counters.hits.load(Ordering::Relaxed),
            self.counters.invalidations.load(Ordering::Relaxed),
            self.counters.misses.load(Ordering::Relaxed),
        )
    }

    /// The one line a trial's read-out is taken from.
    ///
    /// Printed at turn end so a stage whose duty never fired is **visible as zero** rather than
    /// indistinguishable from a stage that was never armed (§7, stage-activation rule).
    #[must_use]
    pub fn line(&self) -> String {
        let (prefetches, hits, invalidations, misses) = self.counts();
        format!(
            "jack-companion-memory: prefetches={prefetches} hits={hits} \
             invalidations={invalidations} misses={misses}"
        )
    }
}

impl Default for MemoryDuty {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for MemoryDuty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (prefetches, hits, invalidations, misses) = self.counts();
        f.debug_struct("MemoryDuty")
            .field("prefetches", &prefetches)
            .field("hits", &hits)
            .field("invalidations", &invalidations)
            .field("misses", &misses)
            .finish()
    }
}

/// The observation bus: a bounded, **lossy** channel and one consumer that owns the event log.
///
/// The consumer runs on its **own** thread, so nothing it does — formatting, an I/O sink, a slow
/// reader — can reach the turn loop. When the channel is full the producer drops the event and
/// bumps [`Self::dropped`]; it never blocks. That is the whole contract.
pub struct CompanionBus {
    tx: SyncSender<CompanionEvent>,
    /// Events the producer could not enqueue because the bound was reached.
    ///
    /// Reported rather than hidden: §7's read-out includes drops, because a companion that is
    /// silently losing events looks exactly like one that has nothing to report.
    dropped: Arc<AtomicU64>,
    /// How many events were handed to the channel, dropped or not.
    ///
    /// Only [`Self::lines`] reads it, to know how many lines to wait for before returning. Without
    /// it the drain would have to guess, and a guess that is too small returns a short log that a
    /// test then reads as "the event was never recorded".
    enqueued: Arc<AtomicU64>,
    /// The consumer's event log, already rendered. S1's output *is* this log, so a test asserts on
    /// it directly instead of scraping a debug sink.
    lines: Arc<Mutex<Vec<String>>>,
    /// Signalled by the consumer after every push, so [`Self::lines`] WAITS for the log to fill
    /// instead of spinning. Paired with `lines`'s own mutex: the consumer takes that guard, pushes
    /// and releases it BEFORE notifying, which is the pairing that makes a wake between a waiter's
    /// check and its wait impossible to lose.
    lines_cv: Arc<Condvar>,
    /// #711 S2: the warm set the duty owns. It lives on the BUS rather than on an agent because the
    /// freshness rule is "*any* write by *any* agent": the bus already sees every agent's writes,
    /// so the consumer invalidates here and one clear covers the lead and every child.
    memory: Arc<MemoryDuty>,
    /// #711 S3: the steer desk. It lives here for the same reason the warm set does — the desk is
    /// fed from a stream only the bus sees, so its judging runs on the consumer thread and can
    /// never reach the turn loop. Created with the bus; `JACK_COMPANION_STEER` decides whether any
    /// agent takes a clone to drain.
    steer: Arc<crate::companion_steer::SteerDesk>,
}

impl std::fmt::Debug for CompanionBus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompanionBus")
            .field("dropped", &self.dropped())
            .finish_non_exhaustive()
    }
}

impl CompanionBus {
    /// Open a bus with [`COMPANION_BUS_CAPACITY`] and start its consumer thread.
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(COMPANION_BUS_CAPACITY)
    }

    /// Open a bus with an explicit bound (tests use a small one to force drops).
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        // A bounded channel is the mechanism behind "never apply backpressure": `try_send` has no
        // wait state at all, so overflow is a decision to drop rather than a latency event.
        let (tx, rx) = sync_channel(capacity.max(1));
        let dropped = Arc::new(AtomicU64::new(0));
        let enqueued = Arc::new(AtomicU64::new(0));
        let lines = Arc::new(Mutex::new(Vec::new()));
        let logs = Arc::clone(&lines);
        let lines_cv = Arc::new(Condvar::new());
        let log_cv = Arc::clone(&lines_cv);
        let memory = Arc::new(MemoryDuty::new());
        let duty = Arc::clone(&memory);
        // #711 S3: the desk is created with the bus, not on demand, so the consumer owns one for
        // its whole life and there is no "was a desk attached by the time this event arrived?"
        // race. An agent that never takes a clone wastes an `Arc`.
        let steer = crate::companion_steer::SteerDesk::new();
        let desk = Arc::clone(&steer);
        // The consumer dies when the last sender drops (the `recv` returns `Err`), so a session
        // that ends takes its companion thread with it — no shutdown protocol is needed.
        let _ = std::thread::Builder::new()
            .name("jack-companion".to_string())
            .spawn(move || consume(rx, logs, log_cv, duty, desk));
        Self {
            tx,
            dropped,
            enqueued,
            lines,
            lines_cv,
            memory,
            steer,
        }
    }

    /// Record one event. **Never blocks**; a full channel drops and counts.
    pub fn record(&self, event: CompanionEvent) {
        self.enqueued.fetch_add(1, Ordering::AcqRel);
        // #711 S4: counted BEFORE the send, not after. Measured: counted-after lags the consumer,
        // which can receive and judge an event before the producer gets back from `try_send`, so
        // `settle` read `judged=10 seen=8` and returned immediately with work still in flight.
        self.steer.note_enqueued();
        match self.tx.try_send(event) {
            Ok(()) => {}
            // Both overflows and a gone consumer mean "this event was not observed". Counted as
            // dropped for the coverage claim, and the `seen` bump is undone so `settle` is not left
            // waiting on an event that will never arrive — `seen` then tracks in-flight work
            // exactly, and a sustained drop cannot make every later turn pay the full timeout.
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                self.steer.note_dropped();
            }
        }
    }

    /// #711 S2: the warm set this bus owns. An agent that arms the memory duty shares this one, so
    /// a write drained by the consumer invalidates exactly the set that agent reads.
    #[must_use]
    pub fn memory(&self) -> Arc<MemoryDuty> {
        Arc::clone(&self.memory)
    }

    /// #711 S3: the steer desk this bus feeds. The lead's agent takes a clone to drain the notes
    /// and the directive at its request assembly, so the judging stays on the consumer thread.
    #[must_use]
    pub fn steer(&self) -> Arc<crate::companion_steer::SteerDesk> {
        Arc::clone(&self.steer)
    }

    /// How many events were dropped. Zero is the honest healthy value, not a guarantee.
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// The rendered log, drained first so a caller that has stopped producing sees every event it
    /// successfully enqueued.
    ///
    /// The wait is bounded by **wall time** ([`LINES_WAIT_TIMEOUT`]) and **cannot hang a test**: it
    /// waits for the log to reach the enqueued count and gives up at the deadline, returning
    /// whatever the consumer has written. A lagging consumer therefore shows up as a short log in
    /// the assertion, not as a stuck test — which is the honest failure for a lossy bus.
    ///
    /// # Why wall time and not a tick count (#730)
    ///
    /// This wait used to spend `10_000` scheduler yields, which measures the MACHINE's scheduling,
    /// not the bus. On a loaded runner the companion thread can stay un-scheduled for the whole
    /// spin — yields hand off to whoever is runnable, and under load that is never the consumer —
    /// so the loop expired with the log still empty and the coverage assertion read a lossy bus
    /// when nothing had been dropped. That is the flake main's pipeline 12314 reported
    /// (`records_a_child_failure_and_a_write_with_attribution`, "the child's failed call is not in
    /// the log: []"). A deadline in seconds is the same budget on an idle laptop and a contended
    /// runner, so the wait expires for the reason it names.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        let expected = self
            .enqueued
            .load(Ordering::Acquire)
            .saturating_sub(self.dropped());
        let mut log = self.lines.lock_ok();
        let deadline = Instant::now() + LINES_WAIT_TIMEOUT;
        while (log.len() as u64) < expected {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            // The consumer pushes under this same guard and notifies after releasing it, so a wake
            // landing between the check above and this wait is delivered rather than lost.
            let (next, _) = self
                .lines_cv
                .wait_timeout(log, left)
                .unwrap_or_else(|e| e.into_inner());
            log = next;
        }
        log.clone()
    }
}

impl Default for CompanionBus {
    fn default() -> Self {
        Self::new()
    }
}

/// Drain the channel forever, rendering each event into the log and the debug sink.
fn consume(
    rx: Receiver<CompanionEvent>,
    lines: Arc<Mutex<Vec<String>>>,
    lines_cv: Arc<Condvar>,
    memory: Arc<MemoryDuty>,
    steer: Arc<crate::companion_steer::SteerDesk>,
) {
    while let Ok(event) = rx.recv() {
        // #711 S2: a write by ANY agent invalidates the warm set, on the freshness path the epoch
        // does not cover first. Done here, on the consumer thread, so it can never reach the turn
        // loop: `invalidate` is a non-blocking lock attempt and a counter bump.
        if matches!(event, CompanionEvent::MemoryWrite { .. }) {
            memory.invalidate("bus-write");
        }
        // #711 S3: and the trigger evaluator judges the same event, on this thread for the same
        // reason. `observe` only locks and pushes, so a slow desk cannot reach the turn loop; a
        // firing is queued here and drained by the lead's next request.
        let _ = steer.observe(&event);
        let line = event.line();
        // `debug::log` is a no-op unless `--debug` installed a sink, so an ordinary run pays
        // nothing for it; the in-memory log is what S1's test asserts against.
        jack_provider::debug::log(&line);
        lines.lock_ok().push(line);
        // #730: the push above released the guard (the `MutexGuard` is a temporary of the
        // statement), so a waiter woken here cannot see a stale length. This is a no-op when no
        // caller is waiting, which is every run that does not assert on the log.
        lines_cv.notify_all();
    }
}

/// A [`TurnObserver`] that forwards every callback to `inner` and **also** records events on the bus.
///
/// ## Why it forwards everything
///
/// The tap is layered on an existing observer chain, so a callback it does not forward is a
/// callback the chain silently lost. That is not a cosmetic risk: the chain below carries the
/// `PreToolUse` gate (#585), the tree rows (#319) and the journal seam (#290). The impl below
/// therefore forwards **every** method on the trait, including the ones S1 has no interest in, and
/// [`tests::forwards_every_callback`] proves it by driving each one.
///
/// ## When the bus is absent the tap is not installed
///
/// `inner` is always present; the bus is an extra sink. A caller with no bus never builds a tap, so
/// the unarmed path is the pre-#711 chain exactly.
pub struct CompanionTap {
    bus: Arc<CompanionBus>,
    /// The agent to attribute callbacks that carry no id of their own (the lead's `tool_call`).
    default_agent: AgentId,
    inner: Arc<dyn TurnObserver>,
}

impl CompanionTap {
    /// Layer a bus tap over `inner`, attributing id-less callbacks to `default_agent`.
    #[must_use]
    pub fn new(
        bus: Arc<CompanionBus>,
        default_agent: AgentId,
        inner: Arc<dyn TurnObserver>,
    ) -> Self {
        Self {
            bus,
            default_agent,
            inner,
        }
    }

    /// The bus this tap records on (so a caller can assert on the log).
    #[must_use]
    pub fn bus(&self) -> &Arc<CompanionBus> {
        &self.bus
    }
}

impl TurnObserver for CompanionTap {
    fn model_call_start(&self) {
        self.bus.record(CompanionEvent::ModelCallStart {
            agent: self.default_agent.clone(),
        });
        self.inner.model_call_start();
    }

    fn provider_model(&self, model: &str) {
        self.inner.provider_model(model);
    }

    fn text_delta(&self, text: &str) {
        self.inner.text_delta(text);
    }

    fn text_done(&self) {
        self.inner.text_done();
    }

    fn thinking_delta(&self, text: &str) {
        self.inner.thinking_delta(text);
    }

    fn thinking_done(&self) {
        self.inner.thinking_done();
    }

    fn tool_call(&self, call_id: &str, name: &str, input: &Value) {
        self.bus.record(CompanionEvent::ToolCall {
            agent: self.default_agent.clone(),
            call_id: call_id.to_string(),
            name: name.to_string(),
            input: input.clone(),
        });
        self.inner.tool_call(call_id, name, input);
    }

    /// The gate keeps its verdict: S1 observes and **never decides**.
    fn pre_tool_decision(
        &self,
        call_id: &str,
        name: &str,
        input: &Value,
    ) -> crate::hooks::PreToolGate {
        self.inner.pre_tool_decision(call_id, name, input)
    }

    fn tool_result(&self, call_id: &str, content: &Value, outcome: Option<&Value>, is_error: bool) {
        self.bus.record(CompanionEvent::ToolResult {
            agent: self.default_agent.clone(),
            call_id: call_id.to_string(),
            is_error,
        });
        self.inner.tool_result(call_id, content, outcome, is_error);
    }

    fn tool_round_complete(&self, messages: &[Message]) {
        self.inner.tool_round_complete(messages);
    }

    /// #878: forwarded, not answered here — the tap carries no hooks, so only the wrapped observer
    /// can hold `additionalContext`. Without this forward the desk tap (layered over the hook
    /// observer on both drivers) swallowed every drained line and the model never saw it.
    fn take_hook_context(&self) -> Vec<String> {
        self.inner.take_hook_context()
    }

    /// Forwarded, not answered here: only the wrapped observer knows whether the transcript
    /// reaches durable storage (#277 R2), and a `false` from the tap would silently disable the
    /// mid-run release for a journaling chain.
    fn tool_rounds_are_journaled(&self) -> bool {
        self.inner.tool_rounds_are_journaled()
    }

    fn model_retry(&self, detail: &str, attempt: u32, max: u32, wait_ms: u64) {
        self.inner.model_retry(detail, attempt, max, wait_ms);
    }

    fn usage(&self, input_tokens: u32, output_tokens: u32) {
        self.inner.usage(input_tokens, output_tokens);
    }

    fn history_folded(&self, older: usize) {
        self.inner.history_folded(older);
    }

    fn turn_settled(&self, ok: bool) {
        self.bus.record(CompanionEvent::Settled {
            agent: self.default_agent.clone(),
            ok,
        });
        self.inner.turn_settled(ok);
    }

    fn dispatch_decision(
        &self,
        mode: &str,
        armed: bool,
        gate: bool,
        score: Option<f64>,
        reason: &str,
    ) {
        self.inner
            .dispatch_decision(mode, armed, gate, score, reason);
    }

    fn stop_gate_verdict(&self, axis: &str, decision: &str, score: Option<f64>, reason: &str) {
        self.inner.stop_gate_verdict(axis, decision, score, reason);
    }

    fn notice(&self, text: &str) {
        self.inner.notice(text);
    }

    fn assistant_discarded(&self, cause: &str) {
        self.inner.assistant_discarded(cause);
    }

    fn planner_inference(&self, trigger: &str, ready: usize, stalled: usize) {
        self.inner.planner_inference(trigger, ready, stalled);
    }

    fn planner_stagnation(&self, repeats: usize, ready: usize, stalled: usize) {
        self.inner.planner_stagnation(repeats, ready, stalled);
    }

    fn subagent_started(&self, id: &str, label: &str, kind: &str) {
        self.bus.record(CompanionEvent::SubagentStarted {
            agent: AgentId::child(id),
            label: label.to_string(),
            kind: kind.to_string(),
        });
        self.inner.subagent_started(id, label, kind);
    }

    fn subagent_tool(&self, id: &str, call_id: &str, name: &str, input: &Value) {
        self.bus.record(CompanionEvent::ToolCall {
            agent: AgentId::child(id),
            call_id: call_id.to_string(),
            name: name.to_string(),
            input: input.clone(),
        });
        self.inner.subagent_tool(id, call_id, name, input);
    }

    fn subagent_text(&self, id: &str, text: &str) {
        self.inner.subagent_text(id, text);
    }

    fn subagent_thinking(&self, id: &str, text: &str) {
        self.inner.subagent_thinking(id, text);
    }

    fn subagent_tool_output(&self, id: &str, call_id: &str, content: &Value, is_error: bool) {
        self.bus.record(CompanionEvent::ToolResult {
            agent: AgentId::child(id),
            call_id: call_id.to_string(),
            is_error,
        });
        self.inner
            .subagent_tool_output(id, call_id, content, is_error);
    }

    fn subagent_tool_finished(&self, id: &str, messages: &[Message]) {
        self.inner.subagent_tool_finished(id, messages);
    }

    fn subagent_finished(&self, id: &str, ok: bool, detail: Option<&str>) {
        self.bus.record(CompanionEvent::SubagentFinished {
            agent: AgentId::child(id),
            ok,
            detail: detail.map(str::to_string),
        });
        self.inner.subagent_finished(id, ok, detail);
    }

    fn subagent_settled(&self, id: &str, ok: bool) {
        self.bus.record(CompanionEvent::Settled {
            agent: AgentId::child(id),
            ok,
        });
        self.inner.subagent_settled(id, ok);
    }

    fn user_message_injected(&self, text: &str) {
        self.inner.user_message_injected(text);
    }

    /// #400: forward the non-operator injection too — the default would collapse it into
    /// `user_message_injected` above and the pane would draw untrusted text as the operator's row.
    fn user_message_injected_meta_seq(&self, seq: u64, text: &str) {
        self.inner.user_message_injected_meta_seq(seq, text);
    }
}

/// Raise a **memory write** event on an optionally-armed bus.
///
/// The tree's write seams are per-surface (`sage.rs`'s four, `dynmem.rs`'s store). A write broadcast
/// *does* exist — [`jack_dynmem::write_epoch`] is a process-global counter every seam bumps — but
/// it answers a different question: "is the hot set stale?" not "what did the companion see?".
/// S1's read-out is **coverage**, so it raises this event at the seam that already knows, and S2 is
/// free to invalidate off the epoch without this event having to carry freshness too.
///
/// `None` is the unarmed case and is a cheap no-op — the seam is called on every write either way,
/// so this must cost a branch and nothing else.
pub fn record_write(bus: Option<&CompanionBus>, agent: AgentId, seam: &'static str, detail: &str) {
    if let Some(bus) = bus {
        bus.record(CompanionEvent::MemoryWrite {
            agent,
            seam,
            detail: detail.to_string(),
        });
    }
}

/// The process-global armed bus, when `JACK_COMPANION` resolved on.
///
/// # Why a global, and not a handle threaded through five builders
///
/// The same reason [`jack_dynmem::write_epoch`] is a global: the **write** happens inside a
/// `SageSurface` that the lead and *every spawned child* construct independently
/// (`subagents.rs`'s child factory calls `sage::register(&mut set)` for each child), and the **read**
/// happens in the tap on each observer chain. Threading one `Arc` through all of them would put a
/// plumbing parameter on every public builder to carry one pointer, and the child path builds its
/// surface from a factory that does not see the lead's locals. A process fact is stored as one.
///
/// This is deliberately **not** a second freshness mechanism: freshness is
/// [`jack_dynmem::write_epoch`]. This handle exists so S1's *coverage* claim — "the companion saw
/// that write, from that agent" — can be made about writes raised in code that never received the
/// bus explicitly.
static ARMED: std::sync::OnceLock<Arc<CompanionBus>> = std::sync::OnceLock::new();

/// Arm the companion for this process, returning the bus a caller should tap with.
///
/// `enabled` is the resolved `JACK_COMPANION` verdict (see `jack_config::companion_from_env`), read
/// **once** so a mid-session change cannot produce a half-observed run. Off returns `None` and
/// allocates nothing: no channel, no thread, no global.
///
/// Idempotent: a second call with `enabled` returns the same bus, so the lead's turn and every
/// child's write seam address one log rather than racing to create several.
#[must_use]
pub fn arm(enabled: bool) -> Option<Arc<CompanionBus>> {
    if !enabled {
        return None;
    }
    Some(Arc::clone(
        ARMED.get_or_init(|| Arc::new(CompanionBus::new())),
    ))
}

/// The armed bus, if this process has one. `None` is the unarmed case and costs one atomic load.
#[must_use]
pub fn armed_bus() -> Option<Arc<CompanionBus>> {
    ARMED.get().map(Arc::clone)
}

/// Raise a write event at `seam` on whichever bus this process armed, attributed to `agent`.
///
/// The convenience the four `sage.rs` seams call: they do not receive a bus (the child factory
/// builds its own surface), so they address the process handle instead. Unarmed, this is a
/// `OnceLock` miss and nothing else — the same cost as the `Option::None` branch it replaces.
pub fn record_write_at_seam(agent: AgentId, seam: &'static str, detail: &str) {
    if let Some(bus) = ARMED.get() {
        record_write(Some(bus), agent, seam, detail);
    }
}

/// Raise a write event whose `detail` is `kind` followed by the written text.
///
/// #711 S3's T5 fires on "a memory that contradicts the path", and the kind alone (`staged` /
/// `committed`) can never say what was written: a contradiction needs the words. This composes
/// them only when a bus is armed, so the unarmed seam still costs no allocation, and it keeps
/// `kind` as the prefix so a reader can still tell a stage from a commit.
pub fn record_write_at_seam_with_text(agent: AgentId, seam: &'static str, kind: &str, text: &str) {
    if let Some(bus) = ARMED.get() {
        record_write(Some(bus), agent, seam, &format!("{kind}: {text}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    /// An inner observer that records which callbacks reached it, so the tap's forwarding can be
    /// proven rather than assumed.
    #[derive(Default)]
    struct Recorder {
        seen: Mutex<Vec<&'static str>>,
        journaled: AtomicBool,
    }

    impl Recorder {
        fn note(&self, what: &'static str) {
            self.seen.lock_ok().push(what);
        }

        fn seen(&self) -> Vec<&'static str> {
            self.seen.lock_ok().clone()
        }
    }

    impl TurnObserver for Recorder {
        fn model_call_start(&self) {
            self.note("model_call_start");
        }
        fn provider_model(&self, _m: &str) {
            self.note("provider_model");
        }
        fn text_delta(&self, _t: &str) {
            self.note("text_delta");
        }
        fn text_done(&self) {
            self.note("text_done");
        }
        fn thinking_delta(&self, _t: &str) {
            self.note("thinking_delta");
        }
        fn thinking_done(&self) {
            self.note("thinking_done");
        }
        fn tool_call(&self, _c: &str, _n: &str, _i: &Value) {
            self.note("tool_call");
        }
        fn pre_tool_decision(&self, _c: &str, _n: &str, _i: &Value) -> crate::hooks::PreToolGate {
            self.note("pre_tool_decision");
            crate::hooks::PreToolGate::default()
        }
        fn tool_result(&self, _c: &str, _v: &Value, _o: Option<&Value>, _e: bool) {
            self.note("tool_result");
        }
        fn tool_round_complete(&self, _m: &[Message]) {
            self.note("tool_round_complete");
        }
        fn tool_rounds_are_journaled(&self) -> bool {
            self.note("tool_rounds_are_journaled");
            self.journaled.load(Ordering::Relaxed)
        }
        fn model_retry(&self, _d: &str, _a: u32, _m: u32, _w: u64) {
            self.note("model_retry");
        }
        fn usage(&self, _i: u32, _o: u32) {
            self.note("usage");
        }
        fn history_folded(&self, _o: usize) {
            self.note("history_folded");
        }
        fn turn_settled(&self, _ok: bool) {
            self.note("turn_settled");
        }
        fn dispatch_decision(&self, _m: &str, _a: bool, _g: bool, _s: Option<f64>, _r: &str) {
            self.note("dispatch_decision");
        }
        fn stop_gate_verdict(&self, _a: &str, _d: &str, _s: Option<f64>, _r: &str) {
            self.note("stop_gate_verdict");
        }
        fn notice(&self, _t: &str) {
            self.note("notice");
        }
        fn assistant_discarded(&self, _c: &str) {
            self.note("assistant_discarded");
        }
        fn planner_inference(&self, _t: &str, _r: usize, _s: usize) {
            self.note("planner_inference");
        }
        fn planner_stagnation(&self, _r: usize, _rd: usize, _s: usize) {
            self.note("planner_stagnation");
        }
        fn subagent_started(&self, _i: &str, _l: &str, _k: &str) {
            self.note("subagent_started");
        }
        fn subagent_tool(&self, _i: &str, _c: &str, _n: &str, _in: &Value) {
            self.note("subagent_tool");
        }
        fn subagent_text(&self, _i: &str, _t: &str) {
            self.note("subagent_text");
        }
        fn subagent_thinking(&self, _i: &str, _t: &str) {
            self.note("subagent_thinking");
        }
        fn subagent_tool_output(&self, _i: &str, _c: &str, _v: &Value, _e: bool) {
            self.note("subagent_tool_output");
        }
        fn subagent_tool_finished(&self, _i: &str, _m: &[Message]) {
            self.note("subagent_tool_finished");
        }
        fn subagent_finished(&self, _i: &str, _ok: bool, _d: Option<&str>) {
            self.note("subagent_finished");
        }
        fn subagent_settled(&self, _i: &str, _ok: bool) {
            self.note("subagent_settled");
        }
        fn user_message_injected(&self, _t: &str) {
            self.note("user_message_injected");
        }
    }

    const ALL: &[&str] = &[
        "model_call_start",
        "provider_model",
        "text_delta",
        "text_done",
        "thinking_delta",
        "thinking_done",
        "tool_call",
        "pre_tool_decision",
        "tool_result",
        "tool_round_complete",
        "tool_rounds_are_journaled",
        "model_retry",
        "usage",
        "history_folded",
        "turn_settled",
        "dispatch_decision",
        "stop_gate_verdict",
        "notice",
        "assistant_discarded",
        "planner_inference",
        "planner_stagnation",
        "subagent_started",
        "subagent_tool",
        "subagent_text",
        "subagent_thinking",
        "subagent_tool_output",
        "subagent_tool_finished",
        "subagent_finished",
        "subagent_settled",
        "user_message_injected",
    ];

    fn drive(observer: &dyn TurnObserver) {
        let v = Value::Null;
        observer.model_call_start();
        observer.provider_model("m");
        observer.text_delta("t");
        observer.text_done();
        observer.thinking_delta("t");
        observer.thinking_done();
        observer.tool_call("c", "n", &v);
        let _ = observer.pre_tool_decision("c", "n", &v);
        observer.tool_result("c", &v, Some(&v), false);
        observer.tool_round_complete(&[]);
        let _ = observer.tool_rounds_are_journaled();
        observer.model_retry("d", 1, 2, 3);
        observer.usage(1, 2);
        observer.history_folded(1);
        observer.turn_settled(true);
        observer.dispatch_decision("m", true, true, None, "r");
        observer.stop_gate_verdict("a", "d", None, "r");
        observer.notice("n");
        observer.assistant_discarded("c");
        observer.planner_inference("t", 1, 2);
        observer.planner_stagnation(1, 2, 3);
        observer.subagent_started("id", "l", "k");
        observer.subagent_tool("id", "c", "n", &v);
        observer.subagent_text("id", "t");
        observer.subagent_thinking("id", "t");
        observer.subagent_tool_output("id", "c", &v, true);
        observer.subagent_tool_finished("id", &[]);
        observer.subagent_finished("id", true, None);
        observer.subagent_settled("id", true);
        observer.user_message_injected("t");
    }

    /// The load-bearing test: a tap that drops a callback silently breaks the chain it wraps.
    #[test]
    fn forwards_every_callback() {
        let inner = Arc::new(Recorder::default());
        let bus = Arc::new(CompanionBus::new());
        let tap = CompanionTap::new(Arc::clone(&bus), AgentId::turn(), inner.clone());
        drive(&tap);
        let seen = inner.seen();
        for expected in ALL {
            assert!(
                seen.iter().any(|s| s == expected),
                "the tap did not forward `{expected}` to the inner observer"
            );
        }
    }

    /// The tap must not answer the journaling question itself: a `false` here would disable the
    /// mid-run release for a chain that does journal (#277 R2).
    #[test]
    fn forwards_the_journaling_answer() {
        let inner = Arc::new(Recorder::default());
        inner.journaled.store(true, Ordering::Relaxed);
        let bus = Arc::new(CompanionBus::new());
        let tap = CompanionTap::new(Arc::clone(&bus), AgentId::turn(), inner.clone());
        assert!(tap.tool_rounds_are_journaled());
    }

    /// S1's acceptance criterion, at the unit level: a sub-agent's failure and a memory write are
    /// both in the log, each attributed to the agent that produced it.
    #[test]
    fn records_a_child_failure_and_a_write_with_attribution() {
        let inner = Arc::new(Recorder::default());
        let bus = Arc::new(CompanionBus::new());
        let tap = CompanionTap::new(Arc::clone(&bus), AgentId::turn(), inner);
        let v = Value::Null;
        // A child's tool call fails.
        tap.subagent_tool("child-1", "call-9", "Bash", &v);
        tap.subagent_tool_output("child-1", "call-9", &v, true);
        // The lead writes a memory.
        record_write(Some(&bus), AgentId::turn(), "sage.remember", "fact=one");

        let log = bus.lines();
        assert!(
            log.iter().any(|l| l.contains("agent=child-1")
                && l.contains("event=tool_result")
                && l.contains("is_error=true")),
            "the child's failed call is not in the log: {log:?}"
        );
        assert!(
            log.iter()
                .any(|l| l.contains("event=memory_write") && l.contains("agent=turn")),
            "the lead's write is not in the log: {log:?}"
        );
    }

    /// A full bus drops and **counts**, and never blocks the caller.
    #[test]
    fn overflow_drops_and_counts_without_blocking() {
        let bus = CompanionBus::with_capacity(1);
        // Nothing drains fast enough to be deterministic, so just overfill well past the bound.
        for i in 0..5_000 {
            bus.record(CompanionEvent::Settled {
                agent: AgentId::turn(),
                ok: i % 2 == 0,
            });
        }
        assert!(
            bus.dropped() > 0,
            "a bus that never drops under load is not bounded in practice"
        );
    }

    /// With no bus armed the write seam costs a branch and records nothing.
    #[test]
    fn write_seam_is_inert_without_a_bus() {
        record_write(None, AgentId::turn(), "sage.remember", "fact=one");
    }

    /// **The honest-failure half of #730.** A bus that really did lose events must still report a
    /// SHORT log rather than a hang, so the fix cannot be "wait longer and call it green".
    ///
    /// A one-slot bus is overfilled, so the producer genuinely drops and counts. `lines()` then has
    /// to return — bounded — with the events the consumer actually received and NOT with the ones
    /// the channel refused. The elapsed assertion is what separates this from the old tick spin: a
    /// wall-clock wait over an already-drained consumer returns at once, and if it ever did not, the
    /// bound is still a bound rather than a hang.
    #[test]
    fn a_dropped_event_is_absent_and_still_returns_bounded() {
        let bus = CompanionBus::with_capacity(1);
        for i in 0..5_000 {
            bus.record(CompanionEvent::Settled {
                agent: AgentId::turn(),
                ok: i % 2 == 0,
            });
        }
        let dropped = bus.dropped();
        assert!(
            dropped > 0,
            "the fixture must actually drop, or it proves nothing"
        );
        let started = Instant::now();
        let log = bus.lines();
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(10),
            "a lossy bus returns bounded instead of hanging: {elapsed:?}"
        );
        // The drops are the SHORTFALL: every line is one the consumer received, and the count is
        // the enqueued total minus the drops, never the enqueued total.
        assert!(
            (log.len() as u64) < 5_000,
            "a bus that dropped {dropped} event(s) must not report all 5,000: {} line(s)",
            log.len()
        );
        assert!(
            log.iter().all(|l| l.contains("event=")),
            "the returned log is rendered content, not filler"
        );
    }

    /// Build a recalled item the way the producers do — the fields the re-score reads.
    fn duty_item(id: &str, text: &str) -> jack_dynmem::RecalledItem {
        jack_dynmem::RecalledItem {
            id: id.to_string(),
            text: text.to_string(),
            source: jack_dynmem::RecallSource::Transcript,
            is_prompt: false,
            provenance: jack_dynmem::RecallProvenance::default(),
            links: Vec::new(),
        }
    }

    fn duty_ttl() -> std::time::Duration {
        std::time::Duration::from_millis(jack_dynmem::HOT_SET_TTL_MS)
    }

    /// **The freshness requirement.** A write by **another agent** must leave the warm set fresh
    /// for the lead — this is the property §4 calls the only correctness property, because a stale
    /// hot set answers confidently from a superseded state.
    ///
    /// Driven through the bus the way a real sub-agent drives it: the child raises its write at the
    /// seam, the consumer drains it, and the lead's next admission must MISS. The bus is the
    /// out-of-band path (the epoch below covers the in-process one), so this asserts the path the
    /// epoch alone would not.
    #[test]
    fn another_agents_write_invalidates_through_the_bus() {
        let bus = CompanionBus::new();
        let duty = bus.memory();
        let epoch = jack_dynmem::write_epoch_now();

        duty.fill(
            vec![
                duty_item(
                    "recall:deploy",
                    "the deploy pipeline waits on the release gate",
                ),
                duty_item("recall:queue", "the review queue holds proposed memories"),
            ],
            epoch,
            7,
        );
        // Warm and answerable before any write: this half must hold, or the test proves nothing
        // about the invalidation that follows.
        let (outcome, items) =
            duty.admit("which queue holds proposed memories", epoch, 7, duty_ttl());
        assert_eq!(
            outcome,
            DutyAdmit::Hit,
            "the set must answer before the write"
        );
        assert!(!items.is_empty());

        // A SUB-AGENT writes. Not the lead — that is the "any agent" half of the rule.
        record_write(
            Some(&bus),
            AgentId::child("sub-1"),
            "sage.remember",
            "fact=queue",
        );

        // The consumer thread drains asynchronously, so wait for the invalidation it produces
        // rather than racing it. `lines()` is the bus's own "everything enqueued has been drained"
        // point, and it is bounded — it cannot hang this test.
        let _ = bus.lines();
        assert!(
            duty.counts().2 >= 1,
            "the write the child raised must have reached the duty's invalidation counter"
        );

        let (outcome, items) =
            duty.admit("which queue holds proposed memories", epoch, 7, duty_ttl());
        assert_eq!(
            outcome,
            DutyAdmit::Cold,
            "after another agent's write the set must be cold, not answered from a superseded state"
        );
        assert!(items.is_empty());
    }

    /// **The never-on-the-critical-path requirement.** No admission and no fill may WAIT on the
    /// duty's lock. A contended slot is a miss, and that is the whole reason the seat is a
    /// non-blocking attempt.
    ///
    /// The test holds the lock on another thread and requires both calls to return promptly. If
    /// either blocked, this would deadlock until the timeout — so the assertion is the elapsed
    /// time being far below it, not a retry.
    #[test]
    fn no_call_waits_on_the_duty() {
        let duty = Arc::new(MemoryDuty::new());
        duty.fill(vec![duty_item("recall:a", "alpha subject")], 0, 1);

        // Hold the slot from a second thread, released only after the assertions below.
        let held = Arc::clone(&duty);
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            let guard = held.slot.lock_ok();
            tx.send(()).expect("signal that the lock is held");
            let _ = done_rx.recv();
            drop(guard);
        });
        rx.recv().expect("the other thread took the lock");

        let started = std::time::Instant::now();
        let (outcome, _items) = duty.admit("alpha", 0, 1, duty_ttl());
        duty.fill(vec![duty_item("recall:b", "beta subject")], 0, 1);
        let waited = started.elapsed();

        assert_eq!(
            outcome,
            DutyAdmit::Contended,
            "a contended slot is a MISS — the duty may lose a hit, never a caller's time"
        );
        assert!(
            waited < std::time::Duration::from_millis(500),
            "admit+fill took {waited:?} with the slot held: something waited on the lock"
        );
        let _ = done_tx.send(());
    }

    /// An inert duty reads as **zero**, and the zero is visible — §7's activation rule.
    #[test]
    fn an_inert_duty_reports_zero_rather_than_nothing() {
        let duty = MemoryDuty::new();
        assert_eq!(duty.counts(), (0, 0, 0, 0));
        assert_eq!(
            duty.line(),
            "jack-companion-memory: prefetches=0 hits=0 invalidations=0 misses=0"
        );
    }

    /// The epoch, not the bus, is the in-process freshness mechanism: a write between fill and
    /// admission that never reached this consumer still drops the set.
    #[test]
    fn a_moved_epoch_drops_the_set_without_any_bus_event() {
        let duty = MemoryDuty::new();
        let epoch = jack_dynmem::write_epoch_now();
        duty.fill(
            vec![duty_item(
                "recall:deploy",
                "the deploy pipeline waits on the release gate",
            )],
            epoch,
            1,
        );
        let (outcome, _) = duty.admit("deploy pipeline", epoch + 1, 1, duty_ttl());
        assert_eq!(outcome, DutyAdmit::Written);
        assert_eq!(
            duty.counts().2,
            1,
            "the epoch mismatch counts as an invalidation"
        );
    }

    #[test]
    fn switch_truthiness_is_strict() {
        // #824 flipped this switch's default to ON, so the promotion rule is now "on unless
        // explicitly falsy": unset, empty and an unrecognised value all arm. The falsy spelling is
        // the opt-out, and it is the only thing that must disarm.
        for on in [
            None,
            Some(""),
            Some("maybe"),
            Some("1"),
            Some("true"),
            Some("TRUE"),
            Some(" yes "),
            Some("on"),
        ] {
            assert!(
                jack_config::companion_enabled(on),
                "{on:?} should arm: the default is ON"
            );
        }
        for off in [
            Some("0"),
            Some("false"),
            Some("FALSE"),
            Some(" no "),
            Some("off"),
        ] {
            assert!(
                !jack_config::companion_enabled(off),
                "{off:?} must not arm a behaviour"
            );
        }
    }
}
