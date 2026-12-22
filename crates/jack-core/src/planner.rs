//! #611 Stage 2 (#609 §3, §6): the branch-triggered planner split, its debounce, the quiet-check,
//! and the stagnation detector.
//!
//! This module is **pure and unwired**. It decides *when* a planner inference would be spent and
//! *when* a loop is stagnating; it spends nothing, calls no model, and mutates no graph. Stage 2's
//! wiring into `agent.rs`'s execution loop and the §9 A/B land after this.
//!
//! ## One switch, on by default (#609)
//!
//! The planner split is no longer a knob of its own. It is one half of the **graph pilot**, whose
//! single switch is [`GRAPH_SWITCH`] (`JACK_GRAPH`) and whose default is ON;
//! [`GraphSwitch`] is the one resolution point both this gate and
//! [`crate::graph_workers::pool_workers`] ask, so no configuration can arm one half and disarm the
//! other. `JACK_GRAPH=0` turns the whole pilot off. The pre-#609 names are read only by
//! [`GraphSwitch`]'s deprecation shim and can only ever subtract.
//!
//! ## The rule (§3)
//!
//! A change to the graph — a new observation, a finished subtask, a new finding — is the only thing
//! that advances the task. On each change:
//!
//! 1. [`Debounce`] coalesces a burst of writes into **one** evaluation.
//! 2. [`CheapGuards`] run first, pure code, no model call: paused/terminal, budget exhausted, and
//!    the [`quiet_check`] — if work is in flight and the open-goal fingerprint is unchanged, skip.
//! 3. [`Split::of`] makes the split decision: a frontier of **≤1 subtask in progress** does NOT
//!    get a planner turn; the worker inference that executes it also advances the graph. A
//!    frontier that **branches** (>1 in progress, or a subtask left blocked) spends a dedicated
//!    planner inference. "In progress" — not "not yet done" — is the measure: a serial TODO list
//!    is one row in progress plus a queue, and a queue is not a choice (#611 note 33216).
//!
//! The split is a runtime property of the frontier, never a mode.
//!
//! ## Graph seam
//!
//! The graph store lives in the `jack-graph` crate (!1597 moved it there from `crate::graph`, so
//! both `jack-tools` and this crate name the same types). Every graph type this module touches is
//! named in [`store`] **and nowhere else**, so that dependency stays a one-line edit.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::progress_ledger::ActionEvidence;

/// The graph store, reached through one seam so this module never names the crate's path itself —
/// the move to `jack-graph` (!1597) is a one-line edit here and nothing else.
pub mod store {
    pub use jack_graph::{EdgeKind, Graph, GraphEvent as Event, NodeKind, NodeState, SubtaskKind};
}

/// How long a burst of graph writes is allowed to settle before it is evaluated (§3's debounce).
pub const DEBOUNCE: Duration = Duration::from_millis(800);

/// The repeat count with no new observation that raises `stagnation` (§6).
///
/// **`3` is a design value with no measured basis.** The recovered #606 corpus carries no
/// repeat-run distribution at all: the timed-out trials left no turn record (`docs/spec/core/timeout-detection.md`
/// §2.3), so no percentile of "the same action repeated ≥ N times" exists to set this from — and
/// #605 only recently made measuring one possible, by flushing `stream-json` per event so a rerun
/// can produce the record the timeouts never had. What makes 3 defensible *as a design value*:
///
/// - a repeat count of 2 is indistinguishable from an honest retry, and the corpus contains 15
///   provider `HTTP 500` and 4 no-response-in-600 s trials where re-running the same action after
///   an infrastructure fault is correct behaviour;
/// - [`crate::agent`]'s `PLANNER_TURNS_MAX = 4` tolerates one wasted planner turn, so firing at 3
///   still leaves room to re-plan more than once;
/// - the **3rd** observation is the earliest point at which "this is a loop" describes the run
///   rather than one unlucky call.
///
/// §4.1 says what measurement would replace it: the #605-unblocked rerun, grouped exactly as the
/// progress ledger groups, threshold above the passing trials' maximum run length and at or below
/// the median of the failing trials'. Until that exists, do not tune this number from the corpus.
pub const STAGNATION_REPEATS: usize = 3;

/// The switch for the #606 detection: [`StagnationDetector`]'s action ruler and the budget signal.
///
/// **Unset is ON** (#76): the detection has been run in the operator's sessions long enough to be a
/// default, and an explicit falsy value restores the pre-#606 behaviour for an A/B arm. A sibling
/// struct rather than a second field on that one on purpose: `PlannerSettings { planner: true }` is
/// a struct literal at seven test sites, and adding a field there breaks every one of them for no
/// gain.
///
/// `JACK_STAGNATION` is the operator's switch. With it off, the detector still runs (it is one
/// comparison per turn) but its signal never reaches a decision: no forced re-plan, no budget steer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StagnationSettings {
    /// Whether the loop acts on a repeated-action loop or a spent budget at all.
    pub stagnation: bool,
}

impl StagnationSettings {
    /// The install policy: **ON** (#76), so an install that sets nothing acts on the signal.
    #[must_use]
    pub fn install_default() -> Self {
        Self { stagnation: true }
    }

    /// Resolve from the environment. An explicit `JACK_STAGNATION` wins over the install default;
    /// an explicit falsy value (`0`, `false`, `no`, `off`) opts out, and unset or an unrecognised
    /// value stays on.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_get(|key| std::env::var(key).ok())
    }

    /// [`Self::from_env`] over an injected lookup, so the parsing is testable without touching the
    /// process environment.
    #[must_use]
    pub fn from_get(get: impl Fn(&str) -> Option<String>) -> Self {
        let mut settings = Self::install_default();
        if let Some(value) = get("JACK_STAGNATION") {
            settings.stagnation = promoted(&value);
        }
        settings
    }
}

/// The graph pilot's **one** switch (#609): the planner split and the worker pool, together.
pub const GRAPH_SWITCH: &str = "JACK_GRAPH";

/// The pre-#609 planner knob. **No longer a product knob** — read only by
/// [`GraphSwitch::from_get`]'s deprecation shim, and only ever able to turn the pilot OFF.
const PLANNER_ALIAS: &str = "JACK_GRAPH_PLANNER";

/// The pre-#609 worker-pool knob. Same posture as [`PLANNER_ALIAS`]: a deprecated alias the shim
/// understands, never a size.
const WORKERS_ALIAS: &str = "JACK_GRAPH_WORKERS";

/// The graph pilot — planner AND workers — is ONE thing, and it is ON unless
/// [`GRAPH_SWITCH`] says otherwise.
///
/// ## Why default-ON does not move the pass rate
///
/// The default-ON decision rests on the f2474f74 re-run, not on an argument: that run had
/// `workers=1` in **both** arms and scored 15 and 17 of 25 against a 17 baseline, and the planner
/// fired **0** times on linear tasks. So the pilot's ON state is the configuration that was
/// measured, and arming it by default is a no-behaviour-change claim for a linear run.
///
/// The worker half of that sentence is load-bearing and is decided in
/// [`crate::graph_workers::planned_width`]: a pool's width is **computed per frontier** from how many
/// ready subtasks are mutually independent, so a plan whose subtasks declare no disjoint write sets
/// gets one worker — the same single-executor path the A/B ran. "ON by default" therefore opens the
/// pilot without putting a second executor behind work that never claimed to be parallel.
///
/// ## One resolution point
///
/// Everything that needs to know whether the pilot runs — [`PlannerSettings`], which feeds
/// `agent.rs`'s gate, and [`crate::graph_workers::pool_workers`], which decides whether a pool
/// stands up — asks *this* type. There is deliberately no second parse, so no reachable state has
/// the planner armed and the workers off: one boolean governs both.
///
/// ## Precedence, exhaustively
///
/// | environment | pilot |
/// |---|---|
/// | nothing set | **ON** (the default) |
/// | `JACK_GRAPH=1` (or any truthy spelling) | ON |
/// | `JACK_GRAPH=0` (or any falsy spelling) | OFF |
/// | unset + `JACK_GRAPH_PLANNER=0` | OFF, with a note naming the alias |
/// | unset + `JACK_GRAPH_WORKERS=0` | OFF, with a note naming the alias |
/// | unset + either alias truthy | ON (an alias can never turn it *on*; it already is) |
/// | `JACK_GRAPH` set + either alias set | **`JACK_GRAPH` wins outright** |
///
/// The last row is the invariant: an alias can only **subtract**, and only while the product knob
/// is silent. An alias beside an explicit `JACK_GRAPH` is reported and then ignored, so the two
/// old variables can never split the pilot into "planner on, workers off" or the reverse.
///
/// The falsy spellings are [`truthy`]'s — `""`, `0`, `false`, `no`, `off`, `disabled`, trimmed and
/// case-folded — so one vocabulary still governs every switch in this crate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphSwitch {
    /// Whether the graph pilot runs at all.
    pub enabled: bool,
    /// One line per deprecated variable this resolution had to interpret, ready for
    /// [`Self::emit_deprecation_notes`]. Empty in the ordinary case.
    pub notes: Vec<String>,
}

impl GraphSwitch {
    /// The install policy: **ON**. An install that sets nothing runs the graph pilot.
    #[must_use]
    pub fn install_default() -> Self {
        Self {
            enabled: true,
            notes: Vec::new(),
        }
    }

    /// Resolve from the process environment. Emits nothing — [`Self::emit_deprecation_notes`] is
    /// the caller's, so a resolution that never reaches a debug sink stays side-effect free.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_get(|key| std::env::var(key).ok())
    }

    /// [`Self::from_env`] over an injected lookup, so the parse is testable without touching the
    /// process environment (which every test in the binary shares).
    #[must_use]
    pub fn from_get(get: impl Fn(&str) -> Option<String>) -> Self {
        let mut notes = Vec::new();
        // The product knob, when present, decides alone. Reporting the old names and then ignoring
        // them is what stops a leftover `JACK_GRAPH_PLANNER=0` from contradicting a deliberate
        // `JACK_GRAPH=1` — and the reverse.
        if let Some(value) = get(GRAPH_SWITCH) {
            for alias in [PLANNER_ALIAS, WORKERS_ALIAS] {
                if let Some(old) = get(alias) {
                    notes.push(format!(
                        "jack-graph: {alias}=`{old}` is deprecated and IGNORED because \
                         {GRAPH_SWITCH} is set; {alias} has no meaning of its own any more \
                         (use {GRAPH_SWITCH}=0 to turn the graph pilot off)"
                    ));
                }
            }
            return Self {
                enabled: truthy(&value),
                notes,
            };
        }
        // Nothing but aliases: the default is ON, and a falsy alias is an operator asking for the
        // old opt-out. Any one falsy alias turns the WHOLE pilot off, which is the only way two
        // independent-looking variables could otherwise disagree — and they must not.
        let mut enabled = true;
        for alias in [PLANNER_ALIAS, WORKERS_ALIAS] {
            let Some(old) = get(alias) else { continue };
            if truthy(&old) {
                notes.push(format!(
                    "jack-graph: {alias}=`{old}` is deprecated and no longer a knob; the graph \
                     pilot is ON by default (use {GRAPH_SWITCH}=0 to turn it off)"
                ));
            } else {
                enabled = false;
                notes.push(format!(
                    "jack-graph: {alias}=`{old}` is deprecated and turned the graph pilot OFF; \
                     set {GRAPH_SWITCH}=0 instead"
                ));
            }
        }
        Self { enabled, notes }
    }

    /// Write this resolution's deprecation notes to the debug channel — **once per process**.
    ///
    /// `PlannerSettings::from_env` is called from several construction sites (the agent, both CLI
    /// drivers, the goal seeder), so a caller-unguarded note would repeat the same line per site.
    /// The once-guard is process-wide for the reason the debug sink is: one run, one notice.
    ///
    /// A no-op when debug mode is off, because `jack_provider::debug::log` has no sink to write
    /// to — a diagnostic, never a precondition.
    pub fn emit_deprecation_notes(&self) {
        static EMITTED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        if self.notes.is_empty() || EMITTED.set(()).is_err() {
            return;
        }
        for note in &self.notes {
            jack_provider::debug::log(note);
        }
    }
}

/// The planner's downstream seam: whether the loop consults the planner split at all.
///
/// Kept as a one-field struct because `agent.rs`'s gate is constructed at several sites and every
/// one of them passes this type; the *source* of the boolean is [`GraphSwitch`], so the planner can
/// never be enabled while the pilot is off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlannerSettings {
    /// Whether the loop consults the planner split at all.
    pub planner: bool,
}

impl Default for PlannerSettings {
    /// The product default — [`Self::install_default`], which is ON. Implemented rather than
    /// derived so `PlannerSettings::default()` cannot silently mean "off" while the shipped policy
    /// is on, which is exactly the kind of disagreement this switch collapsed.
    fn default() -> Self {
        Self::install_default()
    }
}

impl PlannerSettings {
    /// The install policy: **ON**, from [`GraphSwitch::install_default`].
    #[must_use]
    pub fn install_default() -> Self {
        Self {
            planner: GraphSwitch::install_default().enabled,
        }
    }

    /// Resolve from the environment through the ONE switch, and emit any deprecation note.
    #[must_use]
    pub fn from_env() -> Self {
        let switch = GraphSwitch::from_env();
        switch.emit_deprecation_notes();
        Self {
            planner: switch.enabled,
        }
    }

    /// [`Self::from_env`] over an injected lookup, so the parsing is testable without touching the
    /// process environment. This resolves the same [`GraphSwitch`] the pool size does.
    #[must_use]
    pub fn from_get(get: impl Fn(&str) -> Option<String>) -> Self {
        Self {
            planner: GraphSwitch::from_get(get).enabled,
        }
    }
}

/// The same falsy spellings the rest of core accepts, so one vocabulary governs every switch.
fn truthy(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "" | "0" | "false" | "no" | "off" | "disabled"
    )
}

/// The #76 promotion rule: only an explicit falsy spelling — `0`, `false`, `no`, `off` — opts out,
/// so unset, empty and every unrecognised value stay ON.
fn promoted(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

/// A burst coalescer (§3's debounce): a write marks [`Debounce::note_write`], and
/// [`Debounce::due`] answers whether enough quiet has passed to evaluate **once**.
///
/// Time is injected as an [`Instant`] rather than read, so the coalescing is testable without
/// sleeping.
#[derive(Debug, Clone)]
pub struct Debounce {
    window: Duration,
    last_write: Option<Instant>,
}

impl Debounce {
    /// A debouncer over `window` (use [`DEBOUNCE`] in production).
    #[must_use]
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            last_write: None,
        }
    }

    /// Record a graph change, restarting the settling window.
    pub fn note_write(&mut self, at: Instant) {
        self.last_write = Some(at);
    }

    /// The settling window this debouncer was built with.
    #[must_use]
    pub fn window(&self) -> Duration {
        self.window
    }

    /// Whether the window has gone quiet as of `now` — and if so, consume the pending burst so the
    /// next call answers `false` until another write arrives.
    ///
    /// This is what makes a burst of writes one evaluation: the first call after the quiet window
    /// takes the burst, and every call before the next write is a no-op.
    pub fn due(&mut self, now: Instant) -> bool {
        let Some(last) = self.last_write else {
            return false;
        };
        if now.saturating_duration_since(last) < self.window {
            return false;
        }
        self.last_write = None;
        true
    }

    /// Whether a write is waiting to be evaluated.
    #[must_use]
    pub fn pending(&self) -> bool {
        self.last_write.is_some()
    }
}

/// Mechanism B's threshold (§4.2): the fraction of a **caller-declared** budget whose consumption
/// fires a forced deliverable step.
///
/// **`2/3` is a design value**, like [`STAGNATION_REPEATS`]: no trial in the recovered corpus
/// records a wall-clock-versus-progress trace, so there is no measured fraction to cite. It is
/// chosen to leave one planner attempt plus a worker turn before exhaustion, mirroring why
/// `PLANNER_TURNS_MAX` is 4 rather than 1.
///
/// Deliberately **not** `DEFAULT_STALL_SECS` or `DEFAULT_TTFB_SECS` (`crate::tasks`): those answer
/// per-call questions (mid-stream idle, time-to-first-byte). This answers a per-**run** one —
/// how much of the operator's own wall-clock ceiling has been spent — and the ceilings are
/// task-specific (900/1200/1800/2400/3600 s), so an absolute duration is wrong for most tasks.
/// The budget is declared by the caller exactly as `max_turns` is.
pub const BUDGET_FIRE_FRACTION: f64 = 2.0 / 3.0;

/// Whether a run has spent enough of its **declared** budget for Mechanism B to act (§4.2).
///
/// `None` means no budget was declared, and that must mean **no signal** — the fraction is
/// undefined, so the mechanism is off, the same "unset is OFF" discipline
/// [`StagnationSettings::install_default`] uses. `elapsed` is supplied by the caller from its own
/// clock (the loop has none of its own — §4.2's whole point is that Jack could not see the harness's
/// 900 s ceiling), which is also what makes this testable with an injected clock.
#[must_use]
pub fn budget_pressure(elapsed: Duration, budget: Option<Duration>) -> bool {
    let Some(budget) = budget else {
        return false;
    };
    if budget.is_zero() {
        return false;
    }
    elapsed.as_secs_f64() >= budget.as_secs_f64() * BUDGET_FIRE_FRACTION
}

