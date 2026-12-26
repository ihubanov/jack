//! #711 S3: the companion's **trigger evaluator** and the two actions it may take on a turn.
//!
//! ## What this is
//!
//! S1 ([`crate::companion`]) records every observed fact and acts on nothing. The desk acts three
//! ways: an **advise** (a note left for the context), a **steer** (one directive on the model's
//! next call), and — since S4 — an **interrupt** of mid-turn work.
//!
//! The trigger list is **closed** and taken from the design page §3: T1 repeated failure, T2 a loop
//! with no progress, T3 plan drift, T4 a sub-agent going nowhere, T5 a contradicting memory. A
//! trigger not on that list is a design change, not a tuning choice, so the evaluator adds nothing
//! of its own.
//!
//! ## The bound: the answer is never touched
//!
//! The operator's rule (§3) is absolute — a companion that can interrupt the answer to the user is
//! a companion that can suppress it. The interrupt keeps that bound **by construction**, and the
//! construction is the whole safety argument: an interrupt cancels a *sub-agent*
//! ([`crate::tasks::TaskRegistry::cancel`]) and nothing else. The lead's own turn is never aborted,
//! so whatever the model was going to say it still says, and an interrupt can only ever shorten
//! work the answer was going to summarise anyway.
//!
//! Nothing here rewrites, truncates or withholds an assistant message, and no tool result is
//! re-classified. An observation stays *evidence*, never a verdict.
//!
//! ## Why all of this runs on the consumer thread
//!
//! [`SteerDesk::observe`] is called from the bus consumer ([`crate::companion`]'s `consume`), which
//! owns its own thread and can therefore afford what the turn loop cannot: taking the desk's lock.
//! The critical sections are a few map and set operations plus one `push` — no model call, no I/O,
//! no allocation beyond a note's `String` — so the consumer can never fall behind the producer far
//! enough to matter against S1's 1024-event bound. The lock is taken through
//! [`MutexExt::lock_ok`], so a panicking holder degrades that thread rather than poisoning every
//! later turn (#326).
//!
//! ## The two counting rules, and why they exist
//!
//! 1. **Once per trigger per turn.** A trigger's first firing is the informative one. Without the
//!    latch, a tool that fails five times would spend five advices on one fact and the model would
//!    learn to skim them. Later evidence for a fired trigger is counted as **suppressed**, so the
//!    latch is visible in the read-out rather than silent (§7).
//! 2. **At most one steer per turn.** A steer rewrites the next request's instruction, so two in
//!    one turn fight each other and neither is followed. When a `Steer` trigger fires and the slot
//!    is already spent it is **downgraded to an advise** — never dropped, because the acceptance
//!    (design §3, and this stage's own) is that every fired trigger produces exactly one advise or
//!    steer. A firing therefore always yields exactly one action, never two.
//! 3. **At most one interrupt per turn.** An interrupt cancels work, so it is spent once and only
//!    on evidence that the softer action already failed — see below.
//!
//! ## The escalation, and what "ignored" means
//!
//! A steer is advice the model may ignore. When it demonstrably did — the directive actually rode a
//! request ([`SteerDesk::take_directive`]) and the same failure or the same call came straight back
//! — repeating the identical advice is the one thing already known not to work, so the second
//! occurrence **escalates to an interrupt**. Two details keep it honest: only a *delivered*
//! directive counts (a steer spent but never taken is not an ignored steer), and the escalation is
//! latched to once per turn, so a long thrash cannot spend the regulator on a single fact.
//!
//! The escalation is a *lead*-attributed interrupt, and the lead cannot be aborted. So it degrades
//! where it must: escalated T1/T2 keep their directive (the model is still told what to change) and
//! gain only the fact that the advice was already ignored. Only T4 names a child, and only T4 is
//! therefore cancellable.
//!
//! ## Arming
//!
//! [`SteerDesk::arm_interrupt`] is the whole of S4's switch and defaults to OFF, so an S3 session
//! keeps S3's behaviour byte for byte: T4 still fires, but as the advise it degraded to before, and
//! an ignored steer is still merely suppressed. The loop applies a child interrupt at its assembly
//! seam ([`SteerDesk::take_interrupt`]), never mid-call.
//!
//! ## The answer is fenced
//!
//! "Never mid-call" is not enough on its own. The assembly seam cannot know whether the request it
//! is building is the last one, and when it is, the interrupt is taken, counted, cancels nothing and
//! rides a request with no successor — an interrupt that changed not one byte. Only the reply can
//! settle it, so the loop rolls the firing back ([`SteerDesk::roll_back_interrupt`]) when the reply
//! proves to be the answer. The stage can therefore delay the answer and can never replace it.
//!
//! ## The evidence seams, named honestly
//!
//! The bus does not carry everything the design's table would like, so three arms are bounded and
//! say how:
//!
//! - **T2** is name-level. [`CompanionEvent::ToolCall`] carries no call input, so the repeat is
//!   detected on a small stable hash of the tool name; two calls to the same tool with different
//!   arguments still count as a repeat.
//! - **T3** stands in for a signal the bus does not have yet. A `progress_ledger` / `GraphEvent`
//!   shaped event is not on the bus, so drift is judged as a lead `Settled` that used fewer
//!   distinct tools than the plan named — the count arriving out of band through
//!   [`SteerDesk::set_plan_steps`]. That seam is the one a `GraphEvent` tap replaces later.
//! - **T5** does not re-derive a contradiction. Whether a memory contradicts the path is the recall
//!   seam's verdict and comes in through [`SteerDesk::note_recall`]; this module only decides *when*
//!   that verdict is worth acting on (a decision-naming write afterwards).
//!
//! Every arm is reachable by constructing [`CompanionEvent`] values directly, so no arm needs a live
//! bus, a model, or a turn to be tested.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use crate::companion::{AgentId, CompanionEvent};
use crate::mutex::MutexExt;

/// The five triggers the desk judges — S3's four plus T4, which is S4's (design page §3).
///
/// Deliberately not `#[non_exhaustive]`: the list is closed, and a new variant is a design change
/// that should make every `match` in the workspace stop compiling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// T1: the same tool has failed at least twice this turn.
    RepeatedFailure,
    /// T2: the same call was requested again with no successful result in between.
    LoopNoProgress,
    /// T3: the turn settles having used fewer distinct tools than the plan named.
    PlanDrift,
    /// T4: a sub-agent has failed this many calls in a row without one success.
    SubagentGoingNowhere,
    /// T5: a write naming a decision arrived after a recall the seam called contradictory.
    MemoryContradicts,
}

impl Trigger {
    /// The design page's stable number, for log lines and the per-trial count.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RepeatedFailure => "T1",
            Self::LoopNoProgress => "T2",
            Self::PlanDrift => "T3",
            Self::SubagentGoingNowhere => "T4",
            Self::MemoryContradicts => "T5",
        }
    }

    /// The action this trigger resolves to before the one-steer-per-turn bound is applied.
    ///
    /// A repetition is a fact about *this* loop, and only the loop can break it, so the two
    /// repetition triggers steer. Drift and a contradicting memory are frame facts the model can
    /// weigh itself, so they advise. A child going nowhere is the one case where the work itself is
    /// the problem and can be stopped, so T4 interrupts — and degrades to the steer when the
    /// interrupt is not armed.
    #[must_use]
    pub fn action(self) -> Action {
        match self {
            Self::RepeatedFailure | Self::LoopNoProgress => Action::Steer,
            Self::SubagentGoingNowhere => Action::Interrupt,
            Self::PlanDrift | Self::MemoryContradicts => Action::Advise,
        }
    }

    /// The advice or directive text this trigger contributes.
    ///
    /// The text carries its own `[companion]` marker, the way every other steer in the tree carries
    /// `[planner]` or `[deliver]`. A caller that injects it must **not** add a second marker; a
    /// caller that logs it gets the marker for free.
    #[must_use]
    pub fn note(self) -> &'static str {
        match self {
            Self::RepeatedFailure => {
                "[companion] The same tool has failed twice this turn. Stop resending it: read the \
                 error and either fix the call or reach the same result another way."
            }
            Self::LoopNoProgress => {
                "[companion] This is the same call again, with no successful result in between. \
                 Something about the approach is not working — change it rather than repeating \
                 the identical call once more."
            }
            Self::PlanDrift => {
                "[companion] The turn is settling having used fewer tools than the plan named. \
                 Before it ends, say which planned steps are actually complete and which were \
                 skipped."
            }
            Self::MemoryContradicts => {
                "[companion] A memory that conflicts with where this path has gone was just \
                 written. Reconcile the two before relying on the earlier one."
            }
            Self::SubagentGoingNowhere => {
                "[companion] A sub-agent is failing call after call without one success. It has \
                 been stopped; take the result it had, or respawn it with a narrower brief."
            }
        }
    }

    /// Whether this trigger escalates to an interrupt when its earlier steer was ignored (S4).
    ///
    /// Only the two repetition triggers escalate. A steering advise (T3, T5) becoming an interrupt
    /// would cancel a child for a fact the model was already told; T4 is the interrupt already.
    #[must_use]
    pub fn escalates(self) -> bool {
        matches!(self, Self::RepeatedFailure | Self::LoopNoProgress)
    }

    /// The trigger a delivered-and-ignored steer escalates to.
    ///
    /// Each repetition escalates to its *other* form, so the escalation is attributable: a fired
    /// T1 that comes back as a repeat is T2's evidence, and it appears in the tally under the
    /// trigger that actually matched rather than under a number the caller never saw fire.
    #[must_use]
    pub fn escalated(self) -> Self {
        match self {
            Self::RepeatedFailure => Self::LoopNoProgress,
            Self::LoopNoProgress => Self::RepeatedFailure,
            other => other,
        }
    }

    /// The firing bitmap slot. Kept exhaustive so a new variant must be given a slot.
    fn idx(self) -> usize {
        match self {
            Self::RepeatedFailure => 0,
            Self::LoopNoProgress => 1,
            Self::PlanDrift => 2,
            Self::SubagentGoingNowhere => 4,
            Self::MemoryContradicts => 3,
        }
    }
}

/// The three actions the desk can take.
///
/// Ordered by escalation: an advise changes nothing, a steer asks for a change, an interrupt stops
/// work the answer was going to carry. §3's bound holds at every step — none of the three can end
/// the lead's turn or stand in for its answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// A note left in the context; the turn carries on untouched.
    Advise,
    /// One directive on the model's next call; at most one of these per turn.
    Steer,
    /// Cancel a named sub-agent. The lead's own turn is never aborted, so a lead-attributed
    /// interrupt degrades to its directive text.
    Interrupt,
}

/// What an interrupt points at, carried to the loop's assembly seam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InterruptTarget {
    /// A sub-agent's spawn id — the one thing an interrupt may cancel.
    Child(String),
    /// The lead's own turn, which cannot be aborted and so only gains the text.
    Turn,
}

/// How many calls a sub-agent must fail in a row, with no success between, before T4 fires (#711
/// S4).
///
/// Three, not two: a single retry is normal work and cancelling on it would interrupt children that
/// were about to recover, while a third identical failure is a child that is not reading its own
/// errors. A success anywhere in the streak resets the count.
const T4_FAILURES: u32 = 3;

