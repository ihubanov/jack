//! #611 Stage 2 (#609 §3, §6): the branch-triggered planner split, its debounce, the quiet-check,
//! and the stagnation detector.
//!
//! This module is **pure and unwired**. It decides *when* a planner inference would be spent and
//! *when* a loop is stagnating; it spends nothing, calls no model, and mutates no graph. Stage 2's
//! wiring into `agent.rs`'s execution loop and the §9 A/B land after this, so with
//! [`PlannerSettings::install_default`] (OFF) this module cannot change behaviour.
//!
//! ## The rule (§3)
//!
//! A change to the graph — a new observation, a finished subtask, a new finding — is the only thing
//! that advances the task. On each change:
//!
//! 1. [`Debounce`] coalesces a burst of writes into **one** evaluation.
//! 2. [`CheapGuards`] run first, pure code, no model call: paused/terminal, budget exhausted, and
//!    the [`quiet_check`] — if work is in flight and the open-goal fingerprint is unchanged, skip.
//! 3. [`Split::of`] makes the split decision: a frontier of **≤1 ready subtask** does NOT get
//!    a planner turn; the worker inference that executes the ready subtask also advances the graph.
//!    A frontier that **branches** (>1 ready subtask, or an open goal with no subtask to serve it)
//!    spends a dedicated planner inference.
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

/// The graph store, reached through one seam so this module never names the crate's path itself —
/// the move to `jack-graph` (!1597) is a one-line edit here and nothing else.
pub mod store {
    pub use jack_graph::{EdgeKind, Graph, GraphEvent as Event, NodeKind, NodeState};
}

/// How long a burst of graph writes is allowed to settle before it is evaluated (§3's debounce).
pub const DEBOUNCE: Duration = Duration::from_millis(800);

/// The repeat count with no new observation that raises `stagnation` (§6).
pub const STAGNATION_REPEATS: usize = 3;

/// The switches for this module, resolved from the environment.
///
/// **Unset is OFF**, like the #600 done-check and unlike the verify gate: this changes when an
/// inference is spent, so it stays opt-in until Stage 2's §9 A/B shows it wins. `JACK_GRAPH_PLANNER`
/// is the operator's switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PlannerSettings {
    /// Whether the loop consults the planner split at all.
    pub planner: bool,
}

impl PlannerSettings {
    /// The install policy: **OFF**, so an install that sets nothing behaves exactly as before.
    #[must_use]
    pub fn install_default() -> Self {
        Self { planner: false }
    }

    /// Resolve from the environment. An explicit `JACK_GRAPH_PLANNER` wins over the install
    /// default; a falsy value (`0`, `false`, `no`, `off`, `disabled`, empty) leaves it off.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_get(|key| std::env::var(key).ok())
    }

    /// [`Self::from_env`] over an injected lookup, so the parsing is testable without touching the
    /// process environment.
    #[must_use]
    pub fn from_get(get: impl Fn(&str) -> Option<String>) -> Self {
        let mut settings = Self::install_default();
        if let Some(value) = get("JACK_GRAPH_PLANNER") {
            settings.planner = truthy(&value);
        }
        settings
    }
}

/// The same falsy spellings the rest of core accepts, so one vocabulary governs every switch.
fn truthy(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "" | "0" | "false" | "no" | "off" | "disabled"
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
    /// are still work to do (neither `done` nor `exhausted`).
    pub ready_by_goal: BTreeMap<String, usize>,
    /// Subtasks that came back [`NodeState::Blocked`] or [`NodeState::Exhausted`].
    ///
    /// These are counted separately because they are **not** ready work: a blocked subtask cannot
    /// be executed, but it also will not go away on its own, so it is precisely the case that
    /// needs a planner to re-plan around it (§3). Counting it as ready would collapse the frontier
    /// to the worker inference and silently retry work that already failed.
    pub stalled: usize,
}