/// Mechanism B's **deliver** rule (§4.2), stated as one pure predicate.
///
/// All four of §4.2's conditions must hold at once, and each one is a counter-example in the spec:
///
/// - [`budget_pressure`] — past `BUDGET_FIRE_FRACTION` of a **declared** budget. Undeclared ⇒
///   `false`, so a run that declared nothing is untouched (negative 1).
/// - `!evidence_rose` — no new observation/artifact in the recent window. A task making real
///   progress at 2/3 of a generous budget must not be interrupted: `mteb-leaderboard` passed at 154
///   steps, and this clause is what keeps it silent (counter-example 2).
/// - `provider_answering` — the previous call was answered. A dead provider is not a wrong plan,
///   and spending the run's remaining clock on a steer nobody can serve is the `HTTP 500` /
///   no-response case (counter-example 4).
///
/// Kept separate from [`budget_pressure`] so each clause is testable on its own, and separate from
/// [`decide`] because this is not a frontier question — it spends **no** planner inference.
#[must_use]
pub fn deliver_due(
    elapsed: Duration,
    budget: Option<Duration>,
    evidence_rose: bool,
    provider_answering: bool,
) -> bool {
    if !provider_answering || evidence_rose {
        return false;
    }
    budget_pressure(elapsed, budget)
}

/// The conditions that skip an evaluation outright, checked before any model call (§3 step 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CheapGuards {
    /// The task is paused or terminal.
    pub paused_or_terminal: bool,
    /// The budget is exhausted.
    pub budget_exhausted: bool,
}

impl CheapGuards {
    /// Whether these guards alone settle it — no planner inference, no evaluation.
    #[must_use]
    pub fn short_circuits(self) -> bool {
        self.paused_or_terminal || self.budget_exhausted
    }
}

/// The unsatisfied goals (criterion ids) paired with how many subtasks serve each.
///
/// Built from [`store`] so the direction of the `goal → subtask` edge is read in one place.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Frontier {
    /// For each goal that is **not** [`NodeState::Done`], the number of its spawned subtasks that
    /// are **in flight** ([`NodeState::Running`]).
    pub ready_by_goal: BTreeMap<String, usize>,
    /// Every subtask the graph has committed to a phase other than "waiting": `running`,
    /// `blocked` and `exhausted`, across the whole graph.
    ///
    /// The pool writes one of these at the two moments a row's fate changes (#782): `running` when
    /// it wins the claim, and `blocked`/`exhausted` when the run settles. So this is "rows with
    /// something to say", and [`Self::stalled`] subtracts the in-flight ones back out of it.
    ///
    /// It is a field rather than a computed answer for one reason only: `blocked`/`exhausted` are
    /// what §3 counts, but a row that is *`running`* can also be settled-with for ever — a run
    /// killed mid-execution, or the wedged `todo-*` row in #782 note 34431 — and subtracting the
    /// two needs them both.
    pub settled: usize,
}

impl Frontier {
    /// Count the ready frontier from the graph: every non-done goal, and how many of its `spawns`
    /// children are **being worked right now**.
    ///
    /// ## What "ready" means, and why it is not "not yet done"
    ///
    /// This used to count every subtask that was neither `done` nor `exhausted` — i.e. `open` as
    /// well as `running`. That is the right question for "how much work is left" and the wrong one
    /// for §3's split, because a `TodoWrite` list is **serial by contract**: the pinned tool
    /// description says "Exactly ONE task must be in_progress at any time (not less, not more)".
    /// A thirteen-item list therefore wrote thirteen `open` subtasks and the gate read that as
    /// thirteen subtasks *competing for the next turn* — a frontier that had never branched. That
    /// is the measured bug in #611 note 33216: 13–45 planner inferences on a linear task.
    ///
    /// So ready means [`store::NodeState::Running`] — one task, in progress. It is the signal the
    /// graph actually carries that separates "these compete for my next turn" from "these are
    /// queued in order":
    ///
    /// * a serial `TodoWrite` list has exactly one `running` row (its `in_progress`) → 1, collapse;
    /// * a list where nothing has been started yet has 0 → collapse, and the worker is what starts
    ///   the first one. This is the zero-ready case that used to branch and is the loop this fix
    ///   closes.
    ///
    /// `open` is still work — it is the queue — but it is not a frontier *choice*, and §3 spends a
    /// planner inference only on a choice. Backlog is deliberately not reported here: this struct
    /// answers "what can be decided now", not "how much is left".
    ///
    /// ## #782: `running` finally has a writer on the dispatch path
    ///
    /// The paragraph above describes what the frontier is *for*, and it was unimplementable as
    /// shipped: `TodoWrite`'s `in_progress` was the only writer of `running` in the tree, and only
    /// for `todo-*` rows, so a **planner-minted** `plan-*` node was never `running`. `ready_total()`
    /// could therefore not leave 0 on a decomposed plan, and `branches()`'s `> 1` arm was
    /// unreachable by construction: one stalled node bought a planner round **every turn, for ever**.
    /// `ready=0 stalled=1` was a fixed point, not a transient.
    ///
    /// The pool now records `Running` when it wins the claim and the settle state when the run ends
    /// (`jack-graph`'s `workers::Pool::run`), so a row that is genuinely in flight says so. That is
    /// what makes `> 1` reachable and the frontier able to move at all.
    #[must_use]
    pub fn of(graph: &store::Graph) -> Self {
        // #581: rows that predate the newest brief belong to another task and must not act here.
        // The pool already refuses to dispatch them (`graph_workers`'s `stale_filtered`), so the
        // frontier was the last place an old plan's rows could still do damage: ten `exhausted`
        // rows from a closed issue read as `stalled=10`, a stalled frontier branches, and the
        // planner spent an inference — and dispatched workers — on rows nobody had asked for.
        //
        // `brief_ms() == 0` (no brief recorded, or a graph recorded before this existed) makes the
        // set empty, so an unarmed graph keeps exactly the frontier it always had.
        //
        // #588: the predicate is the graph's GENERATION rule
        // (`Graph::superseded_subtasks`), not a bare comparison of each row's timestamp against the
        // newest brief's instant. A row's instant only means "earlier" relative to a brief, and a
        // journal's FIRST brief is written by `quarantine_superseded` at session start for every
        // armed run — including a journal that held rows before any brief at all. Under the instant
        // rule those rows were read as an earlier brief's work and filtered out of the frontier
        // (#581's own test fixtures hit exactly this, and so did the #782 cost fixtures); the
        // generation rule keeps them current while still filtering a row that carries an older
        // brief's generation, which is the behaviour #581 is about.
        let stale = graph.superseded_subtasks();

        // Rows in flight: `running` is the "being worked" state. An absent state reads as `open`
        // (matching `Graph::state`), which is queued, not ready. `blocked`/`exhausted` are counted
        // into `settled` below instead — they are not executable, so they are not ready.
        let ready: Vec<&str> = graph
            .nodes()
            .filter(|n| n.kind == store::NodeKind::Subtask)
            .filter(|n| matches!(graph.state(&n.id), Some(store::NodeState::Running)))
            .filter(|n| !stale.iter().any(|id| id == &n.id))
            .map(|n| n.id.as_str())
            .collect();

        // `running` is here as well as in `ready`, so that [`Self::stalled`] is a subtraction and
        // not a second guess: see the field's doc.
        //
        // #581: the stale filter applies here too and this is the half the reported incident
        // actually went through. The debug log read `ready=0 stalled=10` and still ran an
        // inference: `ready` was already 0, so the ten came from `settled` alone, and
        // `branches()` is `ready > 1 || stalled > 0`. Leaving another task's `blocked`/`exhausted`
        // rows in `settled` keeps `stalled > 0` for ever, so the gate keeps answering `Planner`
        // with nothing left to plan. Filtering both sides is what makes a graph whose rows all
        // belong to a previous brief report the frontier it really has: empty.
        let settled = graph
            .nodes()
            .filter(|n| n.kind == store::NodeKind::Subtask)
            .filter(|n| !stale.iter().any(|id| id == &n.id))
            .filter(|n| {
                matches!(
                    graph.state(&n.id),
                    Some(store::NodeState::Running)
                        | Some(store::NodeState::Blocked)
                        | Some(store::NodeState::Exhausted)
                )
            })
            .count();

        let mut ready_by_goal: BTreeMap<String, usize> = BTreeMap::new();
        for goal in graph.nodes() {
            if goal.kind != store::NodeKind::Goal || is_done(graph, &goal.id) {
                continue;
            }
            let count = graph
                .edges()
                .iter()
                .filter(|e| e.kind == store::EdgeKind::Spawns && e.from == goal.id)
                .filter(|e| ready.contains(&e.to.as_str()))
                .count();
            ready_by_goal.insert(goal.id.clone(), count);
        }
        Self {
            ready_by_goal,
            settled,
        }
    }

    /// The total subtasks in progress across every unsatisfied goal.
    ///
    /// Named for the frontier it counts rather than for the graph's `open` state: a subtask is
    /// counted only when it is `running`, because that is the one competitors-for-the-next-turn
    /// signal. See [`Self::of`] for why queue depth is deliberately not included.
    #[must_use]
    pub fn ready_total(&self) -> usize {
        self.ready_by_goal.values().sum()
    }

    /// Subtasks that are **settled but not in flight** — `blocked`/`exhausted` — which is §3's
    /// re-plan case.
    ///
    /// The subtraction is the whole point (#782). `ready` counts a `todo-*` row made `running` by
    /// `TodoWrite`; a row wedged in that state — the `todo-e9ac9188d7baff75-0` of the report —
    /// stays `ready` for ever and used to be invisible to the stall counter, so it held the
    /// frontier at "not collapsed" without ever being counted as stuck. Counting `running` on both
    /// sides and letting them cancel is what makes one definition serve both: a wedged row is
    /// `ready` (it *is* in flight) and **not** `stalled`, and the turn that finds it still reports
    /// `ready=1 stalled=0`. Only a genuine `blocked`/`exhausted` raises the stall count.
    ///
    /// Saturating because the two are counted from the same graph but the guard is cheap insurance:
    /// `ready` is filtered per unsatisfied goal and `settled` is not, and it must never wrap.
    #[must_use]
    pub fn stalled(&self) -> usize {
        self.settled.saturating_sub(self.ready_total())
    }

    /// Whether the frontier branches, which is the split trigger.
    ///
    /// This is §3's rule verbatim: more than one **ready** subtask, or one left
    /// `blocked`/`exhausted` that only a planner can dispose of. What changed is what "ready"
    /// means — see [`Self::of`]. A serial chain is one ready subtask and collapses; two subtasks
    /// in flight at once branch.
    ///
    /// The open-goal-with-no-ready-subtask case used to count as a branch. That was both contrary
    /// to §3's "≤1 ready subtask → do NOT spin a separate planner" and the cause of an unbounded
    /// loop: the gate said `Planner` while [`crate::planner_spend::ModelPlanner`] declined for free
    /// without a model call, so the spend bound never advanced and the reported count grew every
    /// turn (#611 note 33216: 13–45 "inferences" on a linear task, far past `PLANNER_TURNS_MAX`).
    ///
    /// The `> 1` arm is the one #782 makes reachable: with `running` written by the pool, two rows
    /// in flight is a real choice, and it is the state a plan has to leave before the stall arm can
    /// be the only thing left firing.
    #[must_use]
    pub fn branches(&self) -> bool {
        self.ready_total() > 1 || self.stalled() > 0
    }
}

/// Whether a node is finished; an absent state reads as open, so this is `true` only on `Done`.
fn is_done(graph: &store::Graph, id: &str) -> bool {
    matches!(graph.state(id), Some(store::NodeState::Done))
}

/// Whether any subtask is still outstanding — `open` (queued, the state `Frontier` does *not*
/// count) or `running` (in flight).
///
/// This is the arrival's "is there a plan already" test, and it is deliberately not
/// [`Frontier::ready_total`]. `Frontier` counts `running` only, because that is the
/// competitors-for-the-next-turn signal a *branch* decision needs. An arriving brief needs a
/// different question answered: does this graph already hold work from an earlier plan? A subtask
/// that is `open` is exactly that work — queued, claiming a step — yet it contributes nothing to
/// the frontier, so measuring freshness on the frontier reads a plan in progress as "nothing to do"
/// and re-plans over it (#774: the frontier was empty, `fresh` held, and an `arrival` inference was
/// logged where only the branch belonged).
///
/// `blocked`/`exhausted` rows are included: they are unsettled work too, and re-decomposing beside
/// them would mint a second set of subtasks rather than dispose of the stuck ones.
fn has_outstanding_subtask(graph: &store::Graph) -> bool {
    graph
        .nodes()
        .any(|node| node.kind == store::NodeKind::Subtask && !is_done(graph, &node.id))
}

/// The split decision (§3 step 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Split {
    /// The frontier has ≤1 subtask in progress: spend **no** planner turn. The worker inference that
    /// executes it advances the graph.
    Collapse,
    /// The frontier branches: spend one dedicated planner inference to prioritise/prune/spawn.
    Planner,
}

impl Split {
    /// Decide from a frontier alone, without the debounce or the guards.
    #[must_use]
    pub fn of(frontier: &Frontier) -> Self {
        if frontier.branches() {
            Self::Planner
        } else {
            Self::Collapse
        }
    }
}

/// The quiet-check (§3 step 2): if work is already in flight and no goal changed, skip the
/// evaluation entirely.
///
/// `open_fingerprint` is the sorted list of unsatisfied goal ids. Equal fingerprints mean no goal
/// was added or closed, which is precisely the no-op change this drops.
#[must_use]
pub fn quiet_check(in_flight: bool, before: &[String], after: &[String]) -> bool {
    in_flight && before == after
}

/// A full evaluation decision — the answer the loop consumes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Nothing to do: a guard short-circuited, or the quiet-check dropped a no-op.
    Skip,
    /// The frontier collapsed; run the worker inference only.
    Collapse,
    /// The frontier branched; run one planner inference.
    Planner,
    /// Mechanism B (#606 §4.2): the declared budget is past [`BUDGET_FIRE_FRACTION`] with no new
    /// evidence, and the provider is answering. Force the **deliverable** — fold a "produce the
    /// deliverable now" instruction into the turn — rather than spending a planner re-plan on a run
    /// that is nearly out of clock. Distinct from [`Self::Planner`] on purpose: this one spends no
    /// planner inference, and an operator reading a debug log must be able to tell which fired.
    Deliver,
}

/// Decide one evaluation. Pure: gates, guards, stagnation, and the frontier, in that order.
///
/// `enabled` is [`PlannerSettings::planner`]. A disabled planner still reports [`Decision::Skip`]
/// rather than lying about a split it will not act on.
///
/// `stagnation` is the §6 signal for the loop's current subtask. A repeating summary forces one
/// planner inference even when the frontier would collapse: the worker has stopped making
/// progress, so spending another identical worker turn is the silent loop §6 exists to stop.
#[must_use]
pub fn decide(
    enabled: bool,
    guards: CheapGuards,
    quiet: bool,
    frontier: &Frontier,
    stagnation: Stagnation,
) -> Decision {
    if !enabled || guards.short_circuits() || quiet {
        return Decision::Skip;
    }
    if stagnation == Stagnation::Repeating {
        return Decision::Planner;
    }
    match Split::of(frontier) {
        Split::Collapse => Decision::Collapse,
        Split::Planner => Decision::Planner,
    }
}

/// The signal §6 raises instead of looping silently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stagnation {
    /// The same round was re-issued with no new distinct observation between: force a re-plan or
    /// escalate.
    Repeating,
    /// Progress is being made, or the count has not reached
    /// [`STAGNATION_REPEATS`] yet.
    Progressing,
}

/// Why the loop committed a planner inference (#612 observability).
///
/// The gate is the only place that knows this. [`PlanGate::evaluate`] consumes a [`Frontier`] and a
/// [`Stagnation`], decides, and then discards which of them forced [`Decision::Planner`] — so from
/// outside the gate an inference that fired is indistinguishable from one that never did. Naming
/// the trigger is what makes an inference countable from a stream (#592 note 33092: the graph
/// trials could not tell whether the planner ever fired, because nothing was logged when it did).
///
/// This is a *reporting* type. It does not influence [`decide`] and no caller may branch on it:
/// the decision is already made by the time one is produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// The frontier had more than one subtask in progress, so the split was a real choice rather
    /// than a collapse. An open goal with nothing in progress is NOT this trigger: it is work the
    /// worker has not started, and counting it as a branch is the #611 loop.
    FrontierBranch,
    /// At least one subtask is `blocked`/`exhausted`: work that cannot run and will not go away,
    /// which is the case [`Frontier`] counts separately for exactly this reason.
    Blocked,
    /// [`Stagnation::Repeating`] fired — the same normalised summary repeated with no new evidence.
    Stagnation,
    /// A new user message arrived, so this is the one evaluation per arriving message that may
    /// decompose an up-front plan (#877). Every other trigger is reactive — the loop has already
    /// got into trouble before it fires — so a brief with independent parts was never decomposed
    /// and no worker ever started. Measured: 8 planner inferences across four dogfood lanes in a
    /// morning, all `stagnation`, zero decompositions.
    ///
    /// Fires at most once per ask, and only when **nothing is in flight** — a follow-up message
    /// mid-plan therefore re-plans through the ordinary triggers instead of decomposing work that
    /// already has subtasks running, which is #877's third acceptance point. The frontier is what
    /// says so: a fresh brief has no in-flight subtask, and a plan already being worked has one.
    Arrival,
}

impl Trigger {
    /// The wire spelling.
    ///
    /// Pinned by the `stream-json` planner event and the test that reads it, so a rename here is a
    /// vocabulary change a reader can see rather than an internal refactor.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FrontierBranch => "frontier_branch",
            Self::Blocked => "blocked",
            Self::Stagnation => "stagnation",
            Self::Arrival => "arrival",
        }
    }
}