/// The words a [`CompanionEvent::MemoryWrite`] detail uses when the write **names a decision**.
///
/// `detail` is a free-form string from the write seam (`sage.rs` sends `staged` / `committed`), so
/// this is a substring test rather than a parse. It stays small on purpose: a token that does not
/// read as "a decision changed" does not justify spending T5's one firing.
const DECISION_TOKENS: &[&str] = &["decision", "decided", "supersede", "revers", "contradict"];

/// Words a recalled item uses when it is **standing in front of** the current path — an earlier
/// reading, a superseded value, something to distrust.
///
/// T5's first half is "a recall the seam called contradictory", and the seam has no judge to ask:
/// the frozen decision input is prose. So the verdict is a named substring rule, stated rather than
/// implied, the way T2's repeat is name-level and T3's plan arrives out of band.
const CONTRAST_MARKERS: &[&str] = &[
    "earlier",
    "previous",
    "previously",
    "was ",
    "were ",
    "used to",
    "no longer",
    "instead",
    "supersed",
    "distrust",
    "obsolete",
    "deprecated",
];

/// Does `item` stand against `path` on a subject they share?
///
/// A contradiction needs BOTH halves: shared subject (otherwise the recall is about something
/// else and agreeing is meaningless) and a contrast marker (otherwise it is just a second fact).
/// It is deliberately over-eager — a false positive costs a note the model may discard, a false
/// negative costs the whole trigger — and it is only ever consulted for the lead's own recall.
#[must_use]
pub fn contradicts_path(item: &str, path: &str) -> bool {
    let item_l = item.to_ascii_lowercase();
    let path_l = path.to_ascii_lowercase();
    let shared = path_l
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() > 4)
        .any(|w| item_l.contains(w));
    shared
        && CONTRAST_MARKERS
            .iter()
            .any(|marker| item_l.contains(marker))
}

/// The step count a turn's opening prompt states, for T3 (`0` when it states none).
///
/// Reads the numbering a plan is written in — `1)`, `2.`, `→`, or a "three steps:" preamble — and
/// takes the larger of the numbered marks and the spelled-out count. A prose prompt with no plan
/// yields zero, which is exactly what disables T3 for it.
#[must_use]
pub fn plan_steps_in(prompt: &str) -> usize {
    let numbered = prompt
        .split(|c: char| c.is_whitespace() || c == '(' || c == ',')
        .map(|tok| tok.trim_end_matches([')', '.', ':']))
        .filter(|digits| {
            !digits.is_empty() && digits.len() <= 2 && digits.chars().all(|c| c.is_ascii_digit())
        })
        .count();
    let spelled = [
        ("one step", 1),
        ("two step", 2),
        ("three step", 3),
        ("four step", 4),
        ("five step", 5),
        ("six step", 6),
    ]
    .iter()
    .find(|(words, _)| prompt.to_ascii_lowercase().contains(words))
    .map_or(0, |(_, n)| *n);
    numbered.max(spelled)
}

/// Whether a write's `detail` says a *decision* was recorded, rather than just that a row moved.
fn names_decision(detail: &str) -> bool {
    let detail = detail.to_ascii_lowercase();
    DECISION_TOKENS.iter().any(|token| detail.contains(token))
}

/// A small, stable hash of a tool name — T2's stand-in for call identity.
///
/// FNV-1a, truncated to 32 bits: stable across runs and builds (unlike `DefaultHasher`, whose seed
/// is unspecified), and small enough that the desk needs only a `u32`. Level identity only, because
/// [`CompanionEvent::ToolCall`] carries no input to hash; see the module docs.
fn signature(name: &str) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in name.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

/// The per-turn tally and the queued actions. `Send + Sync`, cheap, never blocks the turn loop.
///
/// One desk belongs to one turn: the latches and the steer slot are turn-scoped, so a new turn
/// starts from [`SteerDesk::new`] rather than from a reset. The counters are the §7 read-out — for a
/// desk that never fired they are **zero**, and [`Self::line`] prints that zero, because an inert
/// stage must be visible as inert rather than indistinguishable from an unarmed one.
pub struct SteerDesk {
    inner: Mutex<Inner>,
    /// Counters live outside the lock so [`Self::counts`] and a firing cannot contend.
    advises: AtomicU64,
    steers: AtomicU64,
    suppressed: AtomicU64,
    /// S4's read-out (§7). Kept off the §7 line's existing three so the S3 shape does not move.
    interrupts: AtomicU64,
    /// Events the turn has handed to the bus and the desk has not judged yet (#711 S4).
    ///
    /// The desk is judged on the bus's CONSUMER thread, but the turn loop ACTS on it — takes an
    /// interrupt, commits one, rolls one back — from its own. Without a barrier the loop decides
    /// about a firing whose event is still in the channel, in either direction: it takes and finds
    /// nothing queued, or it rolls back a take that never happened. `seen`/`judged` make "the desk
    /// has caught up with what the turn already did" an observable fact rather than a hope.
    seen: AtomicU64,
    /// Events the consumer has finished judging — the other half of [`Self::settle`].
    judged: AtomicU64,
    /// Signalled by the consumer after every judgement, so [`Self::settle`] WAITS instead of
    /// spinning. A `yield_now` loop is not enough under a loaded runner: with a test binary's other
    /// threads in front of it the consumer goes un-scheduled, the spin spends its whole budget in
    /// one slice, and the loop proceeds against a desk that never caught up — measured, one run in
    /// six, with the same counts CI reported.
    judged_cv: Condvar,
    /// The mutex `judged_cv` waits on. Separate from `inner`: a waiter must not block a judge, and
    /// the wait predicate reads an atomic, so nothing needs the inner lock held while waiting.
    judged_guard: Mutex<()>,
    /// #711 T2 read-out, split by the identity that caused it: a steer spent on RE-READING a path.
    ///
    /// T2 used to be name-level, so "a loop with no progress" collapsed a re-read and an identical
    /// repeat into one number. The call identity separates them, and #696's step-economy measure is
    /// exactly what the two of them move, so they are counted apart rather than summed.
    reread_steers: AtomicU64,
    /// #711 T2 read-out: a steer spent on an identical (or near-identical) REPEAT of a call.
    repeat_steers: AtomicU64,
}

/// How long [`SteerDesk::settle`] will wait before giving up.
///
/// The bound is what keeps a dead consumer, or a dropped event, from wedging the turn loop. Two
/// seconds is far longer than a judgement takes (it is a lock and a push) and far shorter than a
/// model call, so a *live* desk never times out and a broken one costs one model call at most.
const SETTLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// The latches, the evidence buffer and the queue. Everything under the one lock.
#[derive(Default)]
struct Inner {
    /// Rule 1: which triggers have already fired this turn.
    fired: [bool; 5],
    /// Rule 2: whether the turn's one steer has been spent.
    steer_taken: bool,
    /// Notes awaiting [`SteerDesk::drain_notes`].
    notes: Vec<String>,
    /// The turn's single directive, awaiting [`SteerDesk::take_directive`].
    directive: Option<String>,
    /// `call_id` → tool name, so a result can be attributed: a `ToolResult` carries no name.
    calls: HashMap<String, String>,
    /// Tool name → how many of its results were errors this turn (T1).
    failures: HashMap<String, u32>,
    /// Every distinct tool requested this turn (T3's "what was actually done").
    distinct_tools: HashSet<String>,
    /// The previous call's signature, cleared by any successful result (T2).
    ///
    /// Only consulted for a call that carries NO input. A call with an input is judged by
    /// [`Self::identity`] instead, which can tell two calls of one tool apart (#711 T2).
    last_sig: Option<u32>,
    /// The kind of waste the LAST call judgement found, if any - `reread`, `repeat`,
    /// `near_repeat`, else `None` (#711 T2).
    ///
    /// `Inner::judge` returns only the trigger, so by the time `SteerDesk::observe` takes the
    /// action the kind it was decided on is gone. The #711 A/B reads a re-read and a repeat as
    /// SEPARATE counters - that is what #711's call identity exists to make visible - so the kind
    /// is kept here for the attribution in `observe`.
    last_waste: Option<&'static str>,
    /// Call identities already seen this turn, and what has changed since (#711 T2, #696).
    ///
    /// The module behind this measures 378 wasted rounds on passing trials in the block-5 control
    /// arm — re-reads, repeats and near-repeats — and none of them were visible to the old
    /// name-level signature.
    identity: crate::companion_identity::IdentityDesk,
    /// How many steps the plan claimed; zero means no plan was supplied (T3).
    plan_steps: usize,
    /// Whether a recall the seam called contradictory has been admitted (T5).
    contradicting_recall: bool,
    /// The id of the last recall, so T5's note can name what it is arguing with.
    last_recall: Option<String>,
    /// Whether S4's interrupt arm is on. Off is the exact S3 behaviour.
    interrupt_armed: bool,
    /// Whether this turn's one interrupt is spent (rule 3).
    interrupt_taken: bool,
    /// Whether a steer's directive actually rode a request — the test of "ignored".
    directive_delivered: bool,
    /// The queued interrupt, awaiting [`SteerDesk::take_interrupt`].
    interrupt: Option<(InterruptTarget, String)>,
    /// An interrupt was TAKEN and no reply has yet proved the turn continues past it. Committed by
    /// [`SteerDesk::commit_interrupt`], retracted by [`SteerDesk::roll_back_interrupt`].
    interrupt_pending: bool,
    /// Child id → failing calls since its last success (T4).
    child_failures: HashMap<String, u32>,
}

