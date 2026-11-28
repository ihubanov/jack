//! #711 S3: the companion's **trigger evaluator** and the two actions it may take on a turn.
//!
//! ## What this is
//!
//! S1 ([`crate::companion`]) records every observed fact and acts on nothing. This is the first
//! stage that *acts*, and it acts only two ways: an **advise** (a note left for the context) and a
//! **steer** (one directive on the model's next call). Interrupt is S4's, so nothing here can stop
//! anything.
//!
//! The trigger list is **closed** and taken from the design page §3: T1 repeated failure, T2 a loop
//! with no progress, T3 plan drift, T5 a contradicting memory. T4 (a sub-agent going nowhere) is
//! S4's, because its repair is the interrupt. A trigger not on that list is a design change, not a
//! tuning choice, so the evaluator adds nothing of its own.
//!
//! ## The bound: the answer is never touched
//!
//! The operator's rule (§3) is absolute — a companion that can interrupt the answer to the user is
//! a companion that can suppress it. So this module only ever *adds*: a note is an extra meta row,
//! a directive rides the next model request. Nothing here rewrites, truncates or withholds an
//! assistant message, and no tool result is re-classified. An observation stays *evidence*, never a
//! verdict.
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
use std::sync::{Arc, Mutex};

use crate::companion::{AgentId, CompanionEvent};
use crate::mutex::MutexExt;

/// The four triggers S3 acts on (design page §3; T4 is S4's).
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
            Self::MemoryContradicts => "T5",
        }
    }

    /// The action this trigger resolves to before the one-steer-per-turn bound is applied.
    ///
    /// A repetition is a fact about *this* loop, and only the loop can break it, so the two
    /// repetition triggers steer. Drift and a contradicting memory are frame facts the model can
    /// weigh itself, so they advise.
    #[must_use]
    pub fn action(self) -> Action {
        match self {
            Self::RepeatedFailure | Self::LoopNoProgress => Action::Steer,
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
        }
    }

    /// The firing bitmap slot. Kept exhaustive so a new variant must be given a slot.
    fn idx(self) -> usize {
        match self {
            Self::RepeatedFailure => 0,
            Self::LoopNoProgress => 1,
            Self::PlanDrift => 2,
            Self::MemoryContradicts => 3,
        }
    }
}

/// The two actions S3 can take. Interrupt is S4's, so there is no third.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// A note left in the context; the turn carries on untouched.
    Advise,
    /// One directive on the model's next call; at most one of these per turn.
    Steer,
}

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
}

/// The latches, the evidence buffer and the queue. Everything under the one lock.
#[derive(Default)]
struct Inner {
    /// Rule 1: which triggers have already fired this turn.
    fired: [bool; 4],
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
    last_sig: Option<u32>,
    /// How many steps the plan claimed; zero means no plan was supplied (T3).
    plan_steps: usize,
    /// Whether a recall the seam called contradictory has been admitted (T5).
    contradicting_recall: bool,
    /// The id of the last recall, so T5's note can name what it is arguing with.
    last_recall: Option<String>,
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
        let mut inner = self.inner.lock_ok();
        let trigger = inner.judge(event)?;

        // Rule 1: the first firing of a trigger is the informative one.
        let slot = &mut inner.fired[trigger.idx()];
        if *slot {
            self.suppressed.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        *slot = true;

        // Rule 2: one steer a turn; a second steer becomes an advise, never a drop.
        let mut action = trigger.action();
        if action == Action::Steer {
            if inner.steer_taken {
                action = Action::Advise;
            } else {
                inner.steer_taken = true;
            }
        }

        // Rule 3: exactly one action for this firing.
        match action {
            Action::Advise => self.advises.fetch_add(1, Ordering::Relaxed),
            Action::Steer => self.steers.fetch_add(1, Ordering::Relaxed),
        };

        // A T5 note names the recall it is arguing with, which is why the recall id is kept.
        let note = match trigger {
            Trigger::MemoryContradicts => match inner.last_recall.as_deref() {
                Some(id) => format!("{} (contradicting recall {id})", trigger.note()),
                None => trigger.note().to_string(),
            },
            _ => trigger.note().to_string(),
        };
        if action == Action::Steer {
            inner.directive = Some(note.clone());
        }
        inner.notes.push(note);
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
        self.inner.lock_ok().directive.take()
    }