/// One evaluation's full answer: what the loop should do, and — when an inference was committed —
/// why, plus the frontier counts behind it.
///
/// `trigger` is `None` whenever no inference was committed to ([`Decision::Skip`] or
/// [`Decision::Collapse`]), so "the planner did not fire" is reported as a fact rather than left as
/// an absence a reader has to infer from a missing line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Evaluation {
    /// What the loop should do. Exactly what [`PlanGate::evaluate`] would return.
    pub decision: Decision,
    /// Why, when `decision` is [`Decision::Planner`].
    pub trigger: Option<Trigger>,
    /// Ready subtasks across every unsatisfied goal — [`Frontier::ready_total`].
    pub ready: usize,
    /// Subtasks settled but not in flight (`blocked`/`exhausted`, plus any `running` row no
    /// unsatisfied goal owns) — [`Frontier::stalled`].
    pub stalled: usize,
    /// Whether *this* evaluation is the one that raised [`Stagnation::Repeating`] — the transition,
    /// not the steady state. A run can sit stagnating across many evaluations without new
    /// evidence; only the first is an event, or the count would grow with the loop.
    pub stagnation_raised: bool,
}

impl Evaluation {
    /// A no-op evaluation: skip, no trigger, nothing counted. Used by every early return.
    fn skipped() -> Self {
        Self {
            decision: Decision::Skip,
            trigger: None,
            ready: 0,
            stalled: 0,
            stagnation_raised: false,
        }
    }
}

/// Which [`Trigger`] forced [`Decision::Planner`] for this frontier and signal.
///
/// The order mirrors [`decide`]'s: stagnation is consulted **before** the split, so a repeating
/// summary is reported as such even when the frontier also branches. Between the two frontier
/// cases `blocked` wins, because a stalled subtask is the condition a planner is most needed for —
/// it can neither be executed nor left alone — and it is the case [`Frontier`] counts separately
/// for that reason.
///
/// `None` means the frontier did not branch and nothing stagnated, which is exactly the
/// [`Decision::Collapse`] case: there is no inference to attribute.
fn trigger_for(frontier: &Frontier, stagnation: Stagnation, arrival: bool) -> Option<Trigger> {
    // Arrival first: it is the reason this evaluation was requested at all, so attributing the
    // spend to a stagnation or a branch that happens to also hold would hide the one trigger a
    // count of "did a fresh brief get planned" is looking for.
    if arrival {
        return Some(Trigger::Arrival);
    }
    if stagnation == Stagnation::Repeating {
        return Some(Trigger::Stagnation);
    }
    if !frontier.branches() {
        return None;
    }
    if frontier.stalled() > 0 {
        Some(Trigger::Blocked)
    } else {
        Some(Trigger::FrontierBranch)
    }
}

/// The stagnation detector (§6), on the **action ruler**.
///
/// It folds the progress ledger's observable — see
/// [`crate::progress_ledger::action_evidence`] — rather than the subtask summary text. The two
/// inputs are:
///
/// - `round`: the identity of the newest completed round (every `(name, args)` it issued, in
///   order). `None` means no round completed an action, and must read as *no observation* — the
///   `compile-compcert` shape (§4.1 counter-example 2) is one 2400 s command in flight and must
///   never look like a repeat of the round before it.
/// - `observations`: how many **distinct** `(name, args, outcome)` triples this turn has produced.
///   It rises when the model learns something it did not know, and stays flat when a loop re-runs
///   the same action and gets the same answer back.
///
/// A repeat is the same round appearing again with that count unchanged — the §6 predicate, with
/// §4.1's ruler substitution. The summary text was the wrong identity twice over: a loop that
/// re-issues the same command while the model rewords its todo is invisible to a summary
/// comparison (§4.1 counter-example 3), and a graph's evidence count is permanently 0 on the
/// default path (§6.1), so an honest retry counted as a repeat.
///
/// Anything that changes the observation count — a rise (new information, including an honest
/// retry whose result finally differs) or a *drop* (a fresh user ask opened a new window) — resets
/// the run to 1, so neither the provider-fault retry (§4.1 counter-example 1) nor a new turn
/// inherits the previous run's count.
#[derive(Debug, Clone, Default)]
pub struct StagnationDetector {
    last_round: Option<String>,
    last_observations: usize,
    repeats: usize,
}

impl StagnationDetector {
    /// A fresh detector.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Fold one step: the newest completed round's identity (`None` when no round completed an
    /// action) and the turn's count of distinct observations.
    ///
    /// Returns the signal. A changed observation count always resets the run, and a different
    /// round starts a fresh one.
    pub fn observe(&mut self, round: Option<&str>, observations: usize) -> Stagnation {
        let Some(round) = round else {
            self.reset();
            return Stagnation::Progressing;
        };
        // Any movement in the observation count is not a repeat: a rise is new information (the
        // honest-retry arm), and a drop is a fresh window (a new user ask resets the ledger's
        // count). Either way the run restarts, so a new turn cannot inherit the old count.
        if observations != self.last_observations {
            self.last_round = Some(round.to_string());
            self.last_observations = observations;
            self.repeats = 1;
            return Stagnation::Progressing;
        }
        if self.last_round.as_deref() == Some(round) {
            self.repeats += 1;
        } else {
            self.last_round = Some(round.to_string());
            self.repeats = 1;
        }
        if self.repeats >= STAGNATION_REPEATS {
            Stagnation::Repeating
        } else {
            Stagnation::Progressing
        }
    }

    /// How many consecutive no-evidence repeats the detector has counted.
    #[must_use]
    pub fn repeats(&self) -> usize {
        self.repeats
    }

    fn reset(&mut self) {
        self.last_round = None;
        self.repeats = 0;
    }
}

/// The sorted ids of goals that are not [`NodeState::Done`] — the fingerprint the
/// [`quiet_check`] compares across an evaluation.
#[must_use]
pub fn open_goal_fingerprint(graph: &store::Graph) -> Vec<String> {
    let mut open: Vec<String> = graph
        .nodes()
        .filter(|n| n.kind == store::NodeKind::Goal && !is_done(graph, &n.id))
        .map(|n| n.id.clone())
        .collect();
    open.sort();
    open
}

/// The loop's one-call gate: settings, debounce, quiet-check, guards, stagnation, and the split,
/// folded into a single [`Decision`] per evaluation.
///
/// This is what the execution loop holds. Keeping the fold here rather than in `agent.rs` is what
/// makes "a burst of writes is one evaluation" testable without a turn loop.
#[derive(Debug)]
pub struct PlanGate {
    settings: PlannerSettings,
    /// #606: the operator's switch. The detector runs regardless (one comparison per turn), but
    /// when this is off its signal reaches [`decide`] as [`Stagnation::Progressing`], so an install
    /// that sets nothing behaves exactly as it did before #606.
    stagnation_settings: StagnationSettings,
    debounce: Debounce,
    detector: StagnationDetector,
    /// The turn's progress-ledger observable, set by the loop each turn before [`Self::evaluate`].
    /// Defaults to "no round completed an action", which the detector reads as *no observation* —
    /// the right answer for a loop that has not acted yet.
    evidence: ActionEvidence,
    fingerprint: Vec<String>,
    /// Whether a worker turn is in flight. The loop sets it, so the quiet-check can tell "nothing
    /// changed and work is already running" from "nothing changed and work is idle".
    in_flight: bool,
    stagnation: Stagnation,
    /// Mechanism B (#606 §4.2): the **caller-declared** run budget and the clock origin it is
    /// measured from — the two halves of "fraction of the declared budget consumed". Held as a
    /// pair because neither means anything alone: a budget with no origin has no numerator, and an
    /// origin with no budget has no denominator. `None` on either means no signal, so a run that
    /// declared nothing is untouched.
    ///
    /// They live on the gate rather than being threaded through [`Self::evaluate`] because the
    /// loop is the caller that owns both, and passing them per evaluation would make the budget a
    /// property of one call instead of of the run.
    budget: Option<Duration>,
    started: Option<Instant>,
    /// Mechanism B: the graph's evidence count as of the last deliver evaluation, so "no new
    /// evidence in the recent window" is a comparison against the previous turn rather than a
    /// guess. §4.2's counter-example 2 (`mteb-leaderboard`: 154 steps, evidence rising) is what
    /// this field exists to keep silent.
    last_evidence: usize,
    /// Mechanism B: whether the **previous** model call was answered. `false` after a call that
    /// failed in the transport, because §4.2's counter-example 4 is a dead provider: the run is not
    /// stuck because the plan is wrong, and spending a re-plan to learn nothing is exactly what the
    /// 15 `HTTP 500` and 4 no-response trials show. The loop sets it, so this stays a fact about the
    /// wire rather than a guess.
    provider_answering: bool,
    /// Mechanism B: whether this run has already been forced to the deliverable. §4.2 allows ONE,
    /// and it is a per-run latch rather than a per-turn one: a steer repeated every turn is a
    /// command, not a correction, and the model would stop acting on it.
    delivered: bool,
    /// The graph's change signature at the last evaluation, so a write is noted only when the graph
    /// actually moved. Without this the debounce would restart on every loop iteration and never
    /// fall due.
    signature: Option<(usize, usize, usize, u64)>,
    /// #877: a new user message is waiting to be planned for. Armed by the loop once per arriving
    /// ask and consumed by the next evaluation, so it is a one-shot by construction and the loop
    /// cannot re-fire it. Consuming it here rather than checking a flag the caller keeps is what
    /// makes "at most once per arriving message" hold even if the seam is reached twice.
    arrived: bool,
}

/// A cheap signature of what a graph says: node count, edge count, how many subtasks have left
/// `open`, and the round counter. Any graph change worth evaluating moves at least one of these.
fn change_signature(graph: &store::Graph) -> (usize, usize, usize, u64) {
    let moved = graph
        .nodes()
        .filter(|n| !matches!(graph.state(&n.id), None | Some(store::NodeState::Open)))
        .count();
    (
        graph.nodes().count(),
        graph.edges().len(),
        moved,
        graph.round(),
    )
}

impl PlanGate {
    /// An armed gate. The caller has usually resolved `settings` from the environment.
    ///
    /// #606's switch is read from the environment here rather than added as a parameter: the gate is
    /// constructed at seven test sites and in two `Agent` builders, and threading a second struct
    /// through all of them to reach a flag whose only production source IS the environment would be
    /// churn. [`Self::with_stagnation_settings`] is the seam a test uses instead.
    #[must_use]
    pub fn new(settings: PlannerSettings) -> Self {
        Self {
            settings,
            stagnation_settings: StagnationSettings::from_env(),
            debounce: Debounce::new(DEBOUNCE),
            detector: StagnationDetector::new(),
            evidence: ActionEvidence::default(),
            fingerprint: Vec::new(),
            in_flight: false,
            stagnation: Stagnation::Progressing,
            // Mechanism B: nothing declared and nothing observed, so a gate built and never armed
            // by the loop has no budget, no origin, and a provider that has not failed — which is
            // exactly the pre-#606 state.
            budget: None,
            started: None,
            last_evidence: 0,
            provider_answering: true,
            delivered: false,
            signature: None,
            arrived: false,
        }
    }

    /// Set #606's switch without touching the process environment, for tests.
    #[must_use]
    pub fn with_stagnation_settings(mut self, settings: StagnationSettings) -> Self {
        self.stagnation_settings = settings;
        self
    }

    /// Set #606's switch on an **already-built** gate. [`Self::with_stagnation_settings`] consumes
    /// and returns the gate, which a caller holding it behind a lock cannot do; this is that seam,
    /// and it is what `Agent::with_stagnation_settings` uses so a test can arm the switch without
    /// mutating the process environment.
    pub fn set_stagnation_settings(&mut self, settings: StagnationSettings) {
        self.stagnation_settings = settings;
    }

    /// Whether the loop acts on a stagnation signal at all (#606).
    #[must_use]
    pub fn stagnation_enabled(&self) -> bool {
        self.stagnation_settings.stagnation
    }