impl SteerDesk {
    /// An empty desk for one turn. Every counter is zero and nothing is latched.
    #[must_use]
    pub fn new() -> std::sync::Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(Inner::default()),
            advises: AtomicU64::new(0),
            steers: AtomicU64::new(0),
            suppressed: AtomicU64::new(0),
            interrupts: AtomicU64::new(0),
            seen: AtomicU64::new(0),
            judged: AtomicU64::new(0),
            judged_cv: Condvar::new(),
            judged_guard: Mutex::new(()),
            reread_steers: AtomicU64::new(0),
            repeat_steers: AtomicU64::new(0),
        })
    }

    /// Judge one bus event. Called on the CONSUMER thread, so it must never block or panic.
    ///
    /// Returns the action taken, or `None` when nothing fires. Both counting rules are applied
    /// here, in one place, so no caller can forget them: a trigger that already fired is
    /// **suppressed**, and a steer with the slot spent is **downgraded** to an advise rather than
    /// dropped. Because the downgrade happens before the note is queued, a firing always produces
    /// exactly one entry in the tally and one in the notes — never two, never none.
    pub fn observe(&self, event: &CompanionEvent) -> Option<(Trigger, Action)> {
        let fired = self.judge(event);
        // Bumped on EVERY path, so `settle` counts judged events and not fired ones, and the wake
        // is unconditional: a waiter is waiting for the COUNT, not for this event's outcome.
        self.judged.fetch_add(1, Ordering::Release);
        drop(self.judged_guard.lock_ok());
        self.judged_cv.notify_all();
        fired
    }

    /// Judge one event: the body of [`Self::observe`], split out so the settled-count bump sits on
    /// one path and no early return can skip it.
    fn judge(&self, event: &CompanionEvent) -> Option<(Trigger, Action)> {
        let mut inner = self.inner.lock_ok();
        let mut trigger = inner.judge(event)?;

        // Rule 1: the first firing of a trigger is the informative one — with ONE exception. A
        // repetition whose steer the model was handed and ignored is not more of the same advice;
        // it is the proof that advice does not work here, and it escalates (rule 3).
        let mut escalated = false;
        if inner.fired[trigger.idx()] {
            escalated = trigger.escalates()
                && inner.interrupt_armed
                && inner.directive_delivered
                && !inner.interrupt_taken
                && !inner.fired[trigger.escalated().idx()];
            if !escalated {
                self.suppressed.fetch_add(1, Ordering::Relaxed);
                return None;
            }
            // The delivery is what was ignored, and it is now spent.
            inner.directive_delivered = false;
            trigger = trigger.escalated();
        }
        inner.fired[trigger.idx()] = true;

        // Rule 2: one steer a turn; a second steer becomes an advise, never a drop.
        //
        // An escalation is an interrupt whatever its trigger's normal action is: it matched because
        // its own steer went ignored, which is exactly the evidence that steering does not work
        // here. Falling back to the escalated trigger's `action()` would degrade T1→T2 into another
        // steer and then, the slot being spent, into the very advise that had already failed.
        let mut action = if escalated {
            Action::Interrupt
        } else {
            match trigger.action() {
                // S4 off: the interrupt stage degrades to the action it had before it existed, so
                // an unarmed desk behaves exactly as it did in S3.
                Action::Interrupt if !inner.interrupt_armed => Action::Steer,
                other => other,
            }
        };
        // Rule 3: one interrupt a turn, and its subjects (work) are stricter than a steer's
        // (words), so a second one is a steer rather than another cancellation.
        if action == Action::Interrupt && inner.interrupt_taken {
            action = Action::Steer;
        }
        if action == Action::Steer {
            if inner.steer_taken {
                action = Action::Advise;
            } else {
                inner.steer_taken = true;
            }
        }
        if action == Action::Interrupt {
            inner.interrupt_taken = true;
        }

        // Rule 4: exactly one action for this firing.
        match action {
            Action::Advise => self.advises.fetch_add(1, Ordering::Relaxed),
            Action::Steer => self.steers.fetch_add(1, Ordering::Relaxed),
            Action::Interrupt => self.interrupts.fetch_add(1, Ordering::Relaxed),
        };

        // #711 T2: a steer spent on a repeat is split by the kind of repeat it was. Only a
        // NON-escalated T2 can be classified: an escalated T1 becomes T2 by name, but its evidence
        // arrived on a result, which carries no identity.
        if !escalated && trigger == Trigger::LoopNoProgress && action == Action::Steer {
            match inner.last_waste {
                Some("reread") => self.reread_steers.fetch_add(1, Ordering::Relaxed),
                Some("repeat" | "near_repeat") => {
                    self.repeat_steers.fetch_add(1, Ordering::Relaxed)
                }
                _ => 0,
            };
        }

        // A T5 note names the recall it is arguing with, which is why the recall id is kept.
        let note = match trigger {
            Trigger::MemoryContradicts => match inner.last_recall.as_deref() {
                Some(id) => format!("{} (contradicting recall {id})", trigger.note()),
                None => trigger.note().to_string(),
            },
            Trigger::SubagentGoingNowhere => match inner.worst_child_name() {
                Some(id) => format!("{} (agent {id})", trigger.note()),
                None => trigger.note().to_string(),
            },
            _ => trigger.note().to_string(),
        };
        // An escalation says why it is louder than the advise the model already had.
        let note = if action == Action::Interrupt && trigger.escalates() {
            format!("{note} The steer was not followed and the same problem came straight back.")
        } else {
            note
        };
        if action == Action::Steer {
            inner.directive = Some(note.clone());
            // Delivery is settled HERE, when the steer is put on the wire for the next request —
            // not when an assembly takes it. The model can reach the repeat that proves this steer
            // was ignored without the assembly having got to the take (measured: one run in five),
            // and an escalation decided on `take_directive` alone then reads "never delivered" and
            // is suppressed. A steer queued here IS delivered: it rides the very request the repeat
            // is judged in.
            inner.directive_delivered = true;
        }
        // Which interrupt, if any. A child is the only cancellable subject; the lead's own turn is
        // not, so a lead-attributed escalation still needs the text carried.
        let target = (action == Action::Interrupt).then(|| match inner.worst_child_name() {
            Some(id) if trigger == Trigger::SubagentGoingNowhere => {
                InterruptTarget::Child(id.to_string())
            }
            _ => InterruptTarget::Turn,
        });
        if let Some(target) = target.clone() {
            inner.interrupt = Some((target, note.clone()));
        }
        // The note travels one way only. A child interrupt is announced by the applier beside the
        // cancel it performs, so queueing it here too would hand the model the same sentence twice;
        // a Turn-targeted interrupt is never applied, so its note must go out as an ordinary note.
        if !matches!(target, Some(InterruptTarget::Child(_))) {
            inner.notes.push(note);
        }
        Some((trigger, action))
    }

    /// Drain the queued notes for the assembly seam. Empty when nothing fired.
    ///
    /// Drained rather than read, so a note is spent once: the assembly seam folds it into this
    /// request and the next request does not see a stale copy.
    pub fn drain_notes(&self) -> Vec<String> {
        std::mem::take(&mut self.inner.lock_ok().notes)
    }

    /// Take the turn's ONE directive. `None` when the steer slot is unused.
    ///
    /// Taken, not read: the directive is for the next model call only, and a directive the model
    /// keeps seeing every call is one it learns to ignore.
    pub fn take_directive(&self) -> Option<String> {
        let mut inner = self.inner.lock_ok();
        // Delivery is already recorded at the queue site; taking it here must not clear or re-set
        // it. A LATCH, not an assignment: later assemblies of the turn all get `None`, and an
        // assignment would un-deliver the steer under the repeat that is judging it.
        inner.directive.take()
    }

    /// Record or revoke the delivery of the current directive.
    ///
    /// Delivery is set at the queue site, because a steer queued for the next request has ridden
    /// it. This exists for callers that know a steer was dropped before it was sent, and for tests
    /// that need the never-sent case stated exactly.
    pub fn set_delivered(&self, delivered: bool) {
        self.inner.lock_ok().directive_delivered = delivered;
    }

    /// Take the turn's ONE interrupt for the assembly seam. `None` when none fired, or when the
    /// turn's interrupt was already applied.
    ///
    /// Drained on the same rule as the directive: the loop cancels the child once. An armed desk
    /// with nothing to interrupt returns `None` and costs nothing.
    pub fn take_interrupt(&self) -> Option<(InterruptTarget, String)> {
        let mut inner = self.inner.lock_ok();
        let queued = inner.interrupt.take();
        if queued.is_some() {
            inner.interrupt_pending = true;
        }

        queued
    }

    /// The reply proved the turn continues past this interrupt, so the take stands.
    ///
    /// The commit is the other half of [`Self::roll_back_interrupt`] and the reason the fence is
    /// not simply "retract every interrupt at the answer": a take that was followed by another model
    /// call really did stop something while the turn still had work to do, and erasing it at the end
    /// would report a child as never cancelled. Only a take with NO tool call after it is retracted.
    pub fn commit_interrupt(&self) {
        self.inner.lock_ok().interrupt_pending = false;
    }

    /// Put back an interrupt that fired and turned out to have no successor request.
    ///
    /// **This is the answer fence.** The assembly that takes an interrupt runs between model calls,
    /// so it cannot know whether the request it is assembling is the last one — and when it is, the
    /// answer is already the reply to it: the take has happened, the child cancel has reached
    /// nothing (there is no in-flight call to stop at an assembly), and the note rides a request
    /// with no successor. Measured: the S4 escalation is judged on the turn's last tool result, so
    /// exactly that happened, and the frame reported an interrupt that changed not one byte.
    ///
    /// Only the reply can settle it, so the rollback happens there: the model's answer came back
    /// with no tool call and the run is concluding, which is the only shape that proves nothing
    /// followed. The firing is then recounted as a suppression — what it was — so the tally reports
    /// what the stage achieved, not what it attempted.
    ///
    /// The frame is written at the end, so nobody observes the intermediate count; `Relaxed` is
    /// enough and no ordering against the other counters is needed.
    pub fn roll_back_interrupt(&self) {
        let mut inner = self.inner.lock_ok();
        // Two shapes owe a retraction, and each proves on its own that nothing followed:
        //
        // (a) a TAKE that no reply continued — `interrupt_pending`, and
        // (b) a firing judged after the answer's own assembly had already been built, so the
        //     interrupt is still QUEUED and was never taken. Measured (#711 S4): the seam for a
        //     request is built from the previous round, while the escalation is judged on the last
        //     tool result, so the order at the answer is take-then-judge. `interrupts` is already
        //     incremented at judgement, and nobody will take a queue the turn has left behind — the
        //     next assembly belongs to a later turn. Without this the count depended on whether the
        //     consumer won a race, which is what made the arms flaky in both directions.
        //
        // A take the turn CONTINUED past is neither: it was committed, it really stopped something.
        let queued = inner.interrupt.is_some();
        if !inner.interrupt_pending && !queued {
            return;
        }
        // Whatever is still owed, the queue cannot ride a request that is already built.
        inner.interrupt = None;
        inner.interrupt_pending = false;
        drop(inner);
        self.interrupts.fetch_sub(1, Ordering::Relaxed);
        self.suppressed.fetch_add(1, Ordering::Relaxed);
        // On the wire in the shape [`crate::companion::CompanionEvent::line`] uses, because the
        // counts alone cannot show a retraction: a zero is equally what a stage that never fired
        // reads as. `agent=turn` because the rollback is only ever the lead's answer.
        jack_provider::debug::log(
            "jack-companion: agent=turn event=interrupt action=rolled_back reason=the_final_answer",
        );
    }

    /// Arm (or disarm) S4's interrupt stage. Off is the exact S3 behaviour, and the default.
    pub fn arm_interrupt(&self, armed: bool) {
        self.inner.lock_ok().interrupt_armed = armed;
    }

    /// Whether S4's interrupt stage is armed.
    #[must_use]
    pub fn interrupt_armed(&self) -> bool {
        self.inner.lock_ok().interrupt_armed
    }

    /// Note that one more event is on its way to the desk.
    ///
    /// Called by the bus BEFORE it sends, so a [`Self::settle`] in the turn loop can never miss an
    /// event the turn had already recorded. Never judged, so `seen` can only run ahead of `judged`
    /// by work that is genuinely in flight.
    pub fn note_enqueued(&self) {
        self.seen.fetch_add(1, Ordering::Release);
    }

    /// Undo a [`Self::note_enqueued`] for an event the channel dropped.
    ///
    /// `seen` counts in-flight work, and a dropped event is not in flight. The consumer cannot have
    /// judged it (it was never sent), so `judged` never passes `seen` and the subtraction cannot
    /// underflow into a false "settled" — it restores the exact count.
    pub fn note_dropped(&self) {
        self.seen.fetch_sub(1, Ordering::Release);
    }

    /// Wait — bounded, never blocking the turn on a stuck consumer — until the desk has judged
    /// every event the turn has already handed to the bus.
    ///
    /// This is what makes the S4 fence decidable. The fence asks "did the reply carry a tool call,
    /// and was an interrupt taken?" at the same moment the escalation producing that interrupt is
    /// still crossing a channel to another thread. Both answers raced, and CI caught each side on
    /// `main`: an answer arriving first left `interrupt_pending` false, so the rollback saw nothing
    /// and an interrupt counted that nothing followed (`interrupts=1`); an assembly first left the
    /// queue empty, so nothing was taken and the escalation degraded to a suppression
    /// (`interrupts=0 suppressed=2`). Neither is a stale counter — both are the loop acting on a
    /// desk that had not caught up.
    ///
    /// It waits for the turn's OWN already-recorded work rather than for new input, so it settles
    /// instead of adding latency: a settled desk returns on the first comparison.
    pub fn settle(&self) {
        let target = self.seen.load(Ordering::Acquire);
        if self.judged.load(Ordering::Acquire) >= target {
            return;
        }
        // Take the guard BEFORE re-reading, or a wake between the read and the wait is lost. The
        // `notify_all` above fires with the guard released for exactly this pairing.
        let mut guard = self.judged_guard.lock_ok();
        let deadline = std::time::Instant::now() + SETTLE_TIMEOUT;
        while self.judged.load(Ordering::Acquire) < target {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break;
            }
            let (g, _) = self
                .judged_cv
                .wait_timeout(guard, left)
                .unwrap_or_else(|e| e.into_inner());
            guard = g;
        }
    }

    /// `(reread_steers, repeat_steers)` — the #711 T2 split of the steers above.
    ///
    /// Kept out of [`Self::counts`] so the tuple the S3/S4 arms were written against does not move;
    /// the two kinds sum to at most the `steers` of that tuple.
    #[must_use]
    pub fn waste_counts(&self) -> (u64, u64) {
        (
            self.reread_steers.load(Ordering::Relaxed),
            self.repeat_steers.load(Ordering::Relaxed),
        )
    }

    /// (advises, steers, interrupts, suppressed) — `suppressed` = triggers that fired after their
    /// one action.
    ///
    /// Total and honest: a desk that was never given an event returns four zeros, not garbage.
    #[must_use]
    pub fn counts(&self) -> (u64, u64, u64, u64) {
        (
            self.advises.load(Ordering::Relaxed),
            self.steers.load(Ordering::Relaxed),
            self.interrupts.load(Ordering::Relaxed),
            self.suppressed.load(Ordering::Relaxed),
        )
    }

    /// One log line, in the shape [`CompanionEvent::line`] uses.
    ///
    /// Printed at turn end even when the desk never fired, so §7's activation rule holds: an inert
    /// evaluator reads as `advises=0 steers=0 suppressed=0` and cannot be mistaken for one that was
    /// never built.
    #[must_use]
    pub fn line(&self) -> String {
        let (advises, steers, interrupts, suppressed) = self.counts();
        let (reread, repeat) = self.waste_counts();
        format!(
            "jack-companion-steer: advises={advises} steers={steers} interrupts={interrupts} \
             suppressed={suppressed} reread_steers={reread} repeat_steers={repeat}"
        )
    }

    /// Supply the plan's step count, so T3 has something to call drift.
    ///
    /// The seam for the signal the bus does not carry (§7): once a `GraphEvent` reaches the bus the
    /// evaluator reads the frontier here instead. `0` (the default) disables T3 — a turn with no
    /// plan cannot drift from one.
    pub fn set_plan_steps(&self, n: usize) {
        self.inner.lock_ok().plan_steps = n;
    }

    /// Clear the turn's latches — the desk outlives a turn on the session bus, so everything
    /// [`Inner`] holds belongs to one turn and must not leak into the next.
    ///
    /// The three counters deliberately SURVIVE: they are the stage's read-out for the run, and a
    /// second turn that reset them would report the last turn's work as zero. What is cleared is
    /// the evidence buffer and the two counting rules' latches (which triggers fired, whether the
    /// one steer was spent), because those are per-turn by definition.
    ///
    /// Two things also survive, for one reason: they describe WORK STILL IN FLIGHT rather than the
    /// turn that observed it (#921). A queued interrupt has not been taken yet, and a child's
    /// failure streak is a property of that child, not of the turn.
    ///
    /// Before #921 neither could vanish, because the lead waited in place for its child: every
    /// firing was taken inside the turn that judged it. A detach now hands the lead its answer in a
    /// NEW turn, so the boundary arrives between the judgement and the assembly that would have
    /// applied it. Measured (`s4_a_child_going_nowhere_…`): the child's third failure queued the
    /// interrupt in the very turn that returned the lead's answer, this reset then wiped it before
    /// `apply_companion_interrupt` ran, and the whole stage reported `interrupts=0` with a trace
    /// reading `queue=true` at the reset.
    pub fn reset_turn(&self) {
        let mut inner = self.inner.lock_ok();
        // The ARM is not turn state: it was resolved once from the switch at construction, so
        // rebuilding `Inner` wholesale would silently disarm the stage after the first turn and
        // make S4 an armed-once-then-inert stage.
        let armed = inner.interrupt_armed;
        // #921: the in-flight pair, taken before the wholesale replace below drops them. The take
        // is per-turn on the far side: a carried interrupt is applied once, because
        // `take_interrupt` empties the queue as it hands it over.
        let carried = inner.interrupt.take();
        let pending = inner.interrupt_pending;
        let streaks = std::mem::take(&mut inner.child_failures);
        *inner = Inner {
            interrupt_armed: armed,
            interrupt: carried,
            interrupt_pending: pending,
            child_failures: streaks,
            ..Inner::default()
        };
    }

    /// Record that a recall was admitted, and whether the recall seam judged it contradictory.
    ///
    /// The verdict is the seam's, not this module's: comparing a memory against the frozen decision
    /// input needs the input, which the bus does not carry. Only `contradicts == true` arms T5.
    pub fn note_recall(&self, item_id: &str, contradicts: bool) {
        let mut inner = self.inner.lock_ok();
        inner.last_recall = Some(item_id.to_string());
        if contradicts {
            inner.contradicting_recall = true;
        }
    }
}

