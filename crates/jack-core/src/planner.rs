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
}

impl Frontier {
    /// Count the ready frontier from the graph: every non-done goal, and how many of its `spawns`
    /// children are open.
    ///
    /// A `None` state reads as open, matching [`store::Graph::state`].
    #[must_use]
    pub fn of(graph: &store::Graph) -> Self {
        // Ids of subtasks that are still work to do. An absent state reads as open, matching
        // `Graph::state`.
        let ready: Vec<&str> = graph
            .nodes()
            .filter(|n| n.kind == store::NodeKind::Subtask)
            .filter(|n| {
                !matches!(
                    graph.state(&n.id),
                    Some(store::NodeState::Done) | Some(store::NodeState::Exhausted)
                )
            })
            .map(|n| n.id.as_str())
            .collect();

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
        Self { ready_by_goal }
    }

    /// The total ready subtasks across every unsatisfied goal.
    #[must_use]
    pub fn ready_total(&self) -> usize {
        self.ready_by_goal.values().sum()
    }

    /// Whether the frontier branches, which is the split trigger.
    ///
    /// Any of these is a branch: more than one ready subtask in total, or an open goal that no
    /// ready subtask serves (its work is not yet decomposed). A single goal with a single ready
    /// subtask collapses to the worker inference — that is §3's frontier-collapse rule.
    #[must_use]
    pub fn branches(&self) -> bool {
        self.ready_total() > 1 || self.ready_by_goal.values().any(|&n| n == 0)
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

/// Decide one evaluation. Pure: gates, guards, and the frontier, in that order.
///
/// `enabled` is [`PlannerSettings::planner`]. A disabled planner still reports [`Decision::Skip`]
/// rather than lying about a split it will not act on.
#[must_use]
pub fn decide(enabled: bool, guards: CheapGuards, quiet: bool, frontier: &Frontier) -> Decision {
    if !enabled || guards.short_circuits() || quiet {
        return Decision::Skip;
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
                &frontier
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
            decide(true, CheapGuards::default(), true, &Frontier::default()),
            Decision::Skip
        );
    }

    /// §3's acceptance criterion: a planner turn fires IFF the frontier branches.
    #[test]
    fn the_split_fires_iff_the_frontier_branches() {
        let single = Frontier {
            ready_by_goal: [("g".to_string(), 1)].into_iter().collect(),
        };
        assert_eq!(
            Split::of(&single),
            Split::Collapse,
            "one goal, one ready subtask"
        );

        let two_subtasks = Frontier {
            ready_by_goal: [("g".to_string(), 2)].into_iter().collect(),
        };
        assert_eq!(Split::of(&two_subtasks), Split::Planner);

        let two_goals = Frontier {
            ready_by_goal: [("g1".to_string(), 1), ("g2".to_string(), 1)]
                .into_iter()
                .collect(),
        };
        assert_eq!(Split::of(&two_goals), Split::Planner);

        // An open goal with nothing ready is not yet decomposed — that is a branch too.
        let undecomposed = Frontier {
            ready_by_goal: [("g".to_string(), 0)].into_iter().collect(),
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
        };
        assert_eq!(
            decide(false, CheapGuards::default(), false, &branchy),
            Decision::Skip
        );
        assert_eq!(
            decide(true, CheapGuards::default(), false, &branchy),
            Decision::Planner
        );
    }
}