    /// Whether the planner is switched on at all.
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.settings.planner
    }

    /// Record that the graph changed, restarting the debounce window.
    pub fn note_write(&mut self, at: Instant) {
        self.debounce.note_write(at);
    }

    /// Request the next [`Self::evaluate`] outright, bypassing the settling window.
    ///
    /// This exists for one caller: the turn loop (#611 Stage 2). The loop calls `evaluate` at most
    /// once per turn and bounds the total spend, so [`Debounce`] has nothing to protect there — and
    /// [`Self::note_change`] is actively wrong for it, because it only re-arms when the graph's
    /// signature *moves*. A stalled subtask or a repeating summary is precisely a graph whose
    /// signature is not moving, so `note_change` left the gate evaluating once and then skipping
    /// forever (measured: `NON_SKIP_EVALUATIONS = 1` over eight drives; pinned by
    /// `a_static_graph_is_evaluated_only_once`). Back-dating the write by one window makes the next
    /// `due` call true, so this evaluation happens; the burst-coalescing the window provides is not
    /// needed because the loop cannot call here more than once per turn.
    pub fn request_evaluation(&mut self, at: Instant) {
        let window = self.debounce.window();
        self.debounce
            .note_write(at.checked_sub(window).unwrap_or(at));
    }

    /// #877: a new user message arrived — plan for it on the next evaluation, once.
    pub fn arm_arrival(&mut self) {
        self.arrived = true;
    }

    /// Consume the arrival latch. One-shot, so an evaluation that is refused by a guard still
    /// spends it: the message it was armed for has been evaluated, and re-arming it on the next
    /// loop iteration would be the #611 loop with a new name.
    fn take_arrival(&mut self) -> bool {
        std::mem::take(&mut self.arrived)
    }

    /// Note a write **only if the graph actually changed** since the last evaluation, so the loop
    /// can call this every iteration without restarting the debounce window.
    ///
    /// Returns whether a change was noted.
    pub fn note_change(&mut self, graph: &store::Graph, at: Instant) -> bool {
        let signature = change_signature(graph);
        if self.signature == Some(signature) {
            return false;
        }
        self.signature = Some(signature);
        self.debounce.note_write(at);
        true
    }

    /// Tell the gate whether a worker turn is in flight (the quiet-check's first argument).
    pub fn set_in_flight(&mut self, in_flight: bool) {
        self.in_flight = in_flight;
    }

    /// Set this turn's progress-ledger observable (#606).
    ///
    /// The loop calls this once per turn, before [`Self::evaluate`], from
    /// [`crate::progress_ledger::action_evidence`] over the live transcript. Passing the value in
    /// rather than having the gate reach for a transcript keeps this module pure (it names no
    /// `Message`) and keeps the two readers of that transcript identical, since it is the same
    /// function the ledger renders from.
    pub(crate) fn set_evidence(&mut self, evidence: ActionEvidence) {
        self.evidence = evidence;
    }

    /// The last §6 signal this gate observed.
    #[must_use]
    pub fn stagnation(&self) -> Stagnation {
        self.stagnation
    }

    /// Declare this **run's** wall-clock budget and the instant it started, resetting the run's
    /// Mechanism-B state (#606 §4.2). Called once at the top of the loop.
    ///
    /// `started` is supplied by the caller because the loop owns no clock of its own — that absence
    /// is §4.2's whole point ("nothing inside Jack could have known it was near the ceiling"). The
    /// CLI hands the instant it starts the run at, so the fraction is measured against the
    /// operator's own ceiling rather than a number this module invented.
    ///
    /// `None` is the shipped default and means **no signal**: `budget_pressure` is then `false`
    /// whatever the elapsed time, so an undeclared run is byte-identical to pre-#606. The latch and
    /// the evidence baseline are reset here rather than in `new` because one `Agent` serves several
    /// runs (each user turn), and a deliver fired in one turn must not suppress the next one.
    pub fn begin_run(&mut self, budget: Option<Duration>, started: Instant) {
        self.budget = budget;
        self.started = Some(started);
        // Zero, not the previous run's count: the evidence count is cumulative over *this* run's
        // transcript, so a fresh run has no previous evaluation to compare against. Carrying the
        // old value would make a short run look like it had produced nothing new until it exceeded
        // the previous run's total.
        self.last_evidence = 0;
        self.provider_answering = true;
        self.delivered = false;
    }

    /// #650 (A.4): whether this run still has budget for one more turn.
    ///
    /// Asked by the headless unproved-`end_turn` refusal before it continues, because refusing
    /// `end_turn` with no ceiling converts a wrong-done into a runaway, and
    /// `docs/spec/core/timeout-detection.md` §10 counts that as its own regression. It reads the
    /// **same** pair [`Self::begin_run`] declared, so the refusal and the deliver steer can never
    /// disagree about which ceiling is in force.
    ///
    /// No declared budget means "nothing is spent": the shipped default, and the answer that leaves
    /// an undeclared run behaving as it did before #606. Likewise no origin — a budget with no
    /// clock to measure it against cannot be exhausted.
    #[must_use]
    pub fn budget_remains(&self, now: Instant) -> bool {
        let (Some(budget), Some(started)) = (self.budget, self.started) else {
            return true;
        };
        now.saturating_duration_since(started) < budget
    }

    /// #640 item 3: how much of the declared ceiling is **left**, as a percentage.
    ///
    /// `100` when no budget was declared — nothing has been spent from a ceiling that does not
    /// exist, which is the honest answer and the one the shipped default produces. This is the
    /// same pair [`Self::budget_remains`] reads, so the refusal, the deliver steer and the
    /// choice's own description can never disagree about how much runway is left.
    #[must_use]
    pub fn budget_share_left(&self, now: Instant) -> u32 {
        let (Some(budget), Some(started)) = (self.budget, self.started) else {
            return 100;
        };
        let total = budget.as_millis() as u64;
        if total == 0 {
            return 0;
        }
        let elapsed = now.saturating_duration_since(started).as_millis() as u64;
        let left = total.saturating_sub(elapsed);
        u32::try_from(left.saturating_mul(100) / total)
            .unwrap_or(100)
            .min(100)
    }

    /// Whether this run declared a wall-clock ceiling at all — distinct from
    /// [`Self::budget_remains`], which answers `true` for a run that declared none "because nothing
    /// is spent".
    ///
    /// #103: the caller needs the difference to know which bound applies. With a ceiling in force
    /// the clock is the bound (the #147 rule); with none declared `budget_remains` is `true`
    /// forever, so a caller unbinding its own counter on it would spin.
    #[must_use]
    pub fn budget_declared(&self) -> bool {
        self.budget.is_some_and(|budget| !budget.is_zero())
    }

    /// Record whether the **previous** model call was answered (#606 §4.2 counter-example 4).
    ///
    /// The loop sets `false` after a call whose failure was a transport fault. A dead provider is
    /// not a wrong plan: the 15 `HTTP 500` and 4 no-response trials are this case, and firing a
    /// re-plan into them spends a turn to learn nothing.
    pub fn set_provider_answering(&mut self, answering: bool) {
        self.provider_answering = answering;
    }

    /// Take this run's **one** forced-deliverable step (#606 §4.2), if it is due.
    ///
    /// Returns `true` exactly once per run: the first evaluation at which the declared budget is
    /// past [`BUDGET_FIRE_FRACTION`] with no fresh observation and an answering provider. The
    /// latch is what makes it a correction rather than a repeated command — a steer fired every
    /// turn is one the model stops reading.
    ///
    /// [`StagnationSettings`] is the **one** switch for both of #606's behaviours, and its own
    /// contract says so: off means "no forced re-plan, no budget steer" (`planner.rs`, the
    /// `StagnationSettings` doc). So the switch is consulted first here. Without this clause the
    /// steer was reachable from `--timeout` alone — a production caller does declare a budget (the
    /// resolved `--timeout` in `crates/jack-cli/src/turn.rs`), so a run could be steered while the
    /// switch read off, and the whole-install A/B the switch exists for could not be run.
    ///
    /// A declared budget is still required on top, and stays this mechanism's own "unset is OFF":
    /// no budget means no fraction, so no signal whatever the switch says.
    ///
    /// `now` is injected, exactly as [`Self::evaluate`]'s is, so the budget axis is testable
    /// without waiting out a real ceiling.
    pub fn take_deliver(&mut self, now: Instant) -> bool {
        if !self.stagnation_settings.stagnation || self.delivered {
            return false;
        }
        // "No new evidence in the recent window" is measured against the previous turn's count, so
        // a task making real progress at 2/3 of its budget (the `mteb-leaderboard` shape) stays
        // silent rather than being interrupted.
        let observations = self.evidence.distinct_observations;
        let rose = observations > self.last_evidence;
        self.last_evidence = observations;
        let Some(started) = self.started else {
            return false;
        };
        let due = deliver_due(
            now.saturating_duration_since(started),
            self.budget,
            rose,
            self.provider_answering,
        );
        if due {
            self.delivered = true;
        }
        due
    }

    /// Mechanism B's decision for one turn, **without** a graph (#606 §4.2).
    ///
    /// [`Self::evaluate`] is the frontier's decision point and requires a `&Graph`; but Mechanism B
    /// must fire on precisely the runs that stopped moving the graph, so routing it through
    /// `evaluate` would switch it off on the default path — the defect this seam exists to fix.
    /// Both entry points consume the same [`Self::take_deliver`] latch, so a steer folded in here
    /// can never be repeated by a later `evaluate`.
    #[must_use]
    pub fn evaluate_deliver(&mut self, now: Instant) -> Decision {
        if self.take_deliver(now) {
            Decision::Deliver
        } else {
            Decision::Skip
        }
    }

    /// Evaluate once. `now` is injected so the debounce is testable without sleeping.
    ///
    /// Returns the [`Decision`] the loop acts on. A disabled, still-settling, guarded or no-op
    /// evaluation is [`Decision::Skip`] — and the detector is only advanced on a real evaluation,
    /// so a debounced burst cannot inflate the repeat count.
    ///
    /// #606: the detector always advances (one comparison per turn), but the signal it produces
    /// reaches [`decide`] only when [`StagnationSettings::stagnation`] is on. So the record of what
    /// the run was doing stays visible to an operator and to [`Self::stagnation`] even with the
    /// switch off, while the *decision* is byte-identical to pre-#606 when nothing is set.
    pub fn evaluate(
        &mut self,
        graph: &store::Graph,
        guards: CheapGuards,
        now: Instant,
    ) -> Decision {
        self.evaluate_reporting(graph, guards, now).decision
    }

    /// [`Self::evaluate`], also reporting **why** an inference was committed and the frontier
    /// counts behind it (#612 observability).
    ///
    /// The decision half is byte-identical: this was [#[Self::evaluate]]'s body moved down one
    /// level, so there is one implementation and no chance of the two drifting. The extra return
    /// values are read off the same `Frontier`/`Stagnation` the decision was made from, so a
    /// reported trigger cannot disagree with the decision that fired it.
    ///
    /// `trigger` is `None` for `Skip` even when stagnation is repeating: a repeating signal that a
    /// guard or the quiet-check short-circuited spent no inference, and reporting apparatus that
    /// claims otherwise is exactly what this MR exists to prevent. `stagnation_raised` is
    /// independent of that — it reports the §6 transition whether or not it was acted on, so a
    /// stagnation suppressed by [`Self::enabled`] or the loop's per-run bound is still visible.
    pub fn evaluate_reporting(
        &mut self,
        graph: &store::Graph,
        guards: CheapGuards,
        now: Instant,
    ) -> Evaluation {
        if !self.settings.planner {
            return Evaluation::skipped();
        }
        if !self.debounce.due(now) {
            return Evaluation::skipped();
        }
        let after = open_goal_fingerprint(graph);
        let quiet = quiet_check(self.in_flight, &self.fingerprint, &after);
        self.fingerprint = after;
        let previous = self.stagnation;
        self.stagnation = self.detector.observe(
            self.evidence.last_round.as_deref(),
            self.evidence.distinct_observations,
        );
        // The transition, not the state: `Repeating` persists over every later evaluation with no
        // new evidence, and an event per evaluation would make the count a function of loop length.
        // Read from the RAW signal, not the gated one: #612 wants a stagnation reported even when
        // `JACK_STAGNATION` is off and no decision acts on it, which is exactly how an operator
        // sees the signal exists before turning it on.
        let stagnation_raised =
            self.stagnation == Stagnation::Repeating && previous != Stagnation::Repeating;
        // #606: the switch decides whether the signal REACHES a decision. Off ⇒ `Progressing`, so
        // `decide` falls through to the frontier exactly as it did before #606.
        let signal = if self.stagnation_settings.stagnation {
            self.stagnation
        } else {
            Stagnation::Progressing
        };
        // Mechanism B is consulted BEFORE the frontier: a run nearly out of clock must produce its
        // deliverable rather than spend its last inference re-planning a frontier it will not have
        // time to work through. `take_deliver` carries the once-per-run latch and the "no fresh
        // evidence / provider answering / budget declared" clauses, so this is one call, not four.
        //
        // Reported as an `Evaluation` like every other answer rather than an early `Decision`
        // (#612 keeps ONE reporting shape): a `Deliver` commits no planner inference, so it
        // carries no trigger — the same reason `Skip` and `Collapse` do not.
        if self.take_deliver(now) {
            return Evaluation {
                decision: Decision::Deliver,
                trigger: None,
                ready: 0,
                stalled: 0,
                // Not a §6 event: the forced deliverable is reporting's `Trigger`-less sibling,
                // and claiming a stagnation transition here would fire the #612 line for a
                // signal that did not raise.
                stagnation_raised: false,
            };
        }
        let frontier = Frontier::of(graph);
        let arrival = self.take_arrival();
        let decision = decide(self.settings.planner, guards, quiet, &frontier, signal);
        // #877: an arriving message is planned for even when the frontier would COLLAPSE. That
        // collapse is the whole defect: a fresh brief has no subtasks yet, so the frontier cannot
        // branch and the split never happens. Upgrading only `Collapse` (not `Skip`) keeps every
        // gate, guard and the quiet-check authoritative — a paused run or an armed-off planner
        // still spends nothing.
        //
        // Nothing in flight is the other half. Work already `running` means a plan exists and this
        // message is a follow-up, so the ordinary triggers own it: decomposing again would mint a
        // second set of subtasks beside the ones being worked (#877 acceptance 3, and the
        // `a_linear_frontier_spends_no_planner_turn` contract).
        // Nothing outstanding is the other half, and it is deliberately NOT `ready_total() == 0`:
        // the frontier counts only `running` rows, so a graph holding queued (`open`) subtasks from
        // an earlier plan reads as empty there. Measured on #774's replay — two bare subtasks, no
        // state — where the empty frontier let an `arrival` inference stand in for the branch one.
        // An arriving message only decomposes when the graph holds no unfinished subtask at all.
        let fresh = !has_outstanding_subtask(graph);
        let decision = match decision {
            Decision::Collapse if arrival && fresh => Decision::Planner,
            other => other,
        };
        Evaluation {
            decision,
            // Only a committed inference has a trigger. `decide` returns `Skip` before consulting
            // stagnation, so `trigger_for` must not run unconditionally: reporting `stagnation`
            // for a skipped evaluation would claim a spend that never happened. The GATED signal
            // is what attributes the spend — naming `stagnation` here when the switch was off
            // would credit the frontier's branch to a signal that never reached the decision.
            trigger: (decision == Decision::Planner)
                .then(|| trigger_for(&frontier, signal, arrival && fresh))
                .flatten(),
            ready: frontier.ready_total(),
            stalled: frontier.stalled(),
            stagnation_raised,
        }
    }
}

/// The one planner inference the loop spends when [`Decision::Planner`] fires.
///
/// Core owns *when* a planner turn is spent (the gate above); this trait owns *what it does*. That
/// split keeps the decision pure and testable while letting the real inference be a bounded model
/// call — the same seam [`crate::verify::CriteriaDeriver`] uses for the #600 done-check, so no
/// implementor is required for the loop to build or run.
pub trait PlannerSplit: Send + Sync {
    /// Re-plan the frontier: prioritise, prune, or spawn. The returned text is folded into the
    /// turn as a steer. `None` declines to re-plan, and the loop continues as it would have.
    fn plan(&self, graph: &store::Graph, frontier: &Frontier) -> Option<String>;

    /// Decompose the frontier into nodes, **each carrying the files it will write** (#655).
    ///
    /// [`Self::plan`] returns prose, so a node it describes is undeclared and
    /// [`crate::graph_workers::safe_round`] serialises it ("unknown means serialise") — which is why
    /// the computed width stayed at one in practice even though the rule was correct. This is the
    /// seam that gives a node a claim at the only moment a claim can exist: its CREATING record.
    /// `Graph::apply` refuses a duplicate id and the journal has no amend, so a write set added by a
    /// later record is not representable.
    ///
    /// Defaulted to `None` on purpose: every existing implementor compiles unchanged, and a planner
    /// that does not decompose keeps today's behaviour byte for byte.
    fn decompose(&self, _graph: &store::Graph, _frontier: &Frontier) -> Option<Decomposition> {
        None
    }

    /// Whether this planner answers [`Self::decompose`] rather than [`Self::plan`].
    ///
    /// The loop asks exactly ONE of the two, so a decomposing planner spends one inference and not
    /// two. Without a capability bit the loop could not tell "this planner decomposed and declined"
    /// from "this planner only speaks prose", and would spend a second call on every decline —
    /// doubling the planner's cost on the path where it says nothing at all.
    fn decomposes(&self) -> bool {
        false
    }
}

/// One node a decomposition proposes, with the files it declares it will write.
///
/// `files` is the SAME shape `TodoWrite` already uses (#609): `None` means the plan did not say,
/// which serialises the round; `Some(empty)` is a positive claim that the node writes nothing, which
/// makes it a reader any number of peers may run beside. Keeping those two distinct is what makes
/// the dynamic width reachable at all, so it is preserved here rather than flattened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedNode {
    /// What the node is for. Becomes the node's `summary`, and the sub-agent's prompt.
    pub summary: String,
    /// Repo-relative paths this node will write, or `None` when the plan did not say.
    pub files: Option<Vec<String>>,
}

/// A planner's decomposition of the frontier into nodes, each carrying its own write set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Decomposition {
    /// The proposed nodes, in priority order.
    pub nodes: Vec<PlannedNode>,
    /// The planner's reply when it **did not** answer in the pinned schema.
    ///
    /// A schema is not a guarantee: an adapter, gateway or model that ignores `output_format` replies
    /// in prose, and that reply is still the plan an inference was spent on. Returning it here is
    /// what keeps this seam additive rather than a regression — before #655 the prose *was* the
    /// steer, so dropping it would spend an inference and fold nothing into the turn.
    pub steer: Option<String>,
}

impl Decomposition {
    /// Validate every declared write set and **demote** what cannot be represented.
    ///
    /// "The model judges, code decides": the model may name paths, and this decides which of those
    /// names is a usable claim. A node whose set fails validation becomes *undeclared* — which
    /// [`crate::graph_workers::safe_round`] serialises — and never a writer. Dropping the claim
    /// rather than widening on it is the safe direction: an unvalidated path could name a file
    /// outside the workspace, and a round that runs on such a path is a round nothing can fence.
    #[must_use]
    pub fn validated(self) -> Self {
        Self {
            nodes: self
                .nodes
                .into_iter()
                .map(|node| PlannedNode {
                    files: node.files.and_then(|files| validate_files(&files)),
                    summary: node.summary,
                })
                .collect(),
            // The fallback steer is prose the model wrote, not a path claim, so validation has
            // nothing to say about it and must not drop it — that would re-open the very hole this
            // field exists to close.
            steer: self.steer,
        }
    }

    /// The journal records that create these nodes under `goal`.
    ///
    /// One [`store::Event::Node`] per planned node — with its validated `write_set` on the CREATING
    /// record — followed by the `spawns` edge that anchors it to the goal. Ids are derived from the
    /// summary so the same decomposition replays to the same graph, which is what lets a report
    /// written before a kill be compared with the one after it.
    ///
    /// Nodes the graph **already holds** are skipped rather than re-emitted: `Graph::apply` refuses
    /// a duplicate id, and `write_through` records that a claim has to ride the first record
    /// because the journal has no amend. Skipping is what makes two planner turns asking for the
    /// same work idempotent instead of a hard error.
    #[must_use]
    pub fn to_events(&self, graph: &store::Graph, goal: &str, ts: u64) -> Vec<store::Event> {
        let mut events = Vec::with_capacity(self.nodes.len() * 2);
        for (index, node) in self.nodes.iter().enumerate() {
            let id = planned_id(&node.summary, index);
            if graph.node(&id).is_some() {
                continue;
            }
            let mut fields = serde_json::json!({
                "summary": node.summary,
                "source": "planner-decomposition",
                // #588: the brief generation this row was planned under, so a later brief can
                // supersede it by GENERATION rather than by comparing its timestamp against the
                // newest brief's instant. `Frontier::of` reads this (`graph.superseded_subtasks`).
                "brief_gen": graph.brief_gen(),
            });
            // Absent when undeclared, so the width reads it as "did not say" rather than as a
            // claim of independence.
            if let Some(files) = &node.files {
                fields["write_set"] = serde_json::json!(files);
            }
            // #641: the work kind, code-derived from the planned node's own summary and declared
            // surface. Total and pure, so a decomposition can never emit an unkinded row.
            let kind = store::SubtaskKind::assign(
                &node.summary,
                node.files.as_deref().unwrap_or(&[]),
            );
            fields["kind"] = serde_json::json!(kind.as_str());
            // #120 F1: the typed "asks for a change" flag the end-of-subtask verdict reads. Set
            // here, by code, from the same typed `kind` — so the decision site never re-derives it
            // by scanning the brief's prose (#702).
            fields["asks_for_change"] = serde_json::json!(kind.asks_for_change());
            events.push(store::Event::Node {
                id: id.clone(),
                kind: store::NodeKind::Subtask,
                ts,
                fields,
            });
            events.push(store::Event::Edge {
                from: goal.to_string(),
                to: id,
                kind: store::EdgeKind::Spawns,
            });
        }
        events
    }
}

/// The id a planned node is journaled under: stable across processes, dependency-free, and distinct
/// for two nodes that happen to share a summary.
fn planned_id(summary: &str, index: usize) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in summary.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("plan-{hash:016x}-{index}")
}

/// Validate one node's declared files, or refuse the whole claim (`None`).
///
/// The rules mirror what `TodoWrite`'s producer already enforces, so a path means the same thing
/// wherever it is declared: repo-relative (no absolute path, no `~`), no lexical escape (`..`
/// resolved without touching the filesystem), and at most the one glob form that names a discoverable
/// set — a directory subtree written `dir/**` or `dir/*`.
fn validate_files(files: &[String]) -> Option<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for raw in files {
        let path = raw.trim();
        if path.is_empty() {
            return None;
        }
        if std::path::Path::new(path).is_absolute() || path.starts_with('~') {
            return None;
        }
        // Lexical, so this decides from the declared STRING: a path a plan names need not exist yet,
        // and resolving symlinks here would make the verdict depend on the checkout's state.
        let normalised = crate::agents::normalise_relative(path)?;
        if normalised.is_empty() || normalised.starts_with("..") {
            return None;
        }
        if !is_subtree_claim(&normalised) && has_wildcard(&normalised) {
            return None;
        }
        if !out.contains(&normalised) {
            out.push(normalised);
        }
    }
    Some(out)
}