impl Inner {
    /// The evidence arms. Returns the trigger this one event completes, if any.
    ///
    /// Every arm mutates the buffer even when it does not fire, because the buffer is what a later
    /// event is judged against. Arms return `None` for events they do not read at all.
    fn judge(&mut self, event: &CompanionEvent) -> Option<Trigger> {
        match event {
            CompanionEvent::ToolCall {
                agent,
                call_id,
                name,
                input,
            } => {
                self.calls.insert(call_id.clone(), name.clone());
                // T1/T2/T3 are the LEAD's. A child's failures are T4's evidence, and a child
                // repeating its own call must not take the turn's one steer out from under it;
                // T3's plan is likewise the lead's, so a child's tools are not steps the lead took.
                // `calls` is kept for both, because a result carries no name and needs attributing.
                if *agent != AgentId::Turn {
                    return None;
                }
                self.distinct_tools.insert(name.clone());
                // T2: this call repeats an earlier one with nothing changing in between (#711 T2).
                //
                // The identity carries the call's input, so two `Read`s of different files are no
                // longer the same call, and a repeat is only a repeat while nothing has been
                // written since. An input-less call (a test that only cares that a call happened)
                // falls back to the name-level signature this arm used before, so it keeps the
                // exact behaviour the older arms were written against.
                if input.is_null() {
                    // Name-level only: there is no input to classify, so there is no kind either.
                    self.last_waste = None;
                    let sig = signature(name);
                    let repeated = self.last_sig == Some(sig);
                    self.last_sig = Some(sig);
                    return repeated.then_some(Trigger::LoopNoProgress);
                }
                let canonical = crate::companion_identity::canonical(name, input);
                // Adjacency is recorded EVERY call: an input-less call and the repeat arms below
                // still need the previous signature, whichever branch fires.
                let sig = signature(name);
                let adjacent = self.last_sig == Some(sig);
                self.last_sig = Some(sig);
                let waste = self.identity.note(name, &canonical);
                // Kept for `observe`: the trigger alone loses which kind of waste caused it.
                self.last_waste = waste.as_ref().map(crate::companion_identity::Waste::as_str);
                match waste {
                    Some(crate::companion_identity::Waste::Reread { .. }) => {
                        // A re-read of a tool that has ALREADY failed is T1's, not T2's. Both are
                        // true at once — the call is a re-read *and* the tool's second failure — but
                        // T1 only learns of it on the RESULT, a step later than this call, so
                        // claiming it here spends the turn's steer and leaves T1's escalation (S4)
                        // with its own slot already taken: interrupts fell to 0 and the copy got an
                        // advise for the one thing an interrupt exists for.
                        //
                        // Nothing is lost by deferring: the result immediately below reaches the
                        // tool's second failure, so T1 fires on the same evidence, one step later
                        // and with the louder action.
                        let already_failed = self.failures.get(name).is_some_and(|n| *n >= 1);
                        (!already_failed).then_some(Trigger::LoopNoProgress)
                    }
                    // A repeat keeps the OLD adjacency rule: T1 fires on the result, so on the second
                    // of two failing calls a non-adjacent repeat must not pre-claim the slot either.
                    Some(_) => adjacent.then_some(Trigger::LoopNoProgress),
                    None => None,
                }
            }
            CompanionEvent::ToolResult {
                agent,
                call_id,
                is_error,
            } => {
                // The result carries no name; the call before it does. A dropped call event means
                // no attribution, and an unattributed result is skipped rather than guessed at.
                let Some(name) = self.calls.get(call_id).cloned() else {
                    jack_provider::debug::log(&format!(
                        "jack-companion: agent={} event=trace unattributed call_id={call_id} \
                         known={}",
                        agent.as_str(),
                        self.calls.len()
                    ));
                    return None;
                };
                // T4: a CHILD failing call after call with nothing succeeding. Lead results are
                // T1's — a lead that fails three times is the turn's own problem and has the
                // directive for it, while a child's streak is evidence that the child itself is
                // the problem and is the one thing an interrupt can stop.
                //
                // A child result is T4's and nothing else's. Letting it fall through into T1 fired
                // a second, louder trigger on the same evidence, spent the turn's one steer on the
                // downgraded T1, and left T4 to degrade to an advise — the three child arms in this
                // module are what caught it.
                if let AgentId::Child(id) = agent {
                    if *is_error {
                        let streak = self.child_failures.entry(id.clone()).or_insert(0);
                        *streak += 1;
                        return (*streak >= T4_FAILURES).then_some(Trigger::SubagentGoingNowhere);
                    }
                    // A success is progress, so the child's streak starts over.
                    self.child_failures.remove(id);
                    return None;
                }
                if *is_error {
                    // T1: the same failing tool a second time.
                    let seen = self.failures.entry(name).or_insert(0);
                    *seen += 1;
                    if *seen >= 2 {
                        return Some(Trigger::RepeatedFailure);
                    }
                } else {
                    // A success is progress, so the next identical call is no longer a loop.
                    self.last_sig = None;
                    self.identity.success();
                }
                None
            }
            CompanionEvent::Settled { agent, .. } => {
                // Only the lead settles a plan; a child's settle would end the comparison early.
                if *agent != AgentId::Turn || self.plan_steps == 0 {
                    return None;
                }
                (self.distinct_tools.len() < self.plan_steps).then_some(Trigger::PlanDrift)
            }
            CompanionEvent::MemoryWrite { detail, .. } => (self.contradicting_recall
                && names_decision(detail))
            .then_some(Trigger::MemoryContradicts),
            CompanionEvent::SubagentFinished { agent, .. } => {
                // A child that has finished cannot still be going nowhere.
                if let AgentId::Child(id) = agent {
                    self.child_failures.remove(id);
                }
                None
            }
            CompanionEvent::ModelCallStart { .. } | CompanionEvent::SubagentStarted { .. } => None,
        }
    }