    /// (advises, steers, suppressed) — `suppressed` = triggers that fired after their one action.
    ///
    /// Total and honest: a desk that was never given an event returns three zeros, not garbage.
    #[must_use]
    pub fn counts(&self) -> (u64, u64, u64) {
        (
            self.advises.load(Ordering::Relaxed),
            self.steers.load(Ordering::Relaxed),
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
        let (advises, steers, suppressed) = self.counts();
        format!("jack-companion-steer: advises={advises} steers={steers} suppressed={suppressed}")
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
    pub fn reset_turn(&self) {
        let mut inner = self.inner.lock_ok();
        *inner = Inner::default();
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
            CompanionEvent::ToolCall { call_id, name, .. } => {
                self.calls.insert(call_id.clone(), name.clone());
                self.distinct_tools.insert(name.clone());
                // T2: the same call again with no success since. Set-then-compare so the very
                // first call of the turn cannot look like a repeat of itself.
                let sig = signature(name);
                let repeated = self.last_sig == Some(sig);
                self.last_sig = Some(sig);
                repeated.then_some(Trigger::LoopNoProgress)
            }
            CompanionEvent::ToolResult {
                call_id, is_error, ..
            } => {
                // The result carries no name; the call before it does. A dropped call event means
                // no attribution, and an unattributed result is skipped rather than guessed at.
                let name = self.calls.get(call_id).cloned()?;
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
            CompanionEvent::ModelCallStart { .. }
            | CompanionEvent::SubagentStarted { .. }
            | CompanionEvent::SubagentFinished { .. } => None,
        }
    }
}

impl std::fmt::Debug for SteerDesk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (advises, steers, suppressed) = self.counts();
        f.debug_struct("SteerDesk")
            .field("advises", &advises)
            .field("steers", &steers)
            .field("suppressed", &suppressed)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A lead tool call.
    fn call(call_id: &str, name: &str) -> CompanionEvent {
        CompanionEvent::ToolCall {
            agent: AgentId::turn(),
            call_id: call_id.to_string(),
            name: name.to_string(),
        }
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

    /// The contract the two other workers code against: stable ids, and the action mapping.
    #[test]
    fn trigger_ids_and_actions_are_fixed() {
        assert_eq!(Trigger::RepeatedFailure.as_str(), "T1");
        assert_eq!(Trigger::LoopNoProgress.as_str(), "T2");
        assert_eq!(Trigger::PlanDrift.as_str(), "T3");
        assert_eq!(Trigger::MemoryContradicts.as_str(), "T5");
        // T4 is S4's, so no id may ever be "T4".
        assert_eq!(Trigger::RepeatedFailure.action(), Action::Steer);
        assert_eq!(Trigger::LoopNoProgress.action(), Action::Steer);
        assert_eq!(Trigger::PlanDrift.action(), Action::Advise);
        assert_eq!(Trigger::MemoryContradicts.action(), Action::Advise);
        for t in [
            Trigger::RepeatedFailure,
            Trigger::LoopNoProgress,
            Trigger::PlanDrift,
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

        let (advises, steers, suppressed) = desk.counts();
        assert_eq!((advises, steers), (1, 1));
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
        let (advises, steers, suppressed) = desk.counts();
        assert_eq!((advises, steers, suppressed), (1, 1, 0));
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

        let (advises, steers, suppressed) = desk.counts();
        assert_eq!((advises, steers, suppressed), (3, 1, 0));
        assert_eq!(desk.drain_notes().len(), 4);
        assert_eq!(
            desk.counts(),
            (3, 1, 0),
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

    /// T3: drift is a settle under the plan's step count, and only for the lead.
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
        assert_eq!(desk.counts(), (0, 0, 0));
        assert_eq!(
            desk.line(),
            "jack-companion-steer: advises=0 steers=0 suppressed=0"
        );
        assert!(desk.drain_notes().is_empty());
        assert_eq!(desk.take_directive(), None);
    }

    /// The line keeps the counts after a run, so a trial's read-out can tell the three apart.
    #[test]
    fn the_line_carries_the_live_counts() {
        let desk = SteerDesk::new();
        fire_repeated_failure(&desk);
        desk.observe(&call("b1", "Grep"));
        desk.observe(&call("b2", "Grep"));
        desk.observe(&call("b3", "Grep"));
        assert_eq!(
            desk.line(),
            "jack-companion-steer: advises=1 steers=1 suppressed=1"
        );
    }
}