/// The characters that make a declared path a glob rather than a name.
const WILDCARD_CHARS: &[char] = &['*', '?', '[', ']', '{', '}'];

/// Whether `path` contains any glob metacharacter.
fn has_wildcard(path: &str) -> bool {
    path.contains(WILDCARD_CHARS)
}

/// Whether `path` is the ONE glob form the scheduler can compare: a trailing directory subtree,
/// written `dir/**` or `dir/*`, with no wildcard in the directory part.
///
/// Anything else (`src/*.rs`, `a?b.rs`, `{x,y}.rs`) is refused rather than approximated: the overlap
/// check decides which nodes may share a round, so a claim it cannot evaluate has to be dropped, not
/// guessed at.
fn is_subtree_claim(path: &str) -> bool {
    let dir = path
        .strip_suffix("/**")
        .or_else(|| path.strip_suffix("/*"))
        .unwrap_or_default();
    !dir.is_empty() && !has_wildcard(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn node(id: &str, kind: store::NodeKind) -> store::Event {
        store::Event::Node {
            id: id.to_string(),
            kind,
            ts: 1,
            fields: json!({"summary": id}),
        }
    }

    /// #612 observability: build a graph from events, so a test states the shape it means.
    fn graph_of(events: &[store::Event]) -> store::Graph {
        let mut graph = store::Graph::default();
        for event in events {
            graph.apply(event).expect("apply");
        }
        graph
    }

    /// One goal with `ready` **in-flight** subtasks (and `blocked` blocked ones), all spawned off
    /// it.
    ///
    /// A ready subtask is written `running`, because that is what [`Frontier::of`] counts: a
    /// `running` row is claimed work competing for the next turn, while an `open` row is queued
    /// behind it. A serial TODO list is exactly one `running` row plus its queue.
    fn goal_with(ready: &[&str], blocked: &[&str]) -> store::Graph {
        let mut events = vec![node("goal", store::NodeKind::Goal)];
        for id in ready.iter().copied() {
            events.push(node(id, store::NodeKind::Subtask));
            events.push(edge("goal", id, store::EdgeKind::Spawns));
            events.push(store::Event::State {
                id: id.to_string(),
                state: store::NodeState::Running,
                ts: 2,
            });
        }
        for id in blocked.iter().copied() {
            events.push(node(id, store::NodeKind::Subtask));
            events.push(edge("goal", id, store::EdgeKind::Spawns));
            events.push(store::Event::State {
                id: id.to_string(),
                state: store::NodeState::Blocked,
                ts: 2,
            });
        }
        graph_of(&events)
    }

    fn armed_gate() -> PlanGate {
        PlanGate::new(PlannerSettings { planner: true })
    }

    /// Drive one evaluation through the reported path, requesting it first so the debounce is due
    /// (the loop's own drive does the same, `agent.rs::apply_planner_split`).
    fn evaluate_once(gate: &mut PlanGate, graph: &store::Graph) -> Evaluation {
        let now = Instant::now();
        gate.request_evaluation(now);
        gate.evaluate_reporting(graph, CheapGuards::default(), now)
    }

    #[test]
    fn a_branching_frontier_reports_the_frontier_branch_trigger() {
        let graph = goal_with(&["a", "b"], &[]);
        let mut gate = armed_gate();
        let evaluation = evaluate_once(&mut gate, &graph);
        assert_eq!(evaluation.decision, Decision::Planner);
        assert_eq!(
            evaluation.trigger,
            Some(Trigger::FrontierBranch),
            "two ready subtasks is the `frontier_branch` case"
        );
        assert_eq!(evaluation.ready, 2, "the ready subtask count is reported");
        assert_eq!(evaluation.stalled, 0);
        assert!(!evaluation.stagnation_raised, "nothing stagnated here");
    }

    #[test]
    fn a_stalled_subtask_reports_the_blocked_trigger() {
        // One in-progress subtask plus one blocked: the frontier branches (a blocked row cannot
        // be executed and will not go away), and the trigger names the stall rather than the
        // branch.
        let graph = goal_with(&["a"], &["stuck"]);
        let mut gate = armed_gate();
        let evaluation = evaluate_once(&mut gate, &graph);
        assert_eq!(evaluation.decision, Decision::Planner);
        assert_eq!(
            evaluation.trigger,
            Some(Trigger::Blocked),
            "a blocked subtask is the `blocked` trigger, not a plain branch"
        );
        assert_eq!(evaluation.ready, 1);
        assert_eq!(evaluation.stalled, 1, "the stalled count is reported");
    }

    #[test]
    fn a_linear_frontier_collapses_and_reports_no_trigger() {
        let graph = goal_with(&["only"], &[]);
        let mut gate = armed_gate();
        let evaluation = evaluate_once(&mut gate, &graph);
        assert_eq!(evaluation.decision, Decision::Collapse);
        assert_eq!(
            evaluation.trigger, None,
            "no inference is committed, so there is nothing to attribute"
        );
        assert_eq!(evaluation.ready, 1);
    }

    /// #877: an arriving message plans even where the frontier collapses — that collapse is the
    /// defect, since a fresh brief has no subtasks and so can never branch.
    #[test]
    fn an_arrival_plans_a_frontier_that_would_otherwise_collapse() {
        // A fresh brief: the goal exists, nothing is running yet.
        let graph = goal_with(&[], &[]);
        let mut gate = armed_gate();
        let now = Instant::now();
        gate.request_evaluation(now);
        gate.arm_arrival();
        let evaluation = gate.evaluate_reporting(&graph, CheapGuards::default(), now);
        assert_eq!(
            evaluation.decision,
            Decision::Planner,
            "an arrival must spend the inference the linear frontier would have refused"
        );
        assert_eq!(
            evaluation.trigger,
            Some(Trigger::Arrival),
            "the spend is attributed to the arrival, not to the silent frontier"
        );
    }

    /// #877: at most once per arriving message — the latch is consumed by the evaluation, so a
    /// later loop iteration cannot re-plan the same brief (#611's loop with a new name).
    #[test]
    fn an_arrival_fires_once_and_the_next_evaluation_collapses_again() {
        let graph = goal_with(&[], &[]);
        let mut gate = armed_gate();
        let now = Instant::now();
        gate.request_evaluation(now);
        gate.arm_arrival();
        assert_eq!(
            gate.evaluate_reporting(&graph, CheapGuards::default(), now)
                .decision,
            Decision::Planner
        );
        // The debounce clears its write on a due call, so the second evaluation is requested
        // again the way the loop's own drive requests one.
        gate.request_evaluation(now);
        let second = gate.evaluate_reporting(&graph, CheapGuards::default(), now);
        assert_eq!(
            second.decision,
            Decision::Collapse,
            "the arrival was spent; the frontier alone decides again"
        );
        assert_eq!(second.trigger, None);
    }

    /// The gates stay authoritative: an arrival on a planner that is off spends nothing.
    #[test]
    fn an_arrival_does_not_override_a_disabled_planner() {
        let graph = goal_with(&[], &[]);
        let mut gate = PlanGate::new(PlannerSettings { planner: false });
        let now = Instant::now();
        gate.request_evaluation(now);
        gate.arm_arrival();
        let evaluation = gate.evaluate_reporting(&graph, CheapGuards::default(), now);
        assert_eq!(evaluation.decision, Decision::Skip);
        assert_eq!(evaluation.trigger, None);
    }

    /// #877 acceptance 3: a follow-up mid-plan must not decompose work already in flight — one
    /// running subtask is a plan being worked, so the arrival leaves the collapse alone.
    #[test]
    fn an_arrival_does_not_re_decompose_work_already_in_flight() {
        let graph = goal_with(&["only"], &[]);
        let mut gate = armed_gate();
        let now = Instant::now();
        gate.request_evaluation(now);
        gate.arm_arrival();
        let evaluation = gate.evaluate_reporting(&graph, CheapGuards::default(), now);
        assert_eq!(
            evaluation.decision,
            Decision::Collapse,
            "a subtask is already running, so the plan exists and a follow-up only re-plans"
        );
        assert_eq!(evaluation.trigger, None);
    }

    /// Arrival wins the attribution outright: it is why the evaluation was requested, so naming a
    /// branch or a stagnation that also happens to hold hides the trigger a fresh-brief count is
    /// looking for.
    #[test]
    fn arrival_outranks_the_other_triggers() {
        let branching = Frontier {
            ready_by_goal: [("g".to_string(), 2)].into_iter().collect(),
            settled: 0,
        };
        assert_eq!(
            trigger_for(&branching, Stagnation::Repeating, true),
            Some(Trigger::Arrival)
        );
        assert_eq!(
            trigger_for(&branching, Stagnation::Progressing, true),
            Some(Trigger::Arrival)
        );
        assert_eq!(
            trigger_for(&branching, Stagnation::Repeating, false),
            Some(Trigger::Stagnation),
            "without an arrival the old precedence stands"
        );
    }

    #[test]
    fn a_disabled_planner_skips_and_reports_no_trigger() {
        let graph = goal_with(&["a", "b"], &[]);
        // OFF named explicitly, not via `default()`: since #609 the install default is ON, so this
        // arm has to construct the opt-out it is about or it would test the armed path by mistake.
        let mut gate = PlanGate::new(PlannerSettings { planner: false });
        let evaluation = evaluate_once(&mut gate, &graph);
        assert_eq!(evaluation.decision, Decision::Skip);
        assert_eq!(
            evaluation.trigger, None,
            "a disabled planner must not report a trigger: it never evaluated the frontier"
        );
    }

    #[test]
    fn a_repeating_action_reports_the_stagnation_trigger() {
        // #606: the ruler is the newest completed ROUND (its `(name, args)`), not the subtask
        // summary text. A gate that never receives evidence has `last_round: None`, which reads as
        // *no observation* (§4.1 counter-example 2), so it can never reach `Repeating` — the
        // evidence below is what makes this a repeat rather than an absence.
        let graph = goal_with(&["a"], &[]);
        let mut gate =
            armed_gate().with_stagnation_settings(StagnationSettings { stagnation: true });
        gate.set_evidence(ActionEvidence {
            last_round: Some("Bash cargo test".to_string()),
            distinct_observations: 1,
        });
        let mut last = None;
        for _ in 0..STAGNATION_REPEATS {
            last = Some(evaluate_once(&mut gate, &graph));
        }
        let evaluation = last.expect("three observations were driven");
        assert_eq!(evaluation.decision, Decision::Planner);
        assert_eq!(
            evaluation.trigger,
            Some(Trigger::Stagnation),
            "a repeating action forces the inference and names itself as the trigger"
        );
        assert!(evaluation.stagnation_raised);
    }

    #[test]
    fn the_stagnation_transition_is_reported_once_not_every_evaluation() {
        let graph = goal_with(&["a"], &[]);
        // #606: the switch is ON so the signal reaches `decide` at all, and the same round is fed
        // every evaluation so the detector has a repeat to find.
        let mut gate =
            armed_gate().with_stagnation_settings(StagnationSettings { stagnation: true });
        gate.set_evidence(ActionEvidence {
            last_round: Some("Bash cargo test".to_string()),
            distinct_observations: 1,
        });
        let mut raised = Vec::new();
        for _ in 0..(STAGNATION_REPEATS + 2) {
            raised.push(evaluate_once(&mut gate, &graph).stagnation_raised);
        }
        assert_eq!(
            raised,
            vec![false, false, true, false, false],
            "the transition is one event; the steady state is not repeated as an event"
        );
    }

    #[test]
    fn the_reported_evaluation_agrees_with_evaluate() {
        // The reported path must not become a second decision: for the same graph and gate order,
        // `evaluate` and `evaluate_reporting` return the same `Decision`.
        let graph = goal_with(&["a", "b"], &[]);
        let mut plain = armed_gate();
        let mut reported = armed_gate();
        let now = Instant::now();
        plain.request_evaluation(now);
        reported.request_evaluation(now);
        assert_eq!(
            plain.evaluate(&graph, CheapGuards::default(), now),
            reported
                .evaluate_reporting(&graph, CheapGuards::default(), now)
                .decision,
        );
    }

    fn edge(from: &str, to: &str, kind: store::EdgeKind) -> store::Event {
        store::Event::Edge {
            from: from.to_string(),
            to: to.to_string(),
            kind,
        }
    }

    fn state(id: &str, state: store::NodeState) -> store::Event {
        store::Event::State {
            id: id.to_string(),
            state,
            ts: 2,
        }
    }

    fn build(events: &[store::Event]) -> store::Graph {
        let mut graph = store::Graph::default();
        for event in events {
            graph.apply(event).expect("apply");
        }
        graph
    }

    /// #609: the graph pilot is ONE thing and it is ON. This asserts the shipped policy, which is
    /// now the pilot running unless `JACK_GRAPH` says otherwise.
    #[test]
    fn the_pilot_is_on_when_nothing_is_set() {
        assert!(PlannerSettings::install_default().planner);
        let unset = PlannerSettings::from_get(|_| None);
        assert!(unset.planner, "unset must be ON, not OFF");
    }

    /// `JACK_GRAPH` alone decides, and every falsy spelling is off — the same vocabulary the rest
    /// of core uses.
    #[test]
    fn the_graph_switch_alone_decides_and_falsy_is_off() {
        for value in ["0", "false", "no", "off", "disabled", "", "  "] {
            let switch = GraphSwitch::from_get(|k| (k == GRAPH_SWITCH).then(|| value.to_string()));
            assert!(!switch.enabled, "{value:?} must read as off");
            assert!(
                switch.notes.is_empty(),
                "the product knob is not deprecated"
            );
        }
        for value in ["1", "true", "yes", "on"] {
            let switch = GraphSwitch::from_get(|k| (k == GRAPH_SWITCH).then(|| value.to_string()));
            assert!(switch.enabled, "{value:?} must read as on");
        }
    }

    /// The deprecated aliases can only ever **subtract**: a falsy one turns the whole pilot off and
    /// says so, and a truthy one changes nothing because it is already on.
    #[test]
    fn a_falsy_deprecated_alias_turns_the_pilot_off_with_a_note() {
        for alias in [PLANNER_ALIAS, WORKERS_ALIAS] {
            let switch = GraphSwitch::from_get(|k| (k == alias).then(|| "0".to_string()));
            assert!(!switch.enabled, "{alias}=0 must turn the pilot off");
            assert_eq!(switch.notes.len(), 1, "one note, naming the alias");
            assert!(
                switch.notes[0].contains(alias),
                "the note must name the variable it interpreted: {:?}",
                switch.notes
            );
            // A truthy alias is not a way to turn the pilot ON; it is already on.
            let on = GraphSwitch::from_get(|k| (k == alias).then(|| "1".to_string()));
            assert!(on.enabled, "{alias}=1 leaves it on");
            assert_eq!(on.notes.len(), 1, "still reported as deprecated");
        }
    }

    /// The invariant #609 exists for: no environment can leave the planner on and the workers off,
    /// or the reverse. An explicit `JACK_GRAPH` wins outright and the aliases are reported, so a
    /// leftover `JACK_GRAPH_PLANNER=0` cannot contradict a deliberate `JACK_GRAPH=1`.
    #[test]
    fn no_environment_splits_the_pilot() {
        let both = |graph: Option<&str>, old: Option<&str>| {
            GraphSwitch::from_get(|k| match k {
                GRAPH_SWITCH => graph.map(str::to_string),
                PLANNER_ALIAS | WORKERS_ALIAS => old.map(str::to_string),
                _ => None,
            })
        };
        // The product knob wins, and the contradiction is reported rather than obeyed.
        let on = both(Some("1"), Some("0"));
        assert!(on.enabled, "JACK_GRAPH=1 must win over a falsy alias");
        assert_eq!(on.notes.len(), 2, "both aliases are called out");
        let off = both(Some("0"), Some("1"));
        assert!(!off.enabled, "JACK_GRAPH=0 must win over a truthy alias");
        // Nothing set is the shipped default, and it is a single state: one boolean, both halves.
        let unset = both(None, None);
        assert!(unset.enabled);
        assert!(unset.notes.is_empty(), "the ordinary case says nothing");
    }

    /// §3 step 1: a burst of writes coalesces into ONE evaluation.
    #[test]
    fn a_burst_of_writes_debounces_into_one_evaluation() {
        let mut debounce = Debounce::new(DEBOUNCE);
        let start = Instant::now();
        for i in 0..10 {
            debounce.note_write(start + Duration::from_millis(i * 50));
        }
        // Still inside the quiet window after the last write.
        assert!(!debounce.due(start + Duration::from_millis(450 + 799)));
        // The window passes: the burst is evaluated exactly once.
        assert!(debounce.due(start + Duration::from_millis(450 + 800)));
        assert!(!debounce.due(start + Duration::from_millis(450 + 900)));
        assert!(!debounce.pending());
        // A new write starts a new burst.
        debounce.note_write(start + Duration::from_millis(5000));
        assert!(debounce.pending());
        assert!(debounce.due(start + Duration::from_millis(5800)));
    }

    /// A second change inside the window restarts it — the evaluation waits for quiet, not for the
    /// first write's deadline.
    #[test]
    fn a_late_write_restarts_the_settling_window() {
        let mut debounce = Debounce::new(DEBOUNCE);
        let start = Instant::now();
        debounce.note_write(start);
        debounce.note_write(start + Duration::from_millis(700));
        assert!(
            !debounce.due(start + Duration::from_millis(900)),
            "not quiet yet"
        );
        assert!(debounce.due(start + Duration::from_millis(1500)));
    }

    /// Nothing written, nothing due.
    #[test]
    fn an_empty_debounce_never_fires() {
        let mut debounce = Debounce::new(DEBOUNCE);
        assert!(!debounce.due(Instant::now()));
    }

    /// §3 step 2: the guards settle it in pure code, before any model call.
    #[test]
    fn a_guard_short_circuits_the_evaluation() {
        let frontier = Frontier {
            ready_by_goal: [("g".to_string(), 5)].into_iter().collect(),
            settled: 0,
        };
        assert!(CheapGuards {
            paused_or_terminal: true,
            budget_exhausted: false
        }
        .short_circuits());
        assert!(CheapGuards {
            paused_or_terminal: false,
            budget_exhausted: true
        }
        .short_circuits());
        assert!(!CheapGuards::default().short_circuits());
        // A branchy frontier still skips when a guard fires.
        assert_eq!(
            decide(
                true,
                CheapGuards {
                    paused_or_terminal: true,
                    budget_exhausted: false
                },
                false,
                &frontier,
                Stagnation::Progressing
            ),
            Decision::Skip
        );
    }

    /// §3 step 2: the quiet-check drops a change that moved no goal.
    #[test]
    fn the_quiet_check_skips_a_no_op_change() {
        let goals = vec!["g1".to_string(), "g2".to_string()];
        // In flight, no goal changed → no evaluation.
        assert!(quiet_check(true, &goals, &goals));
        // A goal closed → evaluate.
        assert!(!quiet_check(true, &goals, &["g1".to_string()]));
        // Nothing in flight → the change is real work to pick up.
        assert!(!quiet_check(false, &goals, &goals));
        assert_eq!(
            decide(
                true,
                CheapGuards::default(),
                true,
                &Frontier::default(),
                Stagnation::Progressing
            ),
            Decision::Skip
        );
    }

    /// §3's acceptance criterion: a planner turn fires IFF the frontier branches.
    #[test]
    fn the_split_fires_iff_the_frontier_branches() {
        let single = Frontier {
            ready_by_goal: [("g".to_string(), 1)].into_iter().collect(),
            settled: 0,
        };
        assert_eq!(
            Split::of(&single),
            Split::Collapse,
            "one goal, one ready subtask"
        );

        let two_subtasks = Frontier {
            ready_by_goal: [("g".to_string(), 2)].into_iter().collect(),
            settled: 0,
        };
        assert_eq!(Split::of(&two_subtasks), Split::Planner);

        let two_goals = Frontier {
            ready_by_goal: [("g1".to_string(), 1), ("g2".to_string(), 1)]
                .into_iter()
                .collect(),
            settled: 0,
        };
        assert_eq!(Split::of(&two_goals), Split::Planner);

        // An open goal with nothing in flight has no competing choice to plan: the worker is what
        // starts the first subtask. This used to branch, and that inverted §3's "≤1 ready subtask
        // → do NOT spin a separate planner" — while `ModelPlanner` declined the call for free, so
        // the spend bound never advanced. Pinned here so the loop cannot come back.
        let undecomposed = Frontier {
            ready_by_goal: [("g".to_string(), 0)].into_iter().collect(),
            settled: 0,
        };
        assert_eq!(
            Split::of(&undecomposed),
            Split::Collapse,
            "nothing in flight is not a branch: it is work the worker has not started"
        );

        // No frontier at all (everything done) is not a branch.
        assert_eq!(Split::of(&Frontier::default()), Split::Collapse);
    }

    /// The frontier is read off the graph: it counts subtasks that are **in flight**, and only on
    /// unsatisfied goals.
    ///
    /// The regression this pins is the serial-chain one: a queued (`open`) subtask is work, but it
    /// is not competing for the next turn, so it must not inflate the frontier. That is what made a
    /// flat `TodoWrite` list look like a branch.
    #[test]
    fn the_frontier_counts_in_flight_subtasks_on_open_goals() {
        let graph = build(&[
            node("g", store::NodeKind::Goal),
            node("s1", store::NodeKind::Subtask),
            node("s2", store::NodeKind::Subtask),
            edge("g", "s1", store::EdgeKind::Spawns),
            edge("g", "s2", store::EdgeKind::Spawns),
            state("s1", store::NodeState::Running),
            state("s2", store::NodeState::Done),
        ]);
        let frontier = Frontier::of(&graph);
        assert_eq!(
            frontier.ready_by_goal.get("g"),
            Some(&1),
            "s1 is in flight; s2 is done"
        );
        assert_eq!(Split::of(&frontier), Split::Collapse);
    }

    /// The serial-chain case, stated on the graph rather than on a hand-built `Frontier`: one goal,
    /// many queued subtasks, exactly one in flight — a `TodoWrite` list as the tool actually writes
    /// it ("Exactly ONE task must be in_progress at any time") — collapses to the worker inference.
    #[test]
    fn a_serial_chain_of_queued_subtasks_collapses() {
        let mut events = vec![node("g", store::NodeKind::Goal)];
        for id in ["a", "b", "c", "d", "e"] {
            events.push(node(id, store::NodeKind::Subtask));
            events.push(edge("g", id, store::EdgeKind::Spawns));
        }
        // The one row the model is working; the rest are queued behind it.
        events.push(state("a", store::NodeState::Running));
        let frontier = Frontier::of(&graph_of(&events));
        assert_eq!(
            frontier.ready_by_goal.get("g"),
            Some(&1),
            "four queued rows are not four competing choices"
        );
        assert_eq!(
            Split::of(&frontier),
            Split::Collapse,
            "a serial chain spends no planner inference (#611 note 33216)"
        );
    }

    /// #581: a resumed session's stale rows from an earlier brief must not branch the frontier.
    ///
    /// The incident's debug log read `jack-planner: inference trigger=blocked ready=0 stalled=10`
    /// and still ran a planner inference, which dispatched three workers on a closed issue. Ten
    /// rows left `exhausted` by an earlier plan were counted into `settled`, so `stalled()` was 10
    /// while `ready` was 0, and `branches()` is `ready > 1 || stalled > 0`.
    ///
    /// With the brief arriving after every row, those rows belong to another task: the frontier
    /// must be empty and the split `Collapse`. The pool already refuses to dispatch them
    /// (`graph_workers::stale_filtered`) and still keys that on the timestamp rule.
    ///
    /// #588: the frontier now keys staleness on the brief GENERATION, not on a comparison of each
    /// row's timestamp against the newest brief's instant (`Graph::superseded_subtasks`). A row's
    /// instant says nothing on its own — every armed run's FIRST brief is written at session start
    /// by `quarantine_superseded`, so rows that predate any brief were being read as an earlier
    /// brief's work and filtered out of an ordinary fixture's frontier. This arm's rows carry
    /// `brief_gen: 1` while the journal's SECOND `brief` record advances the generation to 2, so all
    /// ten are still stale. The assertions below are unchanged; only the predicate they exercise
    /// moved.
    #[test]
    fn stale_exhausted_rows_from_an_earlier_brief_do_not_branch_the_frontier() {
        let mut events = vec![node("g", store::NodeKind::Goal)];
        for id in ["p0", "p1", "p2", "p3", "p4", "p5", "p6", "p7", "p8", "p9"] {
            // #588: a row now carries the brief GENERATION it was planned under, so a later brief
            // supersedes it by generation rather than by its timestamp. These are the first brief's
            // rows, which is what makes the frontier below see them as another task's work.
            events.push(store::Event::Node {
                id: id.to_string(),
                kind: store::NodeKind::Subtask,
                ts: 1,
                fields: serde_json::json!({ "summary": id, "brief_gen": 1 }),
            });
            events.push(edge("g", id, store::EdgeKind::Spawns));
            events.push(store::Event::State {
                id: id.to_string(),
                state: store::NodeState::Exhausted,
                ts: 2,
            });
        }
        // The operator's new brief arrives after the stale rows. Two arrivals so the generation
        // advances past the one the rows were planned under — a single arrival cannot say a row
        // belonged to an earlier brief, because nothing preceded it to be superseded.
        events.push(store::Event::Brief { ts: 100 });
        events.push(store::Event::Brief { ts: 200 });
        let graph = graph_of(&events);
        assert_eq!(graph.brief_ms(), 200, "the brief is recorded on the graph");
        assert_eq!(graph.brief_gen(), 2, "and it is the second arrival");
        assert_eq!(
            graph.stale_subtasks_for(100).len(),
            10,
            "all ten rows are stale"
        );

        let frontier = Frontier::of(&graph);
        assert_eq!(
            frontier.ready_total(),
            0,
            "no row is in flight for the current brief"
        );
        assert_eq!(
            frontier.stalled(),
            0,
            "ten stale exhausted rows are not a stalled frontier (#581)"
        );
        assert_eq!(
            Split::of(&frontier),
            Split::Collapse,
            "a resumed session's stale rows spend no planner inference"
        );
    }

    /// #581 control: the filter is on BRIEF age, not on the row's own state. A row the operator
    /// deliberately re-opened after the brief is live again, so the fix cannot be "ignore exhausted
    /// rows".
    #[test]
    fn a_row_resumed_after_the_brief_is_still_a_frontier() {
        let graph = graph_of(&[
            node("g", store::NodeKind::Goal),
            node("s1", store::NodeKind::Subtask),
            edge("g", "s1", store::EdgeKind::Spawns),
            store::Event::State {
                id: "s1".to_string(),
                state: store::NodeState::Running,
                ts: 200,
            },
            store::Event::Brief { ts: 100 },
        ]);
        assert!(
            graph.stale_subtasks_for(100).is_empty(),
            "a row touched after the brief is not stale"
        );
        let frontier = Frontier::of(&graph);
        assert_eq!(frontier.ready_total(), 1);
        assert_eq!(Split::of(&frontier), Split::Collapse);
    }

    /// #581: with no brief recorded (a graph written before #276), the frontier is exactly what it
    /// was — an exhausted row still counts as stalled, or `branches()` would lose its only arm.
    #[test]
    fn without_a_brief_an_exhausted_row_still_counts_as_stalled() {
        let graph = graph_of(&[
            node("g", store::NodeKind::Goal),
            node("s1", store::NodeKind::Subtask),
            edge("g", "s1", store::EdgeKind::Spawns),
            store::Event::State {
                id: "s1".to_string(),
                state: store::NodeState::Exhausted,
                ts: 2,
            },
        ]);
        assert_eq!(graph.brief_ms(), 0, "no brief record");
        let frontier = Frontier::of(&graph);
        assert_eq!(
            frontier.stalled(),
            1,
            "an unarmed graph keeps the stalled count it always had"
        );
        assert!(frontier.branches());
    }

    /// A finished goal contributes nothing, even with work still open under it.
    #[test]
    fn a_finished_goal_is_not_a_frontier() {
        let graph = build(&[
            node("g", store::NodeKind::Goal),
            node("s1", store::NodeKind::Subtask),
            edge("g", "s1", store::EdgeKind::Spawns),
            state("s1", store::NodeState::Running),
            state("g", store::NodeState::Done),
        ]);
        assert!(Frontier::of(&graph).ready_by_goal.is_empty());
    }

    /// §6's criterion on the **action ruler** (§4.1), the positive arm: a round re-issued verbatim
    /// for [`STAGNATION_REPEATS`] rounds with no new distinct observation between raises
    /// `Repeating`.
    ///
    /// The identity is the progress ledger's round, not the subtask summary text — this is the
    /// substitution #606 makes, and the reason a loop that rewords its todo while re-running the
    /// same command (§4.1 counter-example 3) is now visible.
    #[test]
    fn three_identical_rounds_with_no_new_observation_raise_stagnation() {
        let mut detector = StagnationDetector::new();
        let round = "Bash cargo test --all";
        // One observation exists and never rises: the same round, the same answer back.
        assert_eq!(detector.observe(Some(round), 1), Stagnation::Progressing);
        assert_eq!(detector.observe(Some(round), 1), Stagnation::Progressing);
        assert_eq!(detector.observe(Some(round), 1), Stagnation::Repeating);
        assert_eq!(detector.repeats(), STAGNATION_REPEATS);
    }

    /// Negative (a): the same round replayed but with a NEW distinct observation between is
    /// progress, not a loop — the model learned something it did not know, so the run restarts.
    /// This must hold for **any** count, which is why the rise is what resets rather than a
    /// threshold on it.
    #[test]
    fn a_new_distinct_observation_between_identical_rounds_stays_progressing() {
        let mut detector = StagnationDetector::new();
        let round = "Bash cargo test --all";
        for observations in 1..=(STAGNATION_REPEATS + 3) {
            assert_eq!(
                detector.observe(Some(round), observations),
                Stagnation::Progressing,
                "observation {observations} rose, so the run restarts"
            );
        }
    }

    /// Negative (b): an honest retry after an infrastructure fault replays the same round, but the
    /// result finally differs — a new distinct observation — so it never stagnates. This is §4.1's
    /// counter-example 1, the 15 `HTTP 500` trials, and the arm §6.1 found unrepresentable when the
    /// evidence counter was the graph's node count (permanently 0 on the default path).
    #[test]
    fn an_honest_retry_after_a_provider_fault_never_stagnates() {
        let mut detector = StagnationDetector::new();
        let round = "Bash cargo build";
        // The first attempt fails with the provider fault; each retry returns a different answer.
        for observations in 1..=(STAGNATION_REPEATS + 2) {
            assert_eq!(
                detector.observe(Some(round), observations),
                Stagnation::Progressing,
                "the retry returned a new result, so the count rose"
            );
        }
    }

    /// Negative (c): fewer repeats than the threshold stay silent.
    #[test]
    fn fewer_than_the_threshold_never_stagnates() {
        let mut detector = StagnationDetector::new();
        detector.observe(Some("Bash git status"), 0);
        assert_eq!(
            detector.observe(Some("Bash git status"), 0),
            Stagnation::Progressing
        );
        assert!(
            detector.repeats() < STAGNATION_REPEATS,
            "two runs is below the threshold"
        );
    }

    /// Negative (d): no round completed an action clears the run. This is the `compile-compcert`
    /// shape (§4.1 counter-example 2) — one 2400 s command in flight, nothing to repeat — and it
    /// must read as *no observation*, never as a repeat of the round before it.
    #[test]
    fn no_completed_round_clears_the_run() {
        let mut detector = StagnationDetector::new();
        detector.observe(Some("Bash make"), 0);
        detector.observe(Some("Bash make"), 0);
        assert_eq!(detector.observe(None, 0), Stagnation::Progressing);
        assert_eq!(detector.repeats(), 0);
    }

    /// Two genuinely different rounds are not one round repeated — the reverse direction of §4.1
    /// counter-example 3, and why the observable is `(name, args)` rather than the summary.
    #[test]
    fn a_different_round_starts_a_fresh_run() {
        let mut detector = StagnationDetector::new();
        detector.observe(Some("Bash cargo test"), 0);
        detector.observe(Some("Bash cargo test"), 0);
        assert_eq!(
            detector.observe(Some("Bash cargo build"), 0),
            Stagnation::Progressing
        );
        assert_eq!(detector.repeats(), 1);
    }

    /// #606: the switch is **ON** when nothing is set (#76), on every unrecognised value, and only
    /// an explicit falsy spelling opts out.
    #[test]
    fn the_stagnation_switch_is_on_unless_opted_out() {
        assert!(StagnationSettings::install_default().stagnation);
        assert!(
            StagnationSettings::from_get(|_| None).stagnation,
            "unset must be ON"
        );
        for value in ["0", "false", "no", "off"] {
            let settings = StagnationSettings::from_get(|_| Some(value.to_string()));
            assert!(!settings.stagnation, "{value:?} must read as off");
        }
        // Empty, blank and every unrecognised word stay ON, exactly like unset (#76).
        for value in ["1", "true", "yes", "on", "nonsense", "disabled", "", "  "] {
            let settings = StagnationSettings::from_get(|_| Some(value.to_string()));
            assert!(settings.stagnation, "{value:?} must read as on");
        }
    }

    /// A disabled planner never claims a split it will not act on.
    #[test]
    fn a_disabled_planner_always_skips() {
        let branchy = Frontier {
            ready_by_goal: [("g".to_string(), 9)].into_iter().collect(),
            settled: 0,
        };
        assert_eq!(
            decide(
                false,
                CheapGuards::default(),
                false,
                &branchy,
                Stagnation::Progressing
            ),
            Decision::Skip
        );
        assert_eq!(
            decide(
                true,
                CheapGuards::default(),
                false,
                &branchy,
                Stagnation::Progressing
            ),
            Decision::Planner
        );
    }

    /// §3: a subtask that came back `blocked` is precisely the case a planner must re-plan around.
    /// It is not executable, so it must NOT be counted as ready — the bug this pins is a blocked
    /// subtask collapsing the frontier to the worker inference.
    #[test]
    fn a_blocked_subtask_branches_the_frontier() {
        let graph = build(&[
            node("g", store::NodeKind::Goal),
            node("s1", store::NodeKind::Subtask),
            edge("g", "s1", store::EdgeKind::Spawns),
            state("s1", store::NodeState::Blocked),
        ]);
        let frontier = Frontier::of(&graph);
        assert_eq!(frontier.stalled(), 1, "blocked is stalled, not ready");
        assert_eq!(
            frontier.ready_by_goal.get("g"),
            Some(&0),
            "a blocked subtask is not ready work"
        );
        assert_eq!(Split::of(&frontier), Split::Planner);
    }

    /// §6: a repeating summary forces a planner inference even when the frontier would collapse
    /// to a single worker turn — that is the silent loop the detector exists to break.
    #[test]
    fn stagnation_forces_a_planner_turn_on_a_collapsed_frontier() {
        let collapsed = Frontier {
            ready_by_goal: [("g".to_string(), 1)].into_iter().collect(),
            settled: 0,
        };
        assert_eq!(
            decide(
                true,
                CheapGuards::default(),
                false,
                &collapsed,
                Stagnation::Progressing
            ),
            Decision::Collapse,
            "not stagnating: one inference"
        );
        assert_eq!(
            decide(
                true,
                CheapGuards::default(),
                false,
                &collapsed,
                Stagnation::Repeating
            ),
            Decision::Planner,
            "stagnating: re-plan instead of repeating the worker turn"
        );
    }

    /// The trigger set from §3 exactly: planner iff the frontier branches, a subtask is stalled,
    /// or the loop is stagnating — and never when the switch is off.
    #[test]
    fn every_trigger_fires_only_with_the_switch_on() {
        let single_branch = Frontier {
            ready_by_goal: [("g".to_string(), 2)].into_iter().collect(),
            settled: 0,
        };
        let stalled = Frontier {
            ready_by_goal: BTreeMap::new(),
            settled: 1,
        };
        let flat = Frontier::default();
        for (frontier, stagnation, expected) in [
            (&single_branch, Stagnation::Progressing, Decision::Planner),
            (&stalled, Stagnation::Progressing, Decision::Planner),
            (&flat, Stagnation::Repeating, Decision::Planner),
            (&flat, Stagnation::Progressing, Decision::Collapse),
        ] {
            assert_eq!(
                decide(true, CheapGuards::default(), false, frontier, stagnation),
                expected,
                "switch on"
            );
            assert_eq!(
                decide(false, CheapGuards::default(), false, frontier, stagnation),
                Decision::Skip,
                "switch off must never spend an inference"
            );
        }
    }

    /// The gate the loop holds: OFF means OFF, whatever the graph looks like.
    #[test]
    fn an_off_gate_never_evaluates() {
        let graph = build(&[
            node("g", store::NodeKind::Goal),
            node("s1", store::NodeKind::Subtask),
            node("s2", store::NodeKind::Subtask),
            edge("g", "s1", store::EdgeKind::Spawns),
            edge("g", "s2", store::EdgeKind::Spawns),
        ]);
        // OFF named explicitly: `install_default()` is ON since #609, so the gate under test has to
        // be constructed in the state the test is about.
        let mut gate = PlanGate::new(PlannerSettings { planner: false });
        assert!(!gate.enabled());
        gate.note_write(Instant::now());
        assert_eq!(
            gate.evaluate(&graph, CheapGuards::default(), Instant::now()),
            Decision::Skip
        );
    }

    /// §3 step 1 at the gate: a burst of writes is ONE evaluation, not one per write.
    #[test]
    fn a_burst_is_one_evaluation_at_the_gate() {
        let graph = build(&[
            node("g", store::NodeKind::Goal),
            node("s1", store::NodeKind::Subtask),
            node("s2", store::NodeKind::Subtask),
            edge("g", "s1", store::EdgeKind::Spawns),
            edge("g", "s2", store::EdgeKind::Spawns),
            // Both in progress, so the frontier genuinely branches and the burst is what the
            // assertion below isolates. Queued rows would collapse for an unrelated reason and the
            // coalescing would never be exercised.
            state("s1", store::NodeState::Running),
            state("s2", store::NodeState::Running),
        ]);
        let mut gate = PlanGate::new(PlannerSettings { planner: true });
        let start = Instant::now();
        for i in 0..10 {
            gate.note_write(start + Duration::from_millis(i * 50));
        }
        // Still settling: every call inside the window skips, however many there are.
        for offset in [100u64, 200, 300, 440] {
            assert_eq!(
                gate.evaluate(
                    &graph,
                    CheapGuards::default(),
                    start + Duration::from_millis(offset)
                ),
                Decision::Skip
            );
        }
        // Quiet: exactly one evaluation fires, and the next call is a no-op again.
        assert_eq!(
            gate.evaluate(
                &graph,
                CheapGuards::default(),
                start + Duration::from_millis(450 + 800)
            ),
            Decision::Planner,
            "two ready subtasks branch"
        );
        assert_eq!(
            gate.evaluate(
                &graph,
                CheapGuards::default(),
                start + Duration::from_millis(450 + 900)
            ),
            Decision::Skip,
            "the burst was consumed"
        );
    }

    /// §3 step 2 at the gate: in flight with no goal change is a no-op skip.
    #[test]
    fn the_gate_skips_when_in_flight_and_no_goal_changed() {
        let graph = build(&[
            node("g", store::NodeKind::Goal),
            node("s1", store::NodeKind::Subtask),
            node("s2", store::NodeKind::Subtask),
            edge("g", "s1", store::EdgeKind::Spawns),
            edge("g", "s2", store::EdgeKind::Spawns),
            // In progress, so the frontier branches and the FIRST evaluation below can be
            // `Planner` — otherwise the skip assertion would be satisfied by a collapse and the
            // quiet-check would never be exercised.
            state("s1", store::NodeState::Running),
            state("s2", store::NodeState::Running),
        ]);
        let mut gate = PlanGate::new(PlannerSettings { planner: true });
        let t0 = Instant::now();
        gate.note_write(t0);
        // First evaluation learns the fingerprint and branches.
        assert_eq!(
            gate.evaluate(&graph, CheapGuards::default(), t0 + DEBOUNCE),
            Decision::Planner
        );
        // A second write with the SAME open goals while a worker is in flight is a no-op.
        gate.set_in_flight(true);
        gate.note_write(t0 + Duration::from_millis(2000));
        assert_eq!(
            gate.evaluate(
                &graph,
                CheapGuards::default(),
                t0 + Duration::from_millis(2800)
            ),
            Decision::Skip
        );
    }

    /// #611 regression: trigger 2 (§3) must survive the quiet-check.
    ///
    /// A `blocked` subtask adds no new open goal, so the fingerprint is unchanged on the second
    /// evaluation — which is exactly the state the quiet-check suppresses *when a worker turn is in
    /// flight*. With nothing in flight (the loop's real state at the top of a turn) the second
    /// evaluation must still return `Planner`.
    ///
    /// **What this test does NOT prove.** It was written to pin the `agent.rs` call site, and it
    /// does not: the negative control (reverting that call site to `set_in_flight(true)`) leaves
    /// this test green, because the test supplies its own in-flight state. It pins [`decide`]'s
    /// contract under `in_flight = false`; the call site needs an agent-level test.
    #[test]
    fn a_stalled_subtask_fires_through_the_gate_with_nothing_in_flight() {
        let graph = build(&[
            node("g", store::NodeKind::Goal),
            node("s1", store::NodeKind::Subtask),
            edge("g", "s1", store::EdgeKind::Spawns),
            state("s1", store::NodeState::Blocked),
        ]);
        let mut gate = PlanGate::new(PlannerSettings { planner: true });
        let t0 = Instant::now();
        gate.note_write(t0);
        assert_eq!(
            gate.evaluate(&graph, CheapGuards::default(), t0 + DEBOUNCE),
            Decision::Planner,
            "a blocked subtask branches the frontier"
        );
        // Same graph: no new open goal, so the fingerprint does not move. Nothing is in flight.
        gate.set_in_flight(false);
        gate.note_write(t0 + Duration::from_millis(2000));
        assert_eq!(
            gate.evaluate(
                &graph,
                CheapGuards::default(),
                t0 + Duration::from_millis(2800)
            ),
            Decision::Planner,
            "the quiet-check must not mask a stalled subtask"
        );
    }

    /// #611 regression: trigger 3 (§6) must survive the quiet-check on an unchanged fingerprint.
    ///
    /// The repeating round is the *defining* case of "nothing new": no distinct observation is
    /// added, so the open-goal fingerprint never moves. That must still reach `Planner`, not `Skip`.
    ///
    /// **Scope, measured.** This drives `evaluate` with an explicit `note_write` before each call,
    /// so it pins what the gate does *given an evaluation*. It does NOT prove the loop ever reaches
    /// one: `PlanGate::note_change` only restarts the debounce when the graph's signature actually
    /// moves, so a **static** graph is evaluated exactly once and never again — measured at
    /// `NON_SKIP_EVALUATIONS = 1` over eight drives. See `a_static_graph_is_evaluated_only_once`
    /// for that limit pinned as its own test.
    #[test]
    fn stagnation_fires_through_the_gate_with_an_unchanged_fingerprint() {
        let graph = build(&[
            node("g", store::NodeKind::Goal),
            node("s", store::NodeKind::Subtask),
            edge("g", "s", store::EdgeKind::Spawns),
            state("s", store::NodeState::Running),
        ]);
        // #606: the signal is gated, so this test must switch it on explicitly — the gate's default
        // is OFF. That is the point of the sibling test below.
        let mut gate = PlanGate::new(PlannerSettings { planner: true })
            .with_stagnation_settings(StagnationSettings { stagnation: true });
        // The same round, the same distinct-observation count: the loop is re-running one action.
        gate.set_evidence(ActionEvidence {
            last_round: Some("Bash cargo test".to_string()),
            distinct_observations: 1,
        });
        let t0 = Instant::now();
        gate.note_write(t0);
        let mut seen = Vec::new();
        for n in 1..=STAGNATION_REPEATS {
            let at = t0 + DEBOUNCE * n as u32;
            gate.note_write(at);
            seen.push(gate.evaluate(&graph, CheapGuards::default(), at + DEBOUNCE));
        }
        assert_eq!(
            gate.stagnation(),
            Stagnation::Repeating,
            "three identical rounds with no new observation stagnate"
        );
        assert_eq!(
            seen.last().copied(),
            Some(Decision::Planner),
            "a repeating round must re-plan, not repeat the worker turn"
        );
    }

    /// #606: with the switch at its **default (ON)**, the same three identical rounds produce the
    /// `stagnation` record and reach the decision. The opt-out arm is the falsy spelling, and the
    /// parser test above pins it; this one pins the gate half.
    #[test]
    fn the_default_on_switch_acts_on_the_stagnation_signal() {
        let graph = build(&[
            node("g", store::NodeKind::Goal),
            node("s", store::NodeKind::Subtask),
            edge("g", "s", store::EdgeKind::Spawns),
            state("s", store::NodeState::Running),
        ]);
        let mut gate = PlanGate::new(PlannerSettings { planner: true })
            .with_stagnation_settings(StagnationSettings::install_default());
        assert!(gate.stagnation_enabled(), "unset must be ON");
        gate.set_evidence(ActionEvidence {
            last_round: Some("Bash cargo test".to_string()),
            distinct_observations: 1,
        });
        let t0 = Instant::now();
        gate.note_write(t0);
        let mut seen = Vec::new();
        for n in 1..=STAGNATION_REPEATS {
            let at = t0 + DEBOUNCE * n as u32;
            gate.note_write(at);
            seen.push(gate.evaluate(&graph, CheapGuards::default(), at + DEBOUNCE));
        }
        assert_eq!(
            gate.stagnation(),
            Stagnation::Repeating,
            "the detector still runs, so the record is visible to an operator"
        );
        assert_eq!(
            seen.last().copied(),
            Some(Decision::Planner),
            "the signal reaches the decision: a repeating round re-plans instead of collapsing"
        );
    }

    /// The measured limit of the **`note_change`** path (#611 Stage 2): on a static graph,
    /// `note_change` reports no change after the first drive, so the debounce is never restarted and
    /// `evaluate` returns `Skip` forever. Measured over eight drives at 2× the debounce window
    /// apart: exactly ONE non-skip evaluation, and `stagnation` never leaves `Progressing`.
    ///
    /// This is why the turn loop does NOT use `note_change`: a stalled subtask or a repeating
    /// summary is precisely a graph whose signature is not moving, so `note_change` would leave
    /// triggers 2 and 3 inert. The loop calls [`PlanGate::request_evaluation`] instead, which
    /// [`a_requested_evaluation_repeats_on_a_static_graph`] pins from the other side. Keep this test
    /// to characterise `note_change`; it is a property of that method, not of the wired path.
    #[test]
    fn a_static_graph_is_evaluated_only_once() {
        let graph = build(&[
            node("g", store::NodeKind::Goal),
            node("s", store::NodeKind::Subtask),
            edge("g", "s", store::EdgeKind::Spawns),
            state("s", store::NodeState::Running),
        ]);
        let mut gate = PlanGate::new(PlannerSettings { planner: true });
        gate.set_in_flight(false);
        let t0 = Instant::now();
        let mut non_skip = 0;
        for i in 0..8u32 {
            let at = t0 + DEBOUNCE * (i * 2 + 1);
            gate.note_change(&graph, at);
            if gate.evaluate(&graph, CheapGuards::default(), at + DEBOUNCE) != Decision::Skip {
                non_skip += 1;
            }
        }
        assert_eq!(
            non_skip, 1,
            "a static graph is evaluated once and then never again"
        );
        assert_eq!(
            gate.stagnation(),
            Stagnation::Progressing,
            "the detector never advances, so stagnation cannot fire through the gate"
        );
    }

    /// The wired path (#611 Stage 2): `request_evaluation` bypasses the settling window, so a
    /// **static** graph keeps being evaluated — which is what makes triggers 2 and 3 reachable. The
    /// per-run `PLANNER_TURNS_MAX` bound in `agent.rs`, not the debounce, is what stops the spend.
    ///
    /// This is the regression guard for the defect the negative control found: with `note_change`
    /// the count below is 1 and the repeating round is never observed.
    #[test]
    fn a_requested_evaluation_repeats_on_a_static_graph() {
        let graph = build(&[
            node("g", store::NodeKind::Goal),
            node("s", store::NodeKind::Subtask),
            edge("g", "s", store::EdgeKind::Spawns),
            state("s", store::NodeState::Running),
        ]);
        let mut gate = PlanGate::new(PlannerSettings { planner: true })
            .with_stagnation_settings(StagnationSettings { stagnation: true });
        gate.set_in_flight(false);
        gate.set_evidence(ActionEvidence {
            last_round: Some("Bash cargo test".to_string()),
            distinct_observations: 1,
        });
        let t0 = Instant::now();
        let mut seen = Vec::new();
        for n in 1..=STAGNATION_REPEATS {
            let at = t0 + DEBOUNCE * (n as u32 * 2);
            gate.request_evaluation(at);
            seen.push(gate.evaluate(&graph, CheapGuards::default(), at));
        }
        assert_eq!(
            gate.stagnation(),
            Stagnation::Repeating,
            "a requested evaluation must reach the detector, so a stalled loop stagnates"
        );
        assert_eq!(
            seen.last().copied(),
            Some(Decision::Planner),
            "a repeating round on a collapsed frontier still re-plans"
        );
    }

    /// The detector is only advanced on a real evaluation, so a settling burst cannot inflate the
    /// repeat count and fake a stagnation signal.
    #[test]
    fn a_debounced_call_does_not_advance_the_detector() {
        let graph = build(&[
            node("g", store::NodeKind::Goal),
            node("s", store::NodeKind::Subtask),
            edge("g", "s", store::EdgeKind::Spawns),
            state("s", store::NodeState::Running),
        ]);
        let mut gate = PlanGate::new(PlannerSettings { planner: true });
        let t0 = Instant::now();
        gate.note_write(t0);
        // Many calls inside the window: all skip, none observes.
        for offset in [10u64, 20, 30, 40] {
            gate.evaluate(
                &graph,
                CheapGuards::default(),
                t0 + Duration::from_millis(offset),
            );
        }
        assert_eq!(gate.stagnation(), Stagnation::Progressing);
        assert_eq!(
            gate.evaluate(&graph, CheapGuards::default(), t0 + DEBOUNCE),
            Decision::Collapse,
            "one running subtask collapses"
        );
    }

    /// The fingerprint is the open goals only — a done goal leaves it, which is the change the
    /// quiet-check must notice.
    #[test]
    fn the_fingerprint_tracks_open_goals() {
        let graph = build(&[
            node("g1", store::NodeKind::Goal),
            node("g2", store::NodeKind::Goal),
        ]);
        assert_eq!(
            open_goal_fingerprint(&graph),
            vec!["g1".to_string(), "g2".to_string()]
        );
        let closed = build(&[
            node("g1", store::NodeKind::Goal),
            node("g2", store::NodeKind::Goal),
            state("g2", store::NodeState::Done),
        ]);
        assert_eq!(open_goal_fingerprint(&closed), vec!["g1".to_string()]);
    }

    /// #606 §4.2 (Mechanism B), the **positive arm**: a run past `BUDGET_FIRE_FRACTION` of a
    /// **declared** budget, with no fresh observation and an answering provider, takes exactly ONE
    /// forced-deliverable step — and never a second.
    ///
    /// The first `take_deliver` is spent establishing the evidence baseline: `last_evidence` starts
    /// at 0, so the first observation legitimately reads as a rise. That is the `mteb-leaderboard`
    /// clause working (counter-example 2), not a defect, so the test asserts it explicitly rather
    /// than stepping around it.
    #[test]
    fn a_run_past_two_thirds_of_a_declared_budget_delivers_exactly_once() {
        let t0 = Instant::now();
        let budget = Duration::from_secs(900);
        let mut gate = PlanGate::new(PlannerSettings { planner: true })
            .with_stagnation_settings(StagnationSettings { stagnation: true });
        gate.begin_run(Some(budget), t0);
        gate.set_evidence(ActionEvidence {
            last_round: Some("Bash cargo test".to_string()),
            distinct_observations: 1,
        });

        // Well inside the budget, the first observation is a legitimate rise → no signal.
        assert!(
            !gate.take_deliver(t0 + Duration::from_secs(100)),
            "an early fresh observation is progress, not a stall"
        );
        // Past 2/3 (600 s) with the count flat and the provider answering → the ONE deliver.
        assert!(
            gate.take_deliver(t0 + Duration::from_secs(700)),
            "past two-thirds with no new evidence must force the deliverable"
        );
        // The latch holds: a steer every turn would be a command the model learns to ignore.
        assert!(
            !gate.take_deliver(t0 + Duration::from_secs(800)),
            "the forced step is one per run, not one per turn"
        );
        assert!(!gate.take_deliver(t0 + Duration::from_secs(890)));
    }

    /// Negative (a): **no budget declared** is no signal, whatever the elapsed time. `None` is the
    /// shipped default, so this is the arm that keeps the mechanism off for every run that did not
    /// pass `--timeout` — "unset is OFF", the same discipline the stagnation switch uses.
    #[test]
    fn an_undeclared_budget_never_delivers() {
        let t0 = Instant::now();
        let mut gate = PlanGate::new(PlannerSettings { planner: true })
            .with_stagnation_settings(StagnationSettings { stagnation: true });
        gate.begin_run(None, t0);
        gate.set_evidence(ActionEvidence {
            last_round: Some("Bash cargo test".to_string()),
            distinct_observations: 1,
        });
        gate.take_deliver(t0 + Duration::from_secs(100));
        for secs in [700u64, 5_000, 100_000] {
            assert!(
                !gate.take_deliver(t0 + Duration::from_secs(secs)),
                "no declared budget means no fraction, so no signal at {secs}s"
            );
        }
        // A zero budget is the same statement spelled numerically, and must not divide by zero.
        gate.begin_run(Some(Duration::ZERO), t0);
        gate.take_deliver(t0 + Duration::from_secs(100));
        assert!(!gate.take_deliver(t0 + Duration::from_secs(700)));
    }

    /// Negative (b): a task making **real progress** at a third of its budget must not be cut off.
    /// The evidence count rising every turn is the `mteb-leaderboard` shape (154 steps, still
    /// working), and it stays silent at any fraction — including past 2/3.
    #[test]
    fn rising_evidence_never_delivers_even_past_two_thirds() {
        let t0 = Instant::now();
        let budget = Duration::from_secs(900);
        let mut gate = PlanGate::new(PlannerSettings { planner: true })
            .with_stagnation_settings(StagnationSettings { stagnation: true });
        gate.begin_run(Some(budget), t0);
        // A third of the budget: nothing is near exhaustion anyway.
        for (n, observations) in (1..=6).enumerate() {
            gate.set_evidence(ActionEvidence {
                last_round: Some(format!("Bash step {n}")),
                distinct_observations: observations,
            });
            assert!(
                !gate.take_deliver(t0 + Duration::from_secs(300)),
                "progress at 1/3 of the budget must never be interrupted"
            );
        }
        // And the same, past the fire fraction: a rise is still a rise wherever it lands.
        for observations in 7..=10 {
            gate.set_evidence(ActionEvidence {
                last_round: Some(format!("Bash step {observations}")),
                distinct_observations: observations,
            });
            assert!(
                !gate.take_deliver(t0 + Duration::from_secs(700)),
                "a rising count past 2/3 is still progress, not a stall"
            );
        }
    }

    /// Negative (c): a **dead provider** is not a wrong plan. Past the fire fraction with flat
    /// evidence, a call that failed in the transport must still produce no steer — the run has
    /// nothing to deliver from and no one to deliver to (the `HTTP 500` / no-response trials).
    ///
    /// **Scope, stated rather than implied.** This is a property of the rule, driven here through
    /// the gate's public setters. On today's live path a transport failure ends the run — every
    /// error arm in `Agent::run_with_inner` returns `Err` rather than continuing the loop — so the
    /// loop cannot currently reach a next-turn evaluation with `provider_answering == false`. The
    /// clause is kept because it is what makes the rule correct *if* a retry seam ever continues
    /// the loop, and pinning it here keeps that from silently regressing. It is not evidence that a
    /// live transport failure suppresses a steer, because today there is no steer to suppress.
    #[test]
    fn a_dead_provider_never_delivers() {
        let t0 = Instant::now();
        let mut gate = PlanGate::new(PlannerSettings { planner: true })
            .with_stagnation_settings(StagnationSettings { stagnation: true });
        gate.begin_run(Some(Duration::from_secs(900)), t0);
        gate.set_evidence(ActionEvidence {
            last_round: Some("Bash cargo test".to_string()),
            distinct_observations: 1,
        });
        // Establish the baseline, then kill the wire.
        gate.take_deliver(t0 + Duration::from_secs(100));
        gate.set_provider_answering(false);
        for secs in [700u64, 800, 899] {
            assert!(
                !gate.take_deliver(t0 + Duration::from_secs(secs)),
                "a provider that is not answering must not buy a steer at {secs}s"
            );
        }
        // The wire comes back: the same run now delivers, so the negative was the wire, not the
        // clock — this is what stops the test passing for the wrong reason.
        gate.set_provider_answering(true);
        assert!(
            gate.take_deliver(t0 + Duration::from_secs(890)),
            "once the provider answers again, the due step fires"
        );
    }

    /// The switch is the **fifth** clause, and the one that was missing. Same declared budget, same
    /// flat evidence, same answering provider as
    /// [`a_run_past_two_thirds_of_a_declared_budget_delivers_exactly_once`]; the only difference is
    /// that #606's switch is left at its install default. Nothing fires, at any elapsed time.
    ///
    /// Pinned at the gate rather than only on the wire so the clause cannot be satisfied by some
    /// other layer declining first: this calls `take_deliver` directly, which is the exact function
    /// the loop reaches through `evaluate_deliver`.
    ///
    /// Two gates, driven through the **identical** clock and evidence sequence, differing only in
    /// the switch — that is what makes it an A/B rather than two unrelated assertions. An earlier
    /// draft flipped the switch on one gate mid-run and failed in CI, correctly: with the switch off
    /// `take_deliver` returns before it ever reads the evidence, so `last_evidence` stays at its
    /// initial 0 and the first armed call sees `observations > last_evidence`, i.e. a rise, and
    /// declines. The mid-run flip was modelling a state the loop never reaches.
    #[test]
    fn the_switch_off_suppresses_the_budget_steer() {
        let t0 = Instant::now();
        let budget = Duration::from_secs(900);
        // The same walk for both arms: a first call that establishes the baseline at 100 s, then
        // flat evidence at every later point. Only `stagnation` differs.
        let drive = |settings: StagnationSettings| {
            let mut gate =
                PlanGate::new(PlannerSettings { planner: true }).with_stagnation_settings(settings);
            gate.begin_run(Some(budget), t0);
            let mut fired_at = None;
            for secs in [100u64, 700, 800, 890, 5_000] {
                // Flat evidence every time: the same action, the same observation count.
                gate.set_evidence(ActionEvidence {
                    last_round: Some("Bash cargo test".to_string()),
                    distinct_observations: 1,
                });
                if gate.take_deliver(t0 + Duration::from_secs(secs)) {
                    fired_at = Some(secs);
                    break;
                }
            }
            fired_at
        };

        // ON: fires, past 2/3 with a flat repeat — the positive the clause is measured against.
        assert_eq!(
            drive(StagnationSettings { stagnation: true }),
            Some(700),
            "with the switch ON this run must deliver, so the OFF arm below means something"
        );
        // OFF: the identical run, never fires, at any elapsed time including far past the ceiling.
        // `install_default()` is ON since #824, so the off arm sets the flag false explicitly
        // rather than taking the install value — otherwise this arm would repeat the ON one.
        assert_eq!(
            drive(StagnationSettings { stagnation: false }),
            None,
            "with the switch OFF no elapsed time may buy a budget steer"
        );
    }

    /// The four-clause rule stated as the pure predicate it is, so each clause is pinned
    /// independently of the gate. `deliver_due` spends no planner inference and needs no graph.
    #[test]
    fn deliver_due_requires_all_four_clauses() {
        let budget = Some(Duration::from_secs(900));
        let past = Duration::from_secs(700);
        let early = Duration::from_secs(300);
        assert!(deliver_due(past, budget, false, true), "all four hold");
        assert!(!deliver_due(past, budget, true, true), "evidence rose");
        assert!(!deliver_due(past, budget, false, false), "provider dead");
        assert!(!deliver_due(early, budget, false, true), "before 2/3");
        assert!(
            !deliver_due(past, None, false, true),
            "no declared budget is no signal"
        );
        // The boundary itself is inclusive: exactly 2/3 fires.
        assert!(deliver_due(Duration::from_secs(600), budget, false, true));
        assert!(!deliver_due(Duration::from_secs(599), budget, false, true));
    }

    /// A new run resets the latch and the evidence baseline. One `Agent` serves several user turns;
    /// a deliver fired in one must not suppress the next, and the previous turn's observation count
    /// must not make a short new run look stagnant before it has done anything.
    #[test]
    fn begin_run_resets_the_latch_and_the_evidence_baseline() {
        let t0 = Instant::now();
        let mut gate = PlanGate::new(PlannerSettings { planner: true })
            .with_stagnation_settings(StagnationSettings { stagnation: true });
        gate.begin_run(Some(Duration::from_secs(900)), t0);
        gate.set_evidence(ActionEvidence {
            last_round: Some("Bash cargo test".to_string()),
            distinct_observations: 5,
        });
        gate.take_deliver(t0 + Duration::from_secs(100));
        assert!(gate.take_deliver(t0 + Duration::from_secs(700)), "fired");
        assert!(!gate.take_deliver(t0 + Duration::from_secs(750)), "latched");

        // A second run starts: fresh latch, fresh clock, fresh baseline.
        let t1 = t0 + Duration::from_secs(1_000);
        gate.begin_run(Some(Duration::from_secs(900)), t1);
        gate.set_evidence(ActionEvidence {
            last_round: Some("Bash cargo test".to_string()),
            distinct_observations: 1,
        });
        assert!(
            !gate.take_deliver(t1 + Duration::from_secs(100)),
            "the new run's first observation is a rise against a baseline of 0, not the old run's 5"
        );
        assert!(
            gate.take_deliver(t1 + Duration::from_secs(700)),
            "the latch was reset, so the new run can deliver its own once"
        );
    }

    // ---- #655: the decomposition's write sets, decided in code ----

    fn planned(summary: &str, files: Option<&[&str]>) -> PlannedNode {
        PlannedNode {
            summary: summary.to_string(),
            files: files.map(|files| files.iter().map(|f| (*f).to_string()).collect()),
        }
    }

    #[test]
    fn a_declared_write_set_survives_validation_and_an_undeclared_one_stays_undeclared() {
        let validated = Decomposition {
            nodes: vec![
                planned("writes one file", Some(&["crates/a.rs"])),
                planned("writes nothing", Some(&[])),
                planned("will not say", None),
            ],
            steer: None,
        }
        .validated();
        assert_eq!(
            validated.nodes[0].files.as_deref(),
            Some(&["crates/a.rs".to_string()][..])
        );
        assert_eq!(
            validated.nodes[1].files.as_deref(),
            Some(&[][..]),
            "a declared-empty set is a READER claim, and must not be flattened into silence"
        );
        assert_eq!(
            validated.nodes[2].files, None,
            "a node that declares nothing keeps today's behaviour: it serialises"
        );
    }

    #[test]
    fn a_path_outside_the_workspace_demotes_the_node_to_undeclared() {
        // Never widened into a writer: an unvalidated path could name a file the round cannot
        // fence, so the safe direction is to drop the claim and let the node run alone.
        for bad in [
            "/etc/passwd",
            "~/.ssh/id_rsa",
            "../../outside.rs",
            "a/../../outside.rs",
            "src/*.rs",
            "   ",
        ] {
            let validated = Decomposition {
                nodes: vec![planned("suspect", Some(&[bad]))],
                steer: None,
            }
            .validated();
            assert_eq!(
                validated.nodes[0].files, None,
                "`{bad}` must be refused, leaving the node undeclared"
            );
        }
    }

    #[test]
    fn a_lexical_escape_is_resolved_before_it_is_judged() {
        // `src/a/../b/x.rs` denotes `src/b/x.rs`, which is inside the workspace — so it is a usable
        // claim, normalised. The refusal above is for paths that CLIMB OUT, not for `..` per se.
        let validated = Decomposition {
            nodes: vec![planned("climbs back in", Some(&["src/a/../b/x.rs"]))],
            steer: None,
        }
        .validated();
        assert_eq!(
            validated.nodes[0].files.as_deref(),
            Some(&["src/b/x.rs".to_string()][..]),
            "the claim is normalised, so two spellings of one file compare equal"
        );
    }

    #[test]
    fn a_subtree_claim_is_the_one_glob_form_accepted() {
        let validated = Decomposition {
            nodes: vec![planned("owns a tree", Some(&["crates/core/**"]))],
            steer: None,
        }
        .validated();
        assert_eq!(
            validated.nodes[0].files.as_deref(),
            Some(&["crates/core/**".to_string()][..]),
            "`dir/**` is accepted because the scheduler can compare it"
        );
    }

    #[test]
    fn the_write_set_rides_the_creating_record() {
        // The reason the claim has to be emitted HERE: `Graph::apply` refuses a duplicate id, so a
        // write set added by a later record is not representable.
        let decomposition = Decomposition {
            nodes: vec![
                planned("writer", Some(&["crates/a.rs"])),
                planned("reader", Some(&[])),
                planned("silent", None),
            ],
            steer: None,
        }
        .validated();
        let mut graph = store::Graph::default();
        // The goal has to exist before the spawn edges that point at it: `Graph::apply` refuses an
        // edge whose `from` end does not resolve, which is the same invariant the planner relies on.
        graph
            .apply(&node("goal", store::NodeKind::Goal))
            .expect("goal");
        let events = decomposition.to_events(&graph, "goal", 7);
        assert_eq!(
            events.len(),
            6,
            "one node and one spawn edge per planned node"
        );
        for event in &events {
            graph
                .apply(event)
                .expect("the decomposition must apply to its own graph");
        }
        let writer = graph
            .nodes()
            .find(|node| node.fields.get("summary") == Some(&json!("writer")))
            .expect("the writer node");
        assert_eq!(
            writer.fields.get("write_set"),
            Some(&json!(["crates/a.rs"])),
            "the declared set is on the node the scheduler will read"
        );
        let reader = graph
            .nodes()
            .find(|node| node.fields.get("summary") == Some(&json!("reader")))
            .expect("the reader node");
        assert_eq!(
            reader.fields.get("write_set"),
            Some(&json!([])),
            "declared-empty is written as an empty array, not omitted"
        );
        let silent = graph
            .nodes()
            .find(|node| node.fields.get("summary") == Some(&json!("silent")))
            .expect("the silent node");
        assert!(
            silent.fields.get("write_set").is_none(),
            "an undeclared node must carry NO field, so the width reads it as 'did not say'"
        );
    }

    /// #641: the decomposition path assigns a kind on the creating record too, so a planner-made
    /// node is never unkinded — and the kind is the rule's answer, not a constant on every row.
    #[test]
    fn the_kind_rides_the_creating_record() {
        let decomposition = Decomposition {
            nodes: vec![
                planned("run the acceptance suite", None),
                planned("Tidy the module", Some(&["crates/a.rs"])),
                planned("Write the changelog", None),
            ],
            steer: None,
        }
        .validated();
        let mut graph = store::Graph::default();
        graph
            .apply(&node("goal", store::NodeKind::Goal))
            .expect("goal");
        for event in &decomposition.to_events(&graph, "goal", 7) {
            graph.apply(event).expect("apply");
        }
        let mut kinds: Vec<String> = graph
            .nodes()
            .filter(|node| node.kind == store::NodeKind::Subtask)
            .map(|node| {
                node.fields["kind"]
                    .as_str()
                    .unwrap_or_else(|| panic!("{} has no kind: {:?}", node.id, node.fields))
                    .to_string()
            })
            .collect();
        kinds.sort();
        assert_eq!(
            kinds,
            vec!["check".to_string(), "edit".into(), "edit".into()],
            "the criterion is a check, the declared target and the write verb are edits"
        );
    }

    #[test]
    fn a_node_the_graph_already_holds_is_not_emitted_twice() {
        // Two planner turns asking for the same work must be idempotent: re-emitting the id would
        // be a hard `Graph::apply` error, which would turn a harmless repeat into a failed turn.
        let decomposition = Decomposition {
            nodes: vec![planned("the same work", Some(&["a.rs"]))],
            steer: None,
        }
        .validated();
        let mut graph = store::Graph::default();
        graph
            .apply(&node("goal", store::NodeKind::Goal))
            .expect("goal");
        for event in &decomposition.to_events(&graph, "goal", 1) {
            graph.apply(event).expect("first write");
        }
        assert!(
            decomposition.to_events(&graph, "goal", 2).is_empty(),
            "the second turn must add nothing"
        );
    }
}