    /// The child with the longest failing streak — the subject of a T4 interrupt.
    ///
    /// Ties break on the id so the same evidence always names the same child (a read-out that
    /// changes its subject run to run cannot be compared across trials). `None` when no child has
    /// failed at all, which is why a lead-attributed escalation has no subject.
    fn worst_child_name(&self) -> Option<&str> {
        self.child_failures
            .iter()
            .max_by(|(id_a, a), (id_b, b)| a.cmp(b).then_with(|| id_b.cmp(id_a)))
            .map(|(id, _)| id.as_str())
    }
}

impl std::fmt::Debug for SteerDesk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (advises, steers, interrupts, suppressed) = self.counts();
        f.debug_struct("SteerDesk")
            .field("advises", &advises)
            .field("steers", &steers)
            .field("interrupts", &interrupts)
            .field("suppressed", &suppressed)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A lead tool call with no input.
    ///
    /// Most arms only care that a call happened; an absent input reduces to an empty identity, so
    /// those arms keep the name-level behaviour they were written against.
    fn call(call_id: &str, name: &str) -> CompanionEvent {
        call_with(call_id, name, serde_json::Value::Null)
    }

    /// A lead tool call carrying `input`, which is what T2's identity is read from.
    fn call_with(call_id: &str, name: &str, input: serde_json::Value) -> CompanionEvent {
        CompanionEvent::ToolCall {
            agent: AgentId::turn(),
            call_id: call_id.to_string(),
            name: name.to_string(),
            input,
        }
    }

    /// The input a read tool carries: the path, which is what makes a re-read a re-read.
    fn path(p: &str) -> serde_json::Value {
        serde_json::json!({ "file_path": p })
    }

    /// The result answering `call_id`; `is_error` is the only fact T1 reads.
    fn result(call_id: &str, is_error: bool) -> CompanionEvent {
        CompanionEvent::ToolResult {
            agent: AgentId::turn(),
            call_id: call_id.to_string(),
            is_error,
        }
    }

    fn settled() -> CompanionEvent {
        CompanionEvent::Settled {
            agent: AgentId::turn(),
            ok: true,
        }
    }

    fn write(detail: &str) -> CompanionEvent {
        CompanionEvent::MemoryWrite {
            agent: AgentId::turn(),
            seam: "sage.remember",
            detail: detail.to_string(),
        }
    }

    /// A child's tool call on `child`.
    fn child_call(child: &str, call_id: &str, name: &str) -> CompanionEvent {
        CompanionEvent::ToolCall {
            agent: AgentId::child(child),
            call_id: call_id.to_string(),
            name: name.to_string(),
            input: serde_json::Value::Null,
        }
    }

    /// The result answering a child's `call_id`.
    fn child_result(child: &str, call_id: &str, is_error: bool) -> CompanionEvent {
        CompanionEvent::ToolResult {
            agent: AgentId::child(child),
            call_id: call_id.to_string(),
            is_error,
        }
    }

    /// Fail `child` `n` times in a row, returning the first trigger that fired.
    fn fail_child(desk: &SteerDesk, child: &str, n: u32) -> Option<(Trigger, Action)> {
        // The FIRST firing, not the last (#921). A child's streak is carried across a turn reset on
        // purpose, so a turn that begins with the streak already at 2 fires T4 on its very first new
        // failure, and the two after that are the same trigger again — rule 1 suppresses them.
        // Reading the last observe therefore reported `None` for a turn that had fired perfectly
        // well, and the reset row read as inert.
        let mut fired = None;
        for i in 0..n {
            let id = format!("{child}-{i}");
            desk.observe(&child_call(child, &id, "Bash"));
            if let Some(hit) = desk.observe(&child_result(child, &id, true)) {
                fired = fired.or(Some(hit));
            }
        }
        fired
    }

    /// Drive T1 to its firing as the turn's steer, leaving the steer slot spent.
    ///
    /// A *different* tool sits between the two `Bash` failures on purpose: otherwise the second
    /// `Bash` call would trip T2's repeat arm first, take the steer slot, and leave T1 downgraded.
    fn fire_repeated_failure(desk: &SteerDesk) {
        desk.observe(&call("a1", "Bash"));
        desk.observe(&result("a1", true));
        desk.observe(&call("a2", "Read"));
        desk.observe(&result("a2", true));
        desk.observe(&call("a3", "Bash"));
        let fired = desk.observe(&result("a3", true));
        assert_eq!(
            fired,
            Some((Trigger::RepeatedFailure, Action::Steer)),
            "the harness for the other tests needs T1 to fire as a steer"
        );
    }

    /// The `EscalatedPastTheFence` script, replayed through the desk with NO subprocess.
    ///
    /// Same five calls and five failing results as the integration arm, and the same assembly
    /// discipline: an interrupt is taken at the seam before a following tool call and COMMITTED
    /// when that call really runs; only a take with no successor is rolled back at the answer.
    ///
    /// This exists because that arm is a race on the real loop and passed in isolation while the
    /// full suite failed it — the evidence has to be reproducible without the timing.
    #[test]
    fn replayed_s4_past_fence_script_escalates_once_and_keeps_it() {
        let always_fail = serde_json::json!({ "command": "test -f /nonexistent/f || exit 1" });
        let missing = serde_json::json!({ "file_path": "/nonexistent-711/f" });
        let desk = SteerDesk::new();
        desk.arm_interrupt(true);

        let mut trace: Vec<(String, Option<(Trigger, Action)>)> = Vec::new();
        let steps = [
            ("b0", "Bash", &always_fail),
            ("r1", "Read", &missing),
            ("b2", "Bash", &always_fail),
            ("r3", "Read", &missing),
            ("b4", "Bash", &always_fail),
        ];
        for (id, name, input) in steps {
            // The assembly seam: is an interrupt waiting to ride THIS request?
            if desk.take_interrupt().is_some() {
                desk.commit_interrupt();
            }
            trace.push((
                format!("{id} call"),
                desk.observe(&call_with(id, name, input.clone())),
            ));
            trace.push((format!("{id} result"), desk.observe(&result(id, true))));
        }
        // The answer came back with no tool call, so any take is unproven.
        desk.roll_back_interrupt();

        // T1 steers on the second Bash failure; the repeat on r3 escalates that spent steer to an
        // interrupt. The interrupt rides the b4 request, which runs, so it survives the answer.
        assert_eq!(
            trace[5].1,
            Some((Trigger::RepeatedFailure, Action::Steer)),
            "the first steer must be T1's on the second Bash failure.\ntrace:\n{trace:#?}"
        );
        assert_eq!(
            trace[7].1,
            Some((Trigger::LoopNoProgress, Action::Interrupt)),
            "the ignored steer must escalate to an interrupt on the repeated Read.\ntrace:\n{trace:#?}"
        );
        assert_eq!(
            desk.counts(),
            (0, 1, 1, 1),
            "(advises, steers, interrupts, suppressed): one steer, one interrupt kept, one stale \
             firing. Zero interrupts means the escalation landed on the turn's LAST event, where \
             the answer fence retracts it.\ntrace:\n{trace:#?}"
        );
    }

    /// The contract the two other workers code against: stable ids, and the action mapping.
    #[test]
    fn trigger_ids_and_actions_are_fixed() {
        assert_eq!(Trigger::RepeatedFailure.as_str(), "T1");
        assert_eq!(Trigger::LoopNoProgress.as_str(), "T2");
        assert_eq!(Trigger::PlanDrift.as_str(), "T3");
        assert_eq!(Trigger::MemoryContradicts.as_str(), "T5");
        assert_eq!(Trigger::SubagentGoingNowhere.as_str(), "T4");
        assert_eq!(Trigger::RepeatedFailure.action(), Action::Steer);
        assert_eq!(Trigger::LoopNoProgress.action(), Action::Steer);
        assert_eq!(Trigger::PlanDrift.action(), Action::Advise);
        assert_eq!(Trigger::MemoryContradicts.action(), Action::Advise);
        assert_eq!(Trigger::SubagentGoingNowhere.action(), Action::Interrupt);
        for t in [
            Trigger::RepeatedFailure,
            Trigger::LoopNoProgress,
            Trigger::PlanDrift,
            Trigger::SubagentGoingNowhere,
            Trigger::MemoryContradicts,
        ] {
            // Every note is itself usable as the row text: imperative and marked as harness words.
            assert!(
                t.note().starts_with("[companion] "),
                "{t:?} note is unmarked"
            );
        }
    }

    /// Rule 1: a trigger fires once. Later evidence is suppressed and counted, not silent.
    #[test]
    fn a_trigger_fires_once_and_later_evidence_is_suppressed() {
        let desk = SteerDesk::new();
        fire_repeated_failure(&desk);

        // T2 fires on a second adjacent `Grep` — as an advise, because T1 took the steer slot.
        desk.observe(&call("b1", "Grep"));
        assert_eq!(
            desk.observe(&call("b2", "Grep")),
            Some((Trigger::LoopNoProgress, Action::Advise))
        );
        // A third `Grep` is T2's second firing: suppressed.
        assert_eq!(desk.observe(&call("b3", "Grep")), None);

        // And a third `Bash` failure is T1's second firing: suppressed too. The `Glob` call in
        // between breaks T2's signature chain without being a second `Bash` for T1, so each
        // suppression below is the arm it claims to be rather than the other one's.
        desk.observe(&call("b4", "Glob"));
        desk.observe(&result("b4", true));
        desk.observe(&call("b5", "Bash"));
        assert_eq!(desk.observe(&result("b5", true)), None);

        let (advises, steers, interrupts, suppressed) = desk.counts();
        assert_eq!((advises, steers, interrupts), (1, 1, 0));
        assert_eq!(
            suppressed, 2,
            "each second firing of a spent trigger must show up in the tally"
        );
        assert_eq!(
            desk.drain_notes().len(),
            2,
            "one note per firing, none for the suppressed evidence"
        );
    }

    /// Rule 2: the second steer of a turn is downgraded to an advise, never dropped.
    #[test]
    fn a_second_steer_is_downgraded_to_an_advise() {
        let desk = SteerDesk::new();
        fire_repeated_failure(&desk);
        // A `Grep` repeat is a steer trigger, but the slot is spent.
        desk.observe(&call("b1", "Grep"));
        let fired = desk.observe(&call("b2", "Grep"));
        assert_eq!(
            fired,
            Some((Trigger::LoopNoProgress, Action::Advise)),
            "a steer trigger with the slot spent is downgraded, not dropped"
        );
        let (advises, steers, interrupts, suppressed) = desk.counts();
        assert_eq!((advises, steers, interrupts, suppressed), (1, 1, 0, 0));
        assert_eq!(
            desk.take_directive().as_deref(),
            Some(Trigger::RepeatedFailure.note()),
            "the directive stays the first steer's"
        );
        assert_eq!(desk.drain_notes().len(), 2, "both firings left a note");
    }

    /// Rule 3: one firing, one action — never two for the same firing.
    #[test]
    fn each_firing_yields_exactly_one_action() {
        let desk = SteerDesk::new();
        // A four-step plan against three distinct tools, so the settle undershoots it.
        desk.set_plan_steps(4);
        desk.note_recall("recall:deploy", true);

        // One advance assertion per arm: each observe returns at most one (trigger, action).
        // `Read` sits between the `Bash` failures so T2's repeat arm cannot take T1's slot.
        desk.observe(&call("a1", "Bash"));
        desk.observe(&result("a1", true));
        desk.observe(&call("a2", "Read"));
        desk.observe(&result("a2", true));
        desk.observe(&call("a3", "Bash"));
        assert_eq!(
            desk.observe(&result("a3", true)),
            Some((Trigger::RepeatedFailure, Action::Steer))
        );
        desk.observe(&call("b1", "Grep"));
        assert_eq!(
            desk.observe(&call("b2", "Grep")),
            Some((Trigger::LoopNoProgress, Action::Advise))
        );
        assert_eq!(
            desk.observe(&write("decision=use-the-gate")),
            Some((Trigger::MemoryContradicts, Action::Advise))
        );
        assert_eq!(
            desk.observe(&settled()),
            Some((Trigger::PlanDrift, Action::Advise))
        );

        let (advises, steers, interrupts, suppressed) = desk.counts();
        assert_eq!((advises, steers, interrupts, suppressed), (3, 1, 0, 0));
        assert_eq!(desk.drain_notes().len(), 4);
        assert_eq!(
            desk.counts(),
            (3, 1, 0, 0),
            "the tally is unchanged by draining"
        );
    }

    /// T1: the second error of the SAME tool fires; the first does not, and a different tool does
    /// not continue the count.
    #[test]
    fn repeated_failure_needs_the_same_tool_twice() {
        let desk = SteerDesk::new();
        desk.observe(&call("a1", "Bash"));
        assert_eq!(
            desk.observe(&result("a1", true)),
            None,
            "one failure is not a repetition"
        );
        desk.observe(&call("a2", "Grep"));
        assert_eq!(
            desk.observe(&result("a2", true)),
            None,
            "a second failure of a DIFFERENT tool is not a repetition"
        );
        desk.observe(&call("a3", "Bash"));
        assert_eq!(
            desk.observe(&result("a3", true)),
            Some((Trigger::RepeatedFailure, Action::Steer))
        );
    }

    /// T2: a repeat needs no successful result in between — a success is progress and resets it,
    /// but a *failed* result is not progress and does not.
    #[test]
    fn a_loop_needs_two_calls_with_no_success_between() {
        // No result at all in between: the second identical call is the loop.
        let bare = SteerDesk::new();
        bare.observe(&call("a1", "Bash"));
        assert_eq!(
            bare.observe(&call("a2", "Bash")),
            Some((Trigger::LoopNoProgress, Action::Steer))
        );

        // A successful result in between is progress, so the identical call after it is not a loop.
        let progressed = SteerDesk::new();
        progressed.observe(&call("a1", "Bash"));
        progressed.observe(&result("a1", false));
        assert_eq!(
            progressed.observe(&call("a2", "Bash")),
            None,
            "a success in between means the repeat is not a loop"
        );
        // The success cleared the signature, so `a2` is the new baseline and `a3` repeats it.
        assert_eq!(
            progressed.observe(&call("a3", "Bash")),
            Some((Trigger::LoopNoProgress, Action::Steer)),
            "with no success since a2 this pair is a loop"
        );

        // An ERROR result is not progress: it must not clear the repeat.
        let failing = SteerDesk::new();
        failing.observe(&call("a1", "Bash"));
        failing.observe(&result("a1", true));
        assert_eq!(
            failing.observe(&call("a2", "Bash")),
            Some((Trigger::LoopNoProgress, Action::Steer)),
            "a failed result is not progress, so it does not reset the loop"
        );
    }

    /// T2 with a real input: a call's identity now carries what it was called ON (#711 T2).
    ///
    /// The old signature hashed the tool name alone, so both halves of this test were impossible:
    /// two `Read`s of DIFFERENT files looked like one repeated call, and a re-read of a file that
    /// had just been rewritten looked like a loop rather than the one necessary read it is.
    #[test]
    fn a_loop_is_the_same_call_not_the_same_tool() {
        let read = |path: &str| serde_json::json!({ "file_path": path });

        // Two reads of two different files are not a repeat.
        let desk = SteerDesk::new();
        desk.observe(&call_with("a1", "Read", read("/a.rs")));
        assert_eq!(
            desk.observe(&call_with("a2", "Read", read("/b.rs"))),
            None,
            "the tool name matching is not enough — the path has to match too"
        );
        // The same path again IS the loop.
        assert_eq!(
            desk.observe(&call_with("a3", "Read", read("/b.rs"))),
            Some((Trigger::LoopNoProgress, Action::Steer)),
            "the same path read twice is the repeat T2 exists for"
        );
    }

    /// A re-read is waste only while nothing has written the path in between.
    ///
    /// This is the "no intervening change" rule: after an `Edit`, reading the file back is the
    /// necessary confirmation, so firing here would steer the model off a read it needs.
    #[test]
    fn a_re_read_after_a_write_is_not_waste() {
        let read = |path: &str| serde_json::json!({ "file_path": path });
        let desk = SteerDesk::new();
        desk.observe(&call_with("a1", "Read", read("/a.rs")));
        // Read back with nothing written: waste, so the turn's steer is spent on it.
        assert_eq!(
            desk.observe(&call_with("a2", "Read", read("/a.rs"))),
            Some((Trigger::LoopNoProgress, Action::Steer))
        );
        // Write the path, then read it again. T2 already fired once this turn, so this compares
        // the ARM rather than the action: it must NOT fire again (a firing would be Suppressed).
        desk.observe(&call_with("a3", "Edit", read("/a.rs")));
        assert_eq!(
            desk.observe(&call_with("a4", "Read", read("/a.rs"))),
            None,
            "after an intervening write the re-read is a necessary read, not a loop"
        );
    }

    /// A shell redirect is a write, so the command it targets is no longer a bare repeat.
    ///
    /// `Bash` has no path field — the path has to be read out of the command itself, which is what
    /// makes this the arm the Bash half of the identity can go wrong on.
    #[test]
    fn a_command_rewriting_a_file_makes_its_re_read_not_waste() {
        let desk = SteerDesk::new();
        desk.observe(&call_with(
            "a1",
            "Bash",
            serde_json::json!({ "command": "wc -l src/lib.rs" }),
        ));
        desk.observe(&call_with(
            "a2",
            "Bash",
            serde_json::json!({ "command": "sed -i s/a/b/ src/lib.rs" }),
        ));
        assert_eq!(
            desk.observe(&call_with(
                "a3",
                "Bash",
                serde_json::json!({ "command": "wc -l src/lib.rs" }),
            )),
            None,
            "the sed -i rewrote the file between the two identical wc calls"
        );
    }

    #[test]
    fn plan_drift_fires_only_when_the_settle_undershoots_the_plan() {
        let desk = SteerDesk::new();
        desk.observe(&call("a1", "Bash"));
        assert_eq!(
            desk.observe(&settled()),
            None,
            "with no plan steps supplied a turn cannot drift"
        );

        desk.set_plan_steps(3);
        // One distinct tool against a three-step plan: drift.
        assert_eq!(
            desk.observe(&settled()),
            Some((Trigger::PlanDrift, Action::Advise))
        );

        // A second turn-shaped desk that meets the plan does not drift.
        let met = SteerDesk::new();
        met.set_plan_steps(3);
        for (id, name) in [("a1", "Bash"), ("a2", "Grep"), ("a3", "Read")] {
            met.observe(&call(id, name));
        }
        assert_eq!(
            met.observe(&settled()),
            None,
            "three distinct tools meet a three-step plan"
        );

        // A child settling does not end the lead's comparison.
        let child = SteerDesk::new();
        child.set_plan_steps(3);
        child.observe(&call("a1", "Bash"));
        let child_settle = CompanionEvent::Settled {
            agent: AgentId::child("sub-1"),
            ok: true,
        };
        assert_eq!(
            child.observe(&child_settle),
            None,
            "only the lead's settle is a plan result"
        );
    }

    /// T5: needs BOTH a contradicting recall and a decision-naming write, in that order.
    #[test]
    fn memory_contradiction_needs_a_contradicting_recall_then_a_decision_write() {
        let desk = SteerDesk::new();
        assert_eq!(
            desk.observe(&write("decision=postgres")),
            None,
            "a write with no recall admitted has nothing to contradict"
        );

        desk.note_recall("recall:deploy", false);
        assert_eq!(
            desk.observe(&write("decision=postgres")),
            None,
            "a recall the seam did not call contradictory does not arm T5"
        );

        desk.note_recall("recall:queue", true);
        assert_eq!(
            desk.observe(&write("committed")),
            None,
            "a write that names no decision is not worth T5's firing"
        );
        assert_eq!(
            desk.observe(&write("decision=use-the-gate")),
            Some((Trigger::MemoryContradicts, Action::Advise))
        );
        assert!(
            desk.drain_notes()[0].contains("recall:queue"),
            "the note names the recall it is arguing with"
        );
    }

    /// §7: an inert desk reads as zero — in the counts and in the line.
    #[test]
    fn an_inert_desk_reports_zero_rather_than_nothing() {
        let desk = SteerDesk::new();
        assert_eq!(desk.counts(), (0, 0, 0, 0));
        assert_eq!(
            desk.line(),
            "jack-companion-steer: advises=0 steers=0 interrupts=0 suppressed=0 reread_steers=0 \
             repeat_steers=0"
        );
        assert!(desk.drain_notes().is_empty());
        assert_eq!(desk.take_directive(), None);
    }

    /// §3's bound, as a test: an interrupt NEVER ends the lead's turn, and the lead keeps its row.
    ///
    /// The bound is structural — an interrupt only reaches `TaskRegistry::cancel`, never the lead's
    /// own `CancelToken` — so what is asserted here is the desk half of it: a lead-attributed
    /// interrupt still queues its note and directive (nothing is swallowed), and a child-attributed
    /// one names the child so the loop can cancel it.
    #[test]
    fn an_interrupt_never_withholds_the_lead_row() {
        let desk = SteerDesk::new();
        desk.arm_interrupt(true);
        // T1 fires as the steer, then the model is handed it and ignores it.
        fire_repeated_failure(&desk);
        let ignored = desk.drain_notes();
        assert_eq!(ignored.len(), 1, "the steer leaves its row");
        assert!(desk.take_directive().is_some(), "and rides the request");

        // The same failure comes back: escalation, and it is an INTERRUPT this time.
        desk.observe(&call("a4", "Glob"));
        desk.observe(&result("a4", true));
        desk.observe(&call("a5", "Bash"));
        let fired = desk.observe(&result("a5", true));
        assert_eq!(
            fired,
            Some((Trigger::LoopNoProgress, Action::Interrupt)),
            "an ignored steer escalates to an interrupt"
        );

        // The lead is the subject, so nothing is cancellable — the interrupt degrades to its text
        // and the text is still delivered. Nothing of the answer's context is lost.
        let (target, note) = desk.take_interrupt().expect("the interrupt is queued");
        assert_eq!(target, InterruptTarget::Turn);
        assert!(
            note.contains("not followed"),
            "the escalation says why it is louder: {note}"
        );
        assert_eq!(
            desk.drain_notes().len(),
            1,
            "a Turn-targeted interrupt delivers its note, exactly once"
        );
        assert_eq!(desk.counts().2, 1, "and it is counted as an interrupt");
    }

    /// A child interrupt names the child and does NOT double-deliver its note (the applier pushes
    /// the same text beside the cancel).
    #[test]
    fn a_child_interrupt_names_the_child_and_delivers_its_note_once() {
        let desk = SteerDesk::new();
        desk.arm_interrupt(true);
        assert_eq!(
            fail_child(&desk, "sub-1", 3),
            Some((Trigger::SubagentGoingNowhere, Action::Interrupt)),
            "three failures with no success fire T4"
        );
        let (target, note) = desk.take_interrupt().expect("queued");
        assert_eq!(target, InterruptTarget::Child("sub-1".to_string()));
        assert!(note.contains("sub-1"), "the note names the child: {note}");
        assert!(
            desk.drain_notes().is_empty(),
            "the applier carries a Child note, so the desk must not queue it as well"
        );
        assert_eq!(desk.take_interrupt(), None, "and it is drained once");
    }

    /// T4 needs a CHILD, a streak of three, and a success anywhere restarts it.
    #[test]
    fn a_child_going_nowhere_needs_three_failures_and_a_success_restarts_it() {
        let desk = SteerDesk::new();
        desk.arm_interrupt(true);
        assert_eq!(
            fail_child(&desk, "sub-1", 2),
            None,
            "two failures are normal work"
        );

        // A success resets the streak, so a third failure is no longer a third in a row.
        desk.observe(&child_call("sub-1", "ok", "Bash"));
        desk.observe(&child_result("sub-1", "ok", false));
        assert_eq!(fail_child(&desk, "sub-1", 2), None, "the streak restarted");

        // The LEAD's own failures are T1's, not T4's: three lead failures must not fire T4.
        let lead = SteerDesk::new();
        lead.arm_interrupt(true);
        for (i, name) in ["Bash", "Glob", "Grep"].iter().enumerate() {
            let id = format!("l{i}");
            lead.observe(&call(&id, name));
            lead.observe(&result(&id, true));
        }
        assert_eq!(lead.counts().2, 0, "no interrupt for a lead-only thrash");
    }

    /// The switch: off is the exact S3 behaviour — T4 still fires, but as the steer it degraded to;
    /// an ignored steer is merely suppressed. On, both escalate.
    /// A child repeating its own call must not take the turn's one steer — that is T4's evidence.
    ///
    /// T2 counted children, so a child repeating `Bash` fired LoopNoProgress as the turn's steer;
    /// T4 then reached the same desk with the slot already spent and could only ever advise. The
    /// repeat is real and would escalate loudly on the lead, which is the point of keeping T2 —
    /// so this asserts the slot survives it rather than that repeats go unjudged.
    #[test]
    fn a_child_repeating_its_own_call_does_not_spend_the_turn_steer() {
        let desk = SteerDesk::new();
        for i in 0..2 {
            let id = format!("sub-1-{i}");
            desk.observe(&child_call("sub-1", &id, "Bash"));
            assert_eq!(
                desk.observe(&child_result("sub-1", &id, true)),
                None,
                "call {i} is T4's streak, not T2's repeat"
            );
        }
        // The third failure is T4 and still reaches its trigger — unarmed, a steer.
        let id = "sub-1-2";
        desk.observe(&child_call("sub-1", id, "Bash"));
        assert_eq!(
            desk.observe(&child_result("sub-1", id, true)),
            Some((Trigger::SubagentGoingNowhere, Action::Steer)),
            "T4 still fires on the third failure"
        );
        // And a further child failure is T4's, never a downgraded T1 advise.
        let id = "sub-1-3";
        desk.observe(&child_call("sub-1", id, "Bash"));
        assert_eq!(
            desk.observe(&child_result("sub-1", id, true)),
            None,
            "past the threshold a child failure is still nothing"
        );
    }

    #[test]
    fn the_interrupt_switch_off_degrades_to_the_s3_behaviour() {
        // One desk per half: the T4 half legitimately spends the turn's one steer, so reusing the
        // desk would leave the escalation half unable to steer for reasons unrelated to the switch.
        let off = SteerDesk::new();
        assert!(!off.interrupt_armed(), "off is the default");
        assert_eq!(
            fail_child(&off, "sub-1", 3),
            Some((Trigger::SubagentGoingNowhere, Action::Steer)),
            "unarmed, T4 is a steer"
        );
        assert_eq!(
            off.take_interrupt(),
            None,
            "and nothing is queued for a cancel"
        );

        let s3 = SteerDesk::new();
        fire_repeated_failure(&s3);
        s3.take_directive();
        s3.observe(&call("a4", "Glob"));
        s3.observe(&result("a4", true));
        s3.observe(&call("a5", "Bash"));
        let fired = s3.observe(&result("a5", true));
        assert_eq!(
            fired, None,
            "unarmed, an ignored steer is suppressed rather than escalated"
        );
        assert_eq!(s3.counts().3, 1, "and it shows in the suppressed tally");
    }

    /// The escalation is once per turn, and only a DELIVERED directive can be ignored.
    #[test]
    fn the_escalation_is_once_per_turn_and_needs_a_delivered_directive() {
        // A steer spent but never SENT was not ignored, so nothing escalates. Queuing alone now
        // counts as delivery (it is how a race with the model is closed), so "never sent" is stated
        // explicitly rather than implied by the absence of a take.
        let undelivered = SteerDesk::new();
        undelivered.arm_interrupt(true);
        fire_repeated_failure(&undelivered);
        undelivered.set_delivered(false);
        undelivered.observe(&call("a4", "Glob"));
        undelivered.observe(&result("a4", true));
        undelivered.observe(&call("a5", "Bash"));
        assert_eq!(
            undelivered.observe(&result("a5", true)),
            None,
            "a never-delivered steer cannot be an ignored one"
        );

        // Delivered and ignored escalates; the one interrupt a turn is then spent.
        let once = SteerDesk::new();
        once.arm_interrupt(true);
        fire_repeated_failure(&once);
        once.take_directive();
        once.observe(&call("a4", "Glob"));
        once.observe(&result("a4", true));
        once.observe(&call("a5", "Bash"));
        assert_eq!(
            once.observe(&result("a5", true)),
            Some((Trigger::LoopNoProgress, Action::Interrupt))
        );
        // Another ignored steer cannot spend a second interrupt.
        once.take_directive();
        once.observe(&call("a6", "Read"));
        once.observe(&result("a6", true));
        once.observe(&call("a7", "Bash"));
        assert_eq!(
            once.observe(&result("a7", true)),
            None,
            "the turn's one interrupt is spent"
        );
        assert_eq!(once.counts().2, 1);
    }

    /// A steer queued for the next request counts as delivered there — the model may reach the
    /// repeat before any assembly has taken it (measured: one run in five), so escalation must not
    /// wait for the take.
    #[test]
    fn a_queued_steer_escalates_even_if_no_assembly_has_taken_it_yet() {
        let desk = SteerDesk::new();
        desk.arm_interrupt(true);
        fire_repeated_failure(&desk);
        // Deliberately NO `take_directive()` here.
        desk.observe(&call("a4", "Glob"));
        desk.observe(&result("a4", true));
        desk.observe(&call("a5", "Bash"));
        assert_eq!(
            desk.observe(&result("a5", true)),
            Some((Trigger::LoopNoProgress, Action::Interrupt)),
            "the steer is on the wire for this request, so ignoring it escalates"
        );
    }

    /// Delivery is a LATCH: further assemblies of the same turn must not un-deliver the steer.
    ///
    /// Found as a load-dependent red in the gate, never in a direct run. The bus is asynchronous, so
    /// the repeat that proves the steer was ignored can be judged after the request that carried it
    /// has already been assembled — and every later assembly calls [`SteerDesk::take_directive`] and
    /// gets `None`. When that assignment cleared the flag, the repeat read "never delivered" and was
    /// suppressed instead of escalated: S3's verdict for evidence that had in fact escalated.
    #[test]
    fn a_delivered_steer_stays_delivered_across_later_assemblies() {
        let desk = SteerDesk::new();
        desk.arm_interrupt(true);
        fire_repeated_failure(&desk);
        assert!(desk.take_directive().is_some(), "the steer rides a request");
        // Every later request of the turn takes nothing; none of them un-delivers it.
        assert_eq!(desk.take_directive(), None, "the slot is spent");
        assert_eq!(desk.take_directive(), None, "and stays spent");

        desk.observe(&call("a4", "Glob"));
        desk.observe(&result("a4", true));
        desk.observe(&call("a5", "Bash"));
        assert_eq!(
            desk.observe(&result("a5", true)),
            Some((Trigger::LoopNoProgress, Action::Interrupt)),
            "the ignored steer still escalates after extra assemblies got None"
        );
    }

    /// The answer fence: a firing rolled back is recounted as the suppression it was.
    ///
    /// This is the desk half of the bound. The counter is the read-out the frame and the CLI test
    /// both grade, so a rollback that only stopped the cancel and left `interrupts` at one would
    /// report an interrupt the turn never felt — exactly the lie the fence exists to stop.
    #[test]
    fn a_rolled_back_interrupt_is_recounted_as_a_suppression() {
        let desk = SteerDesk::new();
        desk.arm_interrupt(true);
        assert_eq!(
            fail_child(&desk, "sub-1", 3),
            Some((Trigger::SubagentGoingNowhere, Action::Interrupt))
        );
        assert_eq!(desk.counts().2, 1, "the firing is counted where it happens");
        desk.take_interrupt().expect("and it is taken at the seam");

        desk.roll_back_interrupt();
        assert_eq!(
            desk.counts().2,
            0,
            "the firing reached nothing, so it is not an interrupt"
        );
        assert_eq!(desk.counts().3, 1, "it is the suppression it actually was");

        // Nothing is put back either: the take stands, so the next assembly does not re-cancel.
        assert_eq!(
            desk.take_interrupt(),
            None,
            "a rolled-back interrupt is not re-taken"
        );
    }

    /// The other shape the fence must retract: a firing judged AFTER the answer's own assembly, so
    /// it is still QUEUED and was never taken.
    ///
    /// This is not the taken case in disguise. The seam for a request is built from the previous
    /// round while the escalation is judged on the last tool result, so at the answer the order can
    /// be take-then-judge; the take then finds an empty queue, and the interrupt sits in it for a
    /// turn that has already left. `interrupts` is incremented at judgement, so without this the
    /// count depends on a race — measured, 4 runs in 20.
    #[test]
    fn a_queued_interrupt_at_the_answer_is_retracted_without_a_take() {
        let desk = SteerDesk::new();
        desk.arm_interrupt(true);
        assert_eq!(
            fail_child(&desk, "sub-1", 3),
            Some((Trigger::SubagentGoingNowhere, Action::Interrupt))
        );
        // Deliberately NO take: this is the judged-after-the-seam order.
        assert_eq!(desk.counts().2, 1, "the firing is counted where it happens");

        desk.roll_back_interrupt();
        assert_eq!(
            desk.counts().2,
            0,
            "nothing followed it, so it is not an interrupt"
        );
        assert_eq!(desk.counts().3, 1, "it is the suppression it actually was");
        assert_eq!(
            desk.take_interrupt(),
            None,
            "and the queue is cleared, so a later assembly cannot apply it"
        );
    }

    /// The rollback is a no-op when nothing fired, so it can be called on every answer.
    #[test]
    fn a_rollback_with_no_firing_is_free() {
        let desk = SteerDesk::new();
        desk.roll_back_interrupt();
        assert_eq!(
            desk.counts(),
            (0, 0, 0, 0),
            "an unfired turn keeps four zeros"
        );
    }

    /// The arm survives a turn reset — otherwise S4 would be armed once and inert after that.
    #[test]
    fn a_turn_reset_keeps_the_arm_but_clears_the_latches() {
        let desk = SteerDesk::new();
        desk.arm_interrupt(true);
        fail_child(&desk, "sub-1", 3);
        desk.take_interrupt();
        desk.reset_turn();
        assert!(desk.interrupt_armed(), "the arm is not turn state");
        assert_eq!(
            fail_child(&desk, "sub-1", 3),
            Some((Trigger::SubagentGoingNowhere, Action::Interrupt)),
            "and the new turn can fire again"
        );
    }

    /// The line keeps the counts after a run, so a trial's read-out can tell the three apart.
    ///
    /// Every call here carries an INPUT, because that is what the T2 split reads: an input-less
    /// call takes the name-level arm, which has no kind to classify and so moves neither split.
    #[test]
    fn the_line_carries_the_live_counts() {
        let desk = SteerDesk::new();
        desk.observe(&call_with("b1", "Read", path("a.txt")));
        desk.observe(&result("b1", false));
        // The same path again with nothing written: a re-read, T2's steer, and the split's first
        // half. It is recorded on the line because a read-out nobody prints is not a read-out.
        desk.observe(&call_with("b2", "Read", path("a.txt")));
        desk.observe(&call_with("b3", "Read", path("a.txt")));
        assert_eq!(
            desk.line(),
            "jack-companion-steer: advises=0 steers=1 interrupts=0 suppressed=1 reread_steers=1 \
             repeat_steers=0"
        );
    }

    /// `settle` waits for an enqueued event to be judged, so the loop cannot act on a desk that
    /// has not caught up — the plain `take` of a still-in-flight escalation is the shape it fixes.
    #[test]
    fn settle_waits_for_an_enqueued_event_to_be_judged() {
        // Counters first, on a bare desk: `note_enqueued` is the bus's stand-in and `observe` is
        // the only thing that counts a judgement, so one note must leave exactly one owing.
        let desk = SteerDesk::new();
        desk.note_enqueued();
        assert_eq!(desk.seen.load(Ordering::Acquire), 1, "the note is owed");
        assert_eq!(
            desk.judged.load(Ordering::Acquire),
            0,
            "and nothing has judged it"
        );

        // Nobody else is running, so `settle` times out and GIVES UP rather than hanging on a desk
        // it alone feeds — the same rule that keeps `CompanionBus::lines` from wedging a caller.
        // This is why the assertion below is the point: the wait is bounded, not a spin.
        desk.settle();
        assert_eq!(
            desk.judged.load(Ordering::Acquire),
            0,
            "settle waits, it does not judge on the caller's behalf"
        );

        // Judged: the wait is now satisfied and returns on the first comparison.
        desk.observe(&settled());
        desk.settle();
        assert_eq!(desk.judged.load(Ordering::Acquire), 1, "the debt is paid");

        // The real pairing the fence needs: an escalation judged between the note and the take is
        // visible to the take, instead of reading as nothing queued.
        let desk = SteerDesk::new();
        desk.arm_interrupt(true);
        fire_repeated_failure(&desk);
        desk.take_directive();
        desk.settle();
        assert_eq!(
            desk.take_interrupt(),
            None,
            "nothing is queued yet, so an unnoted event owes nothing"
        );

        desk.note_enqueued();
        desk.observe(&call("a4", "Glob"));
        desk.observe(&result("a4", true));
        desk.observe(&call("a5", "Bash"));
        desk.note_enqueued();
        desk.observe(&result("a5", true));
        desk.settle();
        assert!(
            desk.take_interrupt().is_some(),
            "the escalation the turn recorded must be visible once the desk has judged it"
        );
    }

    /// #711 T2: a steer spent on a RE-READ and one spent on an identical repeat land in different
    /// counters, so the two shapes the call identity exists to tell apart are not summed away.
    ///
    /// `Read` of one path twice with nothing written is a re-read; `Bash` of the same command twice
    /// is a repeat. Both are T2, and only the counter they land in separates them.
    #[test]
    fn a_reread_and_a_repeat_are_counted_apart() {
        let reread_desk = SteerDesk::new();
        reread_desk.observe(&call_with("r1", "Read", path("a.txt")));
        reread_desk.observe(&result("r1", false));
        assert_eq!(
            reread_desk.observe(&call_with("r2", "Read", path("a.txt"))),
            Some((Trigger::LoopNoProgress, Action::Steer))
        );
        assert_eq!(
            reread_desk.waste_counts(),
            (1, 0),
            "a re-read is not a repeat"
        );

        let repeat_desk = SteerDesk::new();
        let cmd = serde_json::json!({ "command": "cargo test -p jack-core" });
        repeat_desk.observe(&call_with("s1", "Bash", cmd.clone()));
        // An ERROR, not a success: a success bumps the progress epoch and `repeat_of` will not
        // match an identity seen before it. One failure is also short of T1's second, so the
        // repeat is still T2's to claim rather than deferred to the louder trigger.
        repeat_desk.observe(&result("s1", true));
        assert_eq!(
            repeat_desk.observe(&call_with("s2", "Bash", cmd)),
            Some((Trigger::LoopNoProgress, Action::Steer))
        );
        assert_eq!(
            repeat_desk.waste_counts(),
            (0, 1),
            "a repeat is not a re-read"
        );
    }

    /// The split never exceeds the steers it is a split OF, and an escalated steer is not in it.
    ///
    /// An escalated T1 becomes T2 by name but its evidence arrives on a RESULT, which carries no
    /// identity, so there is no kind to attribute — it must not be guessed into one.
    #[test]
    fn the_split_never_outruns_the_steers() {
        let desk = SteerDesk::new();
        desk.arm_interrupt(true);
        fire_repeated_failure(&desk);
        desk.take_directive();
        // The same failure comes back: T1 latching, the steer already delivered, so it ESCALATES.
        desk.observe(&call("a4", "Glob"));
        desk.observe(&result("a4", true));
        desk.observe(&call("a5", "Bash"));
        assert_eq!(
            desk.observe(&result("a5", true)),
            Some((Trigger::LoopNoProgress, Action::Interrupt))
        );
        let (advises, steers, _interrupts, _suppressed) = desk.counts();
        let (reread, repeat) = desk.waste_counts();
        assert_eq!(
            reread + repeat,
            0,
            "an escalation carries no identity, so neither kind is claimed for it"
        );
        assert_eq!((advises, steers), (0, 1));
    }

    /// #724: the reported interleaving, forced by ORDER rather than raced.
    ///
    /// main 12089 failed t1 with `steers=1` and 0 steer rows on the wire. The arithmetic is not at
    /// fault: the loop assembles a request on its own thread while the bus consumer thread is still
    /// judging the `ToolResult` that fires the steer, so the assembly finds an empty directive and
    /// emits no row, and the consumer then counts a steer queued too late to ride. The reply comes
    /// back, the turn ends, and the count and the injection disagree. Nothing there is a clock: it
    /// is which thread got there first, which is why CI saw it once and the retry was cancelled.
    ///
    /// Both halves are stated below, in the one order that reproduces it, with no thread and no
    /// sleep: the assembly runs against an unjudged desk and finds nothing (the lost row), and the
    /// consumer then judges the same events and counts the steer. The fence is `settle`, and after
    /// it the rows a seam can emit equal the steers the tally reports.
    #[test]
    fn an_assembly_made_before_the_judgement_loses_the_row_until_the_desk_settles() {
        // The T1 script exactly as the loop hands it to the bus, and in the same way: the bus
        // bumps `seen` BEFORE it sends, so every event is in flight and none is judged yet.
        let script = [
            call("a1", "Bash"),
            result("a1", true),
            call("a2", "Read"),
            result("a2", true),
            call("a3", "Bash"),
            result("a3", true),
        ];
        let desk = SteerDesk::new();
        // One `note_enqueued` per scripted event: the bus does exactly this before each send, so
        // `seen` counts all six and `judged` is still zero.
        for _ in &script {
            desk.note_enqueued();
        }

        // THE BUG, in one line: the assembly runs here, before any judgement, so there is no
        // directive to take and it appends no row. An unfenced seam never comes back to take again,
        // which is why this row is lost rather than delayed.
        assert_eq!(
            desk.take_directive(),
            None,
            "no steer can be taken before the event that decides it has been judged — an assembly \
             at this point emits no row, which is the reported 0-rows half"
        );

        // The consumer catches up. NOW the steer exists, and it is counted: the `steers=1` half.
        // Counted against a take that already happened, so it rides nothing — the disagreement.
        for event in &script {
            desk.observe(event);
        }
        let (advises, steers, _interrupts, _suppressed) = desk.counts();
        assert_eq!(
            (advises, steers),
            (0, 1),
            "the scripted repeat must resolve to exactly one steer, or this arm proves nothing"
        );

        // THE FENCE, as the seam now uses it: wait for the judgement this assembly caused, then
        // take. `settle` returns only once every event handed to the bus has been judged, so the
        // directive that the unfenced take above missed is available here.
        desk.settle();
        let rows = usize::from(desk.take_directive().is_some());
        assert_eq!(
            rows, steers as usize,
            "#724: the steer count and the number of steer rows must agree on every interleaving"
        );
    }
}