impl Frontier {
    /// Count the ready frontier from the graph: every non-done goal, and how many of its `spawns`
    /// children are open.
    ///
    /// A `None` state reads as open, matching [`store::Graph::state`].
    #[must_use]
    pub fn of(graph: &store::Graph) -> Self {
        // Ids of subtasks that are still work to do. An absent state reads as open, matching
        // `Graph::state`. `blocked`/`exhausted` are excluded here and counted as `stalled`: they
        // are not executable, but only a planner can dispose of them.
        let ready: Vec<&str> = graph
            .nodes()
            .filter(|n| n.kind == store::NodeKind::Subtask)
            .filter(|n| {
                !matches!(
                    graph.state(&n.id),
                    Some(store::NodeState::Done)
                        | Some(store::NodeState::Exhausted)
                        | Some(store::NodeState::Blocked)
                )
            })
            .map(|n| n.id.as_str())
            .collect();

        let stalled = graph
            .nodes()
            .filter(|n| n.kind == store::NodeKind::Subtask)
            .filter(|n| {
                matches!(
                    graph.state(&n.id),
                    Some(store::NodeState::Blocked) | Some(store::NodeState::Exhausted)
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
            stalled,
        }
    }

    /// The total ready subtasks across every unsatisfied goal.
    #[must_use]
    pub fn ready_total(&self) -> usize {
        self.ready_by_goal.values().sum()
    }

    /// Whether the frontier branches, which is the split trigger.
    ///
    /// Any of these is a branch: more than one ready subtask in total, an open goal that no ready
    /// subtask serves (its work is not yet decomposed), or a subtask left `blocked`/`exhausted`.
    /// A single goal with a single ready subtask and nothing stalled collapses to the worker
    /// inference — that is §3's frontier-collapse rule.
    #[must_use]
    pub fn branches(&self) -> bool {
        self.ready_total() > 1 || self.ready_by_goal.values().any(|&n| n == 0) || self.stalled > 0
    }
}

/// Whether a node is finished; an absent state reads as open, so this is `true` only on `Done`.
fn is_done(graph: &store::Graph, id: &str) -> bool {
    matches!(graph.state(id), Some(store::NodeState::Done))
}

/// The split decision (§3 step 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Split {
    /// The frontier has ≤1 ready subtask: spend **no** planner turn. The worker inference that
    /// executes the ready subtask advances the graph.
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
    /// The same normalised summary repeated with no new observation between: force a re-plan or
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
    /// The frontier had more than one ready subtask (or an open goal with none), so the split was
    /// a real choice rather than a collapse.
    FrontierBranch,
    /// At least one subtask is `blocked`/`exhausted`: work that cannot run and will not go away,
    /// which is the case [`Frontier`] counts separately for exactly this reason.
    Blocked,
    /// [`Stagnation::Repeating`] fired — the same normalised summary repeated with no new evidence.
    Stagnation,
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
    /// `blocked`/`exhausted` subtasks — [`Frontier::stalled`].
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
fn trigger_for(frontier: &Frontier, stagnation: Stagnation) -> Option<Trigger> {
    if stagnation == Stagnation::Repeating {
        return Some(Trigger::Stagnation);
    }
    if !frontier.branches() {
        return None;
    }
    if frontier.stalled > 0 {
        Some(Trigger::Blocked)
    } else {
        Some(Trigger::FrontierBranch)
    }
}

/// The stagnation detector (§6).
///
/// It watches the **normalised summary** of the subtask in hand and the count of observations and
/// artifacts. A repeat is the same summary appearing again while that count has not risen — the
/// §6 predicate "the same normalised subtask summary repeats ≥3× with no new observation/artifact
/// in between". A new observation/artifact resets the run, so honest retries are not punished.
#[derive(Debug, Clone, Default)]
pub struct StagnationDetector {
    last_summary: Option<String>,
    last_evidence: usize,
    repeats: usize,
}

impl StagnationDetector {
    /// A fresh detector.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Fold one step: the subtask summary in hand (`None` when no subtask is active) and the count
    /// of observation + artifact nodes in the graph.
    ///
    /// Returns the signal. New evidence always resets the run, and starting a different subtask
    /// starts a fresh one.
    pub fn observe(&mut self, summary: Option<&str>, evidence: usize) -> Stagnation {
        let Some(summary) = summary else {
            self.reset();
            return Stagnation::Progressing;
        };
        let normalised = normalise(summary);
        if evidence > self.last_evidence {
            self.last_summary = Some(normalised);
            self.last_evidence = evidence;
            self.repeats = 1;
            return Stagnation::Progressing;
        }
        if self.last_summary.as_deref() == Some(normalised.as_str()) {
            self.repeats += 1;
        } else {
            self.last_summary = Some(normalised);
            self.repeats = 1;
        }
        self.last_evidence = evidence;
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
        self.last_summary = None;
        self.repeats = 0;
    }
}

/// Normalise a subtask summary for repeat comparison: collapse whitespace, trim, and lowercase.
///
/// Case and spacing are not differences — "Fix the parser" and "fix  the parser" are the same work
/// being proposed twice, which is exactly the loop §6 is about.
#[must_use]
pub fn normalise(summary: &str) -> String {
    summary
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Count the evidence nodes (§6's "new observation/artifact") in a graph.
#[must_use]
pub fn evidence_count(graph: &store::Graph) -> usize {
    graph
        .nodes()
        .filter(|n| {
            matches!(
                n.kind,
                store::NodeKind::Observation | store::NodeKind::Artifact
            )
        })
        .count()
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

/// The summary of the subtask currently in hand, for the §6 detector.
///
/// A `running` subtask wins; failing that the first open subtask is the work in hand. Its
/// `summary` field is used when present, else `content` (the `TodoWrite` mirror writes that), so a
/// graph built by either writer feeds the same detector.
#[must_use]
pub fn current_subtask_summary(graph: &store::Graph) -> Option<String> {
    let pick = |want: Option<store::NodeState>| {
        graph
            .nodes()
            .find(|n| {
                n.kind == store::NodeKind::Subtask
                    && match want {
                        Some(state) => graph.state(&n.id) == Some(state),
                        None => !matches!(
                            graph.state(&n.id),
                            Some(store::NodeState::Done)
                                | Some(store::NodeState::Exhausted)
                                | Some(store::NodeState::Blocked)
                        ),
                    }
            })
            .cloned()
    };
    let node = pick(Some(store::NodeState::Running)).or_else(|| pick(None))?;
    node.fields
        .get("summary")
        .or_else(|| node.fields.get("content"))
        .and_then(|value| value.as_str())
        .map(ToString::to_string)
}

/// The loop's one-call gate: settings, debounce, quiet-check, guards, stagnation, and the split,
/// folded into a single [`Decision`] per evaluation.
///
/// This is what the execution loop holds. Keeping the fold here rather than in `agent.rs` is what
/// makes "a burst of writes is one evaluation" testable without a turn loop.
#[derive(Debug)]
pub struct PlanGate {
    settings: PlannerSettings,
    debounce: Debounce,
    detector: StagnationDetector,
    fingerprint: Vec<String>,
    /// Whether a worker turn is in flight. The loop sets it, so the quiet-check can tell "nothing
    /// changed and work is already running" from "nothing changed and work is idle".
    in_flight: bool,
    stagnation: Stagnation,
    /// The graph's change signature at the last evaluation, so a write is noted only when the graph
    /// actually moved. Without this the debounce would restart on every loop iteration and never
    /// fall due.
    signature: Option<(usize, usize, usize, u64)>,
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
    #[must_use]
    pub fn new(settings: PlannerSettings) -> Self {
        Self {
            settings,
            debounce: Debounce::new(DEBOUNCE),
            detector: StagnationDetector::new(),
            fingerprint: Vec::new(),
            in_flight: false,
            stagnation: Stagnation::Progressing,
            signature: None,
        }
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

    /// The last §6 signal this gate observed.
    #[must_use]
    pub fn stagnation(&self) -> Stagnation {
        self.stagnation
    }

    /// Evaluate once. `now` is injected so the debounce is testable without sleeping.
    ///
    /// Returns the [`Decision`] the loop acts on. A disabled, still-settling, guarded or no-op
    /// evaluation is [`Decision::Skip`] — and the detector is only advanced on a real evaluation,
    /// so a debounced burst cannot inflate the repeat count.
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
            current_subtask_summary(graph).as_deref(),
            evidence_count(graph),
        );
        // The transition, not the state: `Repeating` persists over every later evaluation with no
        // new evidence, and an event per evaluation would make the count a function of loop length.
        let stagnation_raised =
            self.stagnation == Stagnation::Repeating && previous != Stagnation::Repeating;
        let frontier = Frontier::of(graph);
        let decision = decide(
            self.settings.planner,
            guards,
            quiet,
            &frontier,
            self.stagnation,
        );
        Evaluation {
            decision,
            // Only a committed inference has a trigger. `decide` returns `Skip` before consulting
            // stagnation, so `trigger_for` must not run unconditionally: reporting `stagnation`
            // for a skipped evaluation would claim a spend that never happened.
            trigger: (decision == Decision::Planner)
                .then(|| trigger_for(&frontier, self.stagnation))
                .flatten(),
            ready: frontier.ready_total(),
            stalled: frontier.stalled,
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

    /// One goal with `ready` open subtasks (and `blocked` blocked ones), all spawned off it.
    fn goal_with(ready: &[&str], blocked: &[&str]) -> store::Graph {
        let mut events = vec![node("goal", store::NodeKind::Goal)];
        for id in ready.iter().copied() {
            events.push(node(id, store::NodeKind::Subtask));
            events.push(edge("goal", id, store::EdgeKind::Spawns));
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
        // One open subtask plus one blocked: the frontier still branches (a blocked row cannot be
        // executed and will not go away), and the trigger names the stall rather than the branch.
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

    #[test]
    fn a_disabled_planner_skips_and_reports_no_trigger() {
        let graph = goal_with(&["a", "b"], &[]);
        let mut gate = PlanGate::new(PlannerSettings::default());
        let evaluation = evaluate_once(&mut gate, &graph);
        assert_eq!(evaluation.decision, Decision::Skip);
        assert_eq!(
            evaluation.trigger, None,
            "a disabled planner must not report a trigger: it never evaluated the frontier"
        );
    }

    #[test]
    fn a_repeating_summary_reports_the_stagnation_trigger() {
        // One open subtask with no evidence: the SAME summary is observed once per evaluation and
        // the evidence count never rises, so the §6 detector reaches `Repeating` on the third.
        let graph = goal_with(&["a"], &[]);
        let mut gate = armed_gate();
        let mut last = None;
        for _ in 0..STAGNATION_REPEATS {
            last = Some(evaluate_once(&mut gate, &graph));
        }
        let evaluation = last.expect("three observations were driven");
        assert_eq!(evaluation.decision, Decision::Planner);
        assert_eq!(
            evaluation.trigger,
            Some(Trigger::Stagnation),
            "a repeating summary forces the inference and names itself as the trigger"
        );
        assert!(evaluation.stagnation_raised);
    }

    #[test]
    fn the_stagnation_transition_is_reported_once_not_every_evaluation() {
        let graph = goal_with(&["a"], &[]);
        let mut gate = armed_gate();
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

    /// The install default is OFF: an install that sets nothing keeps today's linear loop.
    #[test]
    fn the_planner_is_off_when_nothing_is_set() {
        assert!(!PlannerSettings::install_default().planner);
        let off = PlannerSettings::from_get(|_| None);
        assert!(!off.planner, "unset must be OFF, not ON");
    }

    /// …and every falsy spelling is off, exactly like the other core switches.
    #[test]
    fn a_falsy_switch_leaves_the_planner_off() {
        for value in ["0", "false", "no", "off", "disabled", "", "  "] {
            let settings = PlannerSettings::from_get(|_| Some(value.to_string()));
            assert!(!settings.planner, "{value:?} must read as off");
        }
        for value in ["1", "true", "yes", "on"] {
            let settings = PlannerSettings::from_get(|_| Some(value.to_string()));
            assert!(settings.planner, "{value:?} must read as on");
        }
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
            stalled: 0,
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
            stalled: 0,
        };
        assert_eq!(
            Split::of(&single),
            Split::Collapse,
            "one goal, one ready subtask"
        );

        let two_subtasks = Frontier {
            ready_by_goal: [("g".to_string(), 2)].into_iter().collect(),
            stalled: 0,
        };
        assert_eq!(Split::of(&two_subtasks), Split::Planner);

        let two_goals = Frontier {
            ready_by_goal: [("g1".to_string(), 1), ("g2".to_string(), 1)]
                .into_iter()
                .collect(),
            stalled: 0,
        };
        assert_eq!(Split::of(&two_goals), Split::Planner);

        // An open goal with nothing ready is not yet decomposed — that is a branch too.
        let undecomposed = Frontier {
            ready_by_goal: [("g".to_string(), 0)].into_iter().collect(),
            stalled: 0,
        };
        assert_eq!(Split::of(&undecomposed), Split::Planner);

        // No frontier at all (everything done) is not a branch.
        assert_eq!(Split::of(&Frontier::default()), Split::Collapse);
    }

    /// The frontier is read off the graph: only open subtasks count, and only on unsatisfied goals.
    #[test]
    fn the_frontier_counts_open_subtasks_on_open_goals() {
        let graph = build(&[
            node("g", store::NodeKind::Goal),
            node("s1", store::NodeKind::Subtask),
            node("s2", store::NodeKind::Subtask),
            edge("g", "s1", store::EdgeKind::Spawns),
            edge("g", "s2", store::EdgeKind::Spawns),
            state("s2", store::NodeState::Done),
        ]);
        let frontier = Frontier::of(&graph);
        assert_eq!(frontier.ready_by_goal.get("g"), Some(&1), "s2 is done");
        assert_eq!(Split::of(&frontier), Split::Collapse);

        // A finished goal contributes nothing, even with work still open under it.
        let graph = build(&[
            node("g", store::NodeKind::Goal),
            node("s1", store::NodeKind::Subtask),
            edge("g", "s1", store::EdgeKind::Spawns),
            state("g", store::NodeState::Done),
        ]);
        assert!(Frontier::of(&graph).ready_by_goal.is_empty());
    }

    /// §6's criterion: a ≥3-repeat with no new observation forces a re-plan.
    #[test]
    fn three_repeats_with_no_new_observation_raise_stagnation() {
        let mut detector = StagnationDetector::new();
        // One observation arrives, then the same summary three times with no new evidence.
        assert_eq!(
            detector.observe(Some("fix the parser"), 0),
            Stagnation::Progressing
        );
        assert_eq!(
            detector.observe(Some("fix the parser"), 0),
            Stagnation::Progressing
        );
        assert_eq!(
            detector.observe(Some("fix the parser"), 0),
            Stagnation::Repeating
        );
        assert_eq!(detector.repeats(), STAGNATION_REPEATS);
    }

    /// Normalisation is part of the predicate: case and spacing are not differences.
    #[test]
    fn repeats_are_matched_after_normalisation() {
        let mut detector = StagnationDetector::new();
        detector.observe(Some("Fix  the Parser"), 0);
        detector.observe(Some("fix the parser"), 0);
        assert_eq!(
            detector.observe(Some("FIX THE PARSER "), 0),
            Stagnation::Repeating
        );
        assert_eq!(normalise("  Fix  the\tparser \n"), "fix the parser");
    }

    /// A new observation resets the run, so an honest retry is not punished.
    #[test]
    fn new_evidence_resets_the_repeat_run() {
        let mut detector = StagnationDetector::new();
        detector.observe(Some("fix the parser"), 0);
        detector.observe(Some("fix the parser"), 0);
        assert_eq!(
            detector.observe(Some("fix the parser"), 1),
            Stagnation::Progressing
        );
        assert_eq!(detector.repeats(), 1);
    }

    /// Different work is not the same work repeated.
    #[test]
    fn a_changed_summary_starts_a_fresh_run() {
        let mut detector = StagnationDetector::new();
        detector.observe(Some("fix the parser"), 0);
        detector.observe(Some("fix the parser"), 0);
        assert_eq!(
            detector.observe(Some("fix the lexer"), 0),
            Stagnation::Progressing
        );
        assert_eq!(detector.repeats(), 1);
    }

    /// No active subtask clears the detector.
    #[test]
    fn no_active_subtask_clears_the_run() {
        let mut detector = StagnationDetector::new();
        detector.observe(Some("fix the parser"), 0);
        detector.observe(Some("fix the parser"), 0);
        assert_eq!(detector.observe(None, 0), Stagnation::Progressing);
        assert_eq!(detector.repeats(), 0);
    }

    /// The evidence count is the observation + artifact nodes the detector compares against.
    #[test]
    fn the_evidence_count_reads_observations_and_artifacts() {
        let graph = build(&[
            node("g", store::NodeKind::Goal),
            node("s", store::NodeKind::Subtask),
            node("o", store::NodeKind::Observation),
            node("a", store::NodeKind::Artifact),
        ]);
        assert_eq!(evidence_count(&graph), 2);
    }

    /// A disabled planner never claims a split it will not act on.
    #[test]
    fn a_disabled_planner_always_skips() {
        let branchy = Frontier {
            ready_by_goal: [("g".to_string(), 9)].into_iter().collect(),
            stalled: 0,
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
        assert_eq!(frontier.stalled, 1, "blocked is stalled, not ready");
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
            stalled: 0,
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
            stalled: 0,
        };
        let stalled = Frontier {
            ready_by_goal: BTreeMap::new(),
            stalled: 1,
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
        let mut gate = PlanGate::new(PlannerSettings::install_default());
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
    /// The repeating summary is the *defining* case of "nothing new": no evidence is added, so the
    /// open-goal fingerprint never moves. That must still reach `Planner`, not `Skip`.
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
        let mut gate = PlanGate::new(PlannerSettings { planner: true });
        let t0 = Instant::now();
        gate.note_write(t0);
        // Three evaluations of the SAME summary with a constant evidence count reach `Repeating`.
        let mut seen = Vec::new();
        for n in 1..=STAGNATION_REPEATS {
            let at = t0 + DEBOUNCE * n as u32;
            gate.note_write(at);
            seen.push(gate.evaluate(&graph, CheapGuards::default(), at + DEBOUNCE));
        }
        assert_eq!(
            gate.stagnation(),
            Stagnation::Repeating,
            "three identical summaries with no new evidence stagnate"
        );
        assert_eq!(
            seen.last().copied(),
            Some(Decision::Planner),
            "a repeating summary must re-plan, not repeat the worker turn"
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
    /// the count below is 1 and the repeating summary is never observed.
    #[test]
    fn a_requested_evaluation_repeats_on_a_static_graph() {
        let graph = build(&[
            node("g", store::NodeKind::Goal),
            node("s", store::NodeKind::Subtask),
            edge("g", "s", store::EdgeKind::Spawns),
            state("s", store::NodeState::Running),
        ]);
        let mut gate = PlanGate::new(PlannerSettings { planner: true });
        gate.set_in_flight(false);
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
            "a repeating summary on a collapsed frontier still re-plans"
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

    /// The subtask summary reads `summary`, else `content` — so the run said by a graph built by
    /// the `TodoWrite` mirror feeds the detector the same way.
    #[test]
    fn the_current_subtask_summary_reads_either_field() {
        let graph = build(&[
            node("g", store::NodeKind::Goal),
            node("s", store::NodeKind::Subtask),
            edge("g", "s", store::EdgeKind::Spawns),
            state("s", store::NodeState::Running),
        ]);
        // The test helper writes `{"summary": id}`.
        assert_eq!(current_subtask_summary(&graph), Some("s".to_string()));

        let mut mirror = store::Graph::default();
        mirror
            .apply(&store::Event::Node {
                id: "t".to_string(),
                kind: store::NodeKind::Subtask,
                ts: 1,
                fields: json!({"content": "fix the parser"}),
            })
            .expect("apply");
        assert_eq!(
            current_subtask_summary(&mirror),
            Some("fix the parser".to_string())
        );
        assert_eq!(
            current_subtask_summary(&store::Graph::default()),
            None,
            "no subtask, no summary"
        );
    }
}
