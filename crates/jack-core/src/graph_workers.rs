//! #612 Stage 3 (#609 §5): run the ready subtasks of the persisted graph through a worker pool.
//!
//! [`jack_graph::workers::Pool`] is the concurrency: it claims a row by CAS, executes it, keeps its
//! lease alive, and retires it. What it deliberately does not do is decide **which** rows to offer
//! — its own docs say that filter belongs to the planner. This module is that filter plus the
//! wiring, so a caller holds one function instead of three types.
//!
//! ## The seam is parameterised on purpose
//!
//! Nothing here knows where a session keeps its claim directory, what its journal path is, or what
//! executing one subtask means. Those are the caller's, passed in: `#610` MR 5 ("the graph is the
//! record") owns the loop that will call this, and the executor is whatever that loop does per
//! subtask. Keeping those three as parameters is what lets this land without a second guess about
//! an architecture that is still in flight, and it is why no file this module touches is one of
//! MR 5's.
//!
//! ## Whether a pool runs is the graph pilot's one switch (#609)
//!
//! [`pool_workers`] is the gate: it asks [`crate::planner::GraphSwitch`] first, so a pilot that is
//! off (`JACK_GRAPH=0`, or a falsy deprecated alias) never stands a pool up no matter what size was
//! asked for. When the pilot is on, the **width is computed, not configured** — see
//! [`planned_width`]: it is the number of ready subtasks that are mutually independent, bounded by
//! the operator's cap (`JACK_GRAPH_MAX_WORKERS`, default and ceiling
//! [`jack_graph::workers::MAX_WORKERS`]).
//!
//! So "the pilot is on by default" opens the gate; it does not, by itself, start a second executor.
//! A width of one — and that is what every plan gets until its subtasks declare what they write —
//! means the loop's own single inference stays the executor, which is the state the f2474f74 re-run
//! measured (workers=1 in both arms, 15 and 17 of 25 against a 17 baseline).
//!
//! ## Independence is declared, and counted in code
//!
//! The model judges the decomposition; code counts the width. A subtask declares the files it
//! writes in its `write_set` node field, and two subtasks are independent only when those sets are
//! disjoint. A subtask that declares nothing is **not** independent of anything — the rule is
//! "unknown means serialise", because running two executors over the same file is how a parallel
//! plan loses work, and silence is not evidence of disjointness.
//!
//! ## Why this is UNWIRED
//!
//! Like [`crate::planner`], this lands callable but uncalled. A pool with no live caller is not a
//! feature: it is the seam the next MR needs, landed early so that MR is a call site rather than
//! three types and a decision. `#612`'s §9 measurement (steps, tokens, cost per row, N=1 vs N>1)
//! becomes possible the moment that call site exists — until then those columns have no producer,
//! which is exactly why this module reports the [`RunReport`] it was given rather than estimating
//! any of them.

use std::path::PathBuf;

use jack_graph::claims::{Claims, Failure};
use jack_graph::workers::{Pool, PoolError, RunReport, Spent};
use jack_graph::{EdgeKind, Graph, GraphEvent, Journal, NodeKind, NodeState};

/// The subtask ids a run should offer: every subtask that is neither `done` nor `exhausted`.
///
/// This mirrors [`crate::planner::Frontier`]'s readiness rule rather than inventing a second one —
/// an absent state reads as open, so a subtask whose state was never recorded is work to do. A
/// completed row leaves no claim file behind, so the CAS would hand it out again quite happily;
/// this filter is what stops a resumed run from redoing finished work.
///
/// Ids are sorted, because the graph's node iterator is a hash map's and a run that offered rows in
/// a different order on every start would make a report unreproducible for no benefit.
#[must_use]
pub fn ready_subtasks(graph: &Graph) -> Vec<String> {
    let mut ready: Vec<String> = graph
        .nodes()
        .filter(|node| node.kind == NodeKind::Subtask)
        .filter(|node| {
            !matches!(
                graph.state(&node.id),
                Some(NodeState::Done) | Some(NodeState::Exhausted)
            )
        })
        .map(|node| node.id.clone())
        .collect();
    ready.sort();
    ready
}

/// Work every ready subtask in `journal`'s graph with a pool whose width is this frontier's
/// independent count, bounded by the operator's cap (#609).
///
/// `claims_dir` is where the CAS files live; `execute` runs one subtask and reports what it spent.
/// The width is [`planned_width`] — computed from the ready set, never configured — so a plan whose
/// subtasks declare no `write_set` gets one worker and takes exactly the single-executor path it
/// took before this width existed. Whether to call this at all is the graph pilot's switch, checked
/// by [`pool_workers`].
///
/// # Errors
///
/// [`PoolError`] when the claim store or the journal fails — a store fault, not a task failure. A
/// subtask that fails is not an error: it is a row with an [`jack_graph::workers::Outcome`], tallied
/// in the returned report. An unreadable journal is returned as
/// [`PoolError::Journal`] rather than treated as an empty graph, because silently running "no
/// work" over a corrupt record would look identical to a finished plan.
pub fn run_ready<F>(
    journal: &Journal,
    claims_dir: impl Into<PathBuf>,
    execute: F,
) -> Result<RunReport, PoolError>
where
    F: Fn(&str) -> Result<Spent, Failure> + Sync,
{
    let graph = journal.replay()?;
    let ready = ready_subtasks(&graph);
    // Nothing ready is not a failure, and it is not worth standing up a pool to prove it: the
    // scope, the sweep and the worker threads all cost more than the answer.
    if ready.is_empty() {
        return Ok(RunReport::default());
    }
    let claims = Claims::new(claims_dir);
    let width = planned_width(&graph, &ready, max_width());
    Pool::new(&claims, journal)
        .with_workers(width)
        .run(&ready, execute)
}

/// The width this round should run at: the independent ready count, bounded by `cap` (#609).
///
/// Split out from [`run_ready`] so the number is testable on its own — the invariant "a linear plan
/// runs one worker" is a property of this function, not of a thread schedule, and pinning it here
/// is what makes the claim checkable without an inference or a pool.
#[must_use]
pub fn planned_width(graph: &Graph, ready: &[String], cap: usize) -> usize {
    // At least one: a single ready subtask is one executor, and `Pool` treats zero as one anyway.
    independent_ready(graph, ready).len().clamp(1, cap.max(1))
}

/// The widest a pool may be: the operator's cap, lowerable by `JACK_GRAPH_MAX_WORKERS` and never
/// above [`jack_graph::workers::MAX_WORKERS`] (#609).
#[must_use]
pub fn max_width() -> usize {
    jack_graph::workers::max_width_from_env()
}

/// How many workers this frontier supports — **computed, not configured** (#609).
///
/// `min(the largest set of ready subtasks that are mutually independent, `cap`)`. This is the whole
/// of "the model judges, code counts": nothing here asks a model anything, and nothing here trusts a
/// configured size.
///
/// ## What independence means
///
/// Two subtasks are independent when the sets of files they will write are **disjoint**. Each
/// subtask declares its files in the `write_set` field of its node, as an array of path strings. A
/// subtask that declares nothing is independent of nothing, so it is never counted beside a peer —
/// "unknown means serialise". A subtask that declares an **empty** array is making the opposite
/// claim — "I write nothing" — and is therefore independent of every peer, which is what lets a
/// read-only denomination run beside a writer (#609). This is the guard the design puts in **code**
/// rather than in a prompt: a prompt can be ignored, and this cannot.
///
/// A single ready subtask independently supports a width of one. Zero ready subtasks support zero,
/// which the caller reads as "no pool" and which keeps a linear plan on the single-executor path.
///
/// ## Why greedy is the right answer here
///
/// Choosing the largest set of pairwise-disjoint sets is a maximum-independent-set problem, which is
/// NP-hard in general; a greedy pass in a fixed order is not. That is acceptable because this number
/// is a **guard**, not an optimum: any set of mutually disjoint subtasks is safe to run together, and
/// a smaller set is only slower, never wrong. Taking them in sorted-id order also makes the answer
/// reproducible, which is worth more than a better packing — the decision has to be the same on two
/// runs of the same graph or a report cannot be compared.
#[must_use]
pub fn independent_ready(graph: &Graph, ready: &[String]) -> Vec<String> {
    let mut chosen: Vec<String> = Vec::new();
    // Every file claimed by a subtask already chosen for this round.
    let mut taken: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for id in ready {
        let Some(node) = graph.node(id) else { continue };
        let Some(files) = write_set_of(&node.fields) else {
            // Undeclared: it runs alone. Not an error — the plan simply did not say, and silence
            // must never be read as "disjoint from everything".
            continue;
        };
        // A DECLARED empty set is the opposite claim: "I write nothing". That is independent of
        // every peer, so it is always counted and contributes nothing to `taken`. Only an ABSENT
        // field serialises — the two cases used to be conflated, which made the whole width inert
        // because a read-only subtask could never vouch for itself (#609).
        if !files.is_empty() && files.iter().any(|f| taken.contains(f)) {
            continue;
        }
        taken.extend(files.iter().cloned());
        chosen.push(id.clone());
    }
    chosen
}

/// The files a subtask declares it will write, or `None` when it declares nothing.
///
/// `None` and `Some(empty)` are **not** the same to [`independent_ready`], and keeping them distinct
/// is what makes the width reachable at all: an absent field means "the plan did not say", which must
/// serialise, while an empty array is a positive claim — "I write nothing" — which is independent of
/// every peer. Collapsing the two left every read-only subtask un-vouchable, so no real plan could
/// ever declare independence (#609).
fn write_set_of(fields: &serde_json::Value) -> Option<std::collections::BTreeSet<String>> {
    let raw = fields.get("write_set")?.as_array()?;
    Some(
        raw.iter()
            .filter_map(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_string())
            .collect(),
    )
}

/// The widest this process **may** run a pool: `1` when the pilot is off, else the operator's cap
/// (#609).
///
/// This is the cheap, graph-free gate the loop checks before it touches the store: if it returns
/// `1`, no pool can ever run this turn and nothing more needs reading. It is deliberately **not**
/// the width — the width is per-frontier and is decided by [`planned_width`] inside
/// [`run_graph_workers`]. Returning the cap here is what lets a plan with declared, disjoint write
/// sets reach a pool at all; a plan that declares none is still stopped one layer down, at width
/// one, exactly as before.
///
/// Since #609 the pilot is one switch, so this asks [`crate::planner::GraphSwitch`] rather than
/// reading an on/off variable of its own, and the cap comes from `JACK_GRAPH_MAX_WORKERS`. The
/// pre-#609 `JACK_GRAPH_WORKERS` name is no longer read here as a size; it survives only as the
/// pilot's deprecated off-alias, which [`crate::planner::GraphSwitch`] handles.
#[must_use]
pub fn pool_workers() -> usize {
    if !crate::planner::GraphSwitch::from_env().enabled {
        return 1;
    }
    max_width()
}

/// #612 Stage 3: the pool's executor — "run one subtask, report what it produced".
///
/// A named alias because clippy is right that the bare type is unreadable at every use site, and
/// because two sides have to agree on it: jack-core stores it, the CLI builds it over its own
/// runtime handle. Synchronous by construction — [`jack_graph::workers::Pool::run`] executes on OS
/// threads and jack-core's lib carries no tokio on purpose, so the awaiting stays on the side that
/// owns a runtime.
///
/// #609 (3): the third argument is the subtask's **declared write set**, read off the node by
/// [`run_graph_workers`] — the one place that already has the replayed graph. `None` means the plan
/// declared nothing (so no claim exists to enforce against); `Some(empty)` is a positive claim that
/// the subtask writes nothing, which makes every write a violation. Carrying it here is what lets
/// the executor hand it to the child and refuse a write outside it, rather than trusting a prompt.
pub type GraphExecute =
    std::sync::Arc<dyn Fn(&str, &str, Option<Vec<String>>) -> SubtaskRun + Send + Sync>;

/// What running one subtask produced, in the terms the pool needs.
///
/// The bridge between a sub-agent dispatch and the pool: dispatch is async and returns a
/// [`ToolOutput`]; the pool is synchronous and wants a [`Spent`] or a [`Failure`]. This type is the
/// settled answer the caller hands back, so **core never blocks on a runtime** — jack-core's lib
/// deliberately carries no tokio dependency ("the lib itself stays runtime-agnostic", Cargo.toml),
/// and the one place a `block_on` is *safe* (an OS thread the pool owns) is also the one place it
/// cannot live. The caller that does own the runtime performs the await and constructs this.
#[derive(Debug, Clone)]
pub struct SubtaskRun {
    /// The sub-agent's report — the text written back as the observation.
    pub content: String,
    /// How the run ended, in the pool's two-class vocabulary.
    pub failure: Option<Failure>,
    /// What it used.
    pub spent: Spent,
}

impl SubtaskRun {
    /// A finished run: its report text and its wall time.
    #[must_use]
    pub fn done(content: impl Into<String>, wall_ms: u64) -> Self {
        Self {
            content: content.into(),
            failure: None,
            // The dispatch seam returns a `ToolOutput`, which carries no usage, so the token
            // columns stay 0 rather than being guessed. `steps` is the call itself.
            spent: Spent {
                steps: 1,
                wall_ms,
                ..Spent::default()
            },
        }
    }

    /// A failed run, classed as the pool should treat it.
    #[must_use]
    pub fn failed(failure: Failure, wall_ms: u64) -> Self {
        Self {
            content: String::new(),
            failure: Some(failure),
            spent: Spent {
                steps: 1,
                wall_ms,
                ..Spent::default()
            },
        }
    }
}

/// Pick the retry class for a failed sub-agent run.
///
/// The pool has exactly two: [`Failure::Transient`] puts the row back to `Open` for another
/// attempt, and [`Failure::Hard`] marks it `Exhausted` so it is never offered again. `is_error`
/// alone cannot tell them apart, so this is the conventional default and a caller with better
/// information (a provider fault it recognised) uses [`SubtaskRun::failed`] directly.
///
/// An error maps to [`Failure::Hard`]: re-running a deterministic failure burns the same wall time
/// to reach the same answer, and the pool retries only through its own `MAX_ATTEMPTS`.
#[must_use]
pub fn failure_for(is_error: bool) -> Option<Failure> {
    if is_error {
        Some(Failure::Hard)
    } else {
        None
    }
}

/// The prompt a subtask's sub-agent starts from: its own summary plus the observations it derives
/// from.
///
/// Both halves come off the graph, which is why this needs nothing but a [`Graph`]: the summary is
/// the node's `summary` field (falling back to the id, so a node without one still reads as a
/// task), and the antecedents are its `DerivedFrom` edges pointing at observation nodes. Only
/// observations are named, in a stable order, so the same subtask builds the same prompt twice.
#[must_use]
pub fn subtask_prompt(graph: &Graph, id: &str) -> String {
    let summary = graph
        .node(id)
        .and_then(|node| node.fields.get("summary"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or(id);
    let mut derived: Vec<String> = graph
        .edges()
        .iter()
        .filter(|edge| edge.from == id && edge.kind == EdgeKind::DerivedFrom)
        .map(|edge| edge.to.clone())
        .collect();
    derived.sort_unstable();
    derived.dedup();
    let mut prompt = summary.to_string();
    if !derived.is_empty() {
        prompt.push_str("\n\nDerived from these observations:");
        for antecedent in derived {
            prompt.push_str("\n- ");
            prompt.push_str(&antecedent);
        }
    }
    prompt
}

/// Record a subtask's result as an observation node it `yields`.
///
/// Two appends, in this order: the node, then the edge — because a `Yields` edge whose target does
/// not exist yet would be the one shape [`jack_graph::GraphEvent::apply`] refuses. The node id is
/// derived from the subtask and carries the wall time, so a second run of the same subtask adds a
/// second observation instead of overwriting the first: the graph is a log of what happened, and a
/// retried row's earlier result is part of the record.
///
/// Best-effort by design: a subtask that ran was work that really happened, and a journal write
/// failing afterwards must not turn that success into a retry. The pool's own contract already
/// keeps a failed *claim* out of the report as a task failure.
fn append_observation(journal: &Journal, subtask: &str, content: &str, wall_ms: u64) {
    let id = format!("{subtask}#result-{wall_ms}");
    let node = GraphEvent::Node {
        id: id.clone(),
        kind: NodeKind::Observation,
        ts: wall_ms,
        fields: serde_json::json!({
            "summary": content.chars().take(280).collect::<String>(),
            "source": "graph-worker",
            "confidence": 1.0,
        }),
    };
    let edge = GraphEvent::Edge {
        from: subtask.to_string(),
        to: id,
        kind: EdgeKind::Yields,
    };
    let _ = journal.append(&node).and_then(|()| journal.append(&edge));
}

/// Run this session's ready subtasks through a pool, one sub-agent per subtask.
///
/// This is the arm the loop calls when [`pool_workers`] is greater than one. `execute` is the
/// caller's own "run one subtask" — synchronous, because [`Pool::run`] executes on
/// `std::thread::scope` OS threads and a future has nowhere to live on them. The caller that owns
/// the session runtime is the one that awaits the sub-agent dispatch and hands back a
/// [`SubtaskRun`]; see that type for why the bridge is not in core.
///
/// The prompt is the subtask's own summary plus the observations it yields from — the graph is the
/// record, so the ground the sub-agent starts from is already on it. Each result is written back as
/// an [`NodeKind::Observation`] node and a [`EdgeKind::Yields`] edge, which the graph requires to
/// point at an observation ([`jack_graph::GraphError::YieldsNotObservation`] otherwise).
///
/// # Errors
///
/// [`PoolError`] when the claim store or journal faults — a store fault, not a task failure. A
/// subtask that fails is an [`jack_graph::workers::Outcome`] row in the returned report.
pub fn run_graph_workers(
    journal: &Journal,
    claims_dir: impl Into<PathBuf> + Send,
    execute: impl Fn(&str, &str, Option<Vec<String>>) -> SubtaskRun + Sync,
) -> Result<RunReport, PoolError> {
    let graph = journal.replay()?;
    // #609: the width is decided per frontier inside `run_ready` (`planned_width`), never here.
    // There is deliberately NO early return at width one: a pool of one is still a pool, it claims
    // and executes the row, and that is exactly what this function did before the width existed.
    // Returning an empty report here instead would leave the row unclaimed, which is a different
    // thing from "run it on one worker" — and it is the caller (`agent.rs`, via `pool_workers`)
    // that decides whether a frontier goes through the loop's own inference or through a pool.
    let claims_dir: PathBuf = claims_dir.into();
    run_ready(journal, claims_dir, |id| {
        let started = std::time::Instant::now();
        // #609 (3): the declared set, read off the replayed node — this is the one place that has
        // the graph, so the executor never has to re-open the journal to learn its own claim.
        let declared = graph
            .node(id)
            .and_then(|node| write_set_of(&node.fields))
            .map(|files| files.into_iter().collect::<Vec<_>>());
        let run = execute(id, &subtask_prompt(&graph, id), declared);
        let wall_ms = run
            .spent
            .wall_ms
            .max(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
        if let Some(failure) = run.failure {
            return Err(failure);
        }
        // Record what the sub-agent produced as an observation the next subtask can derive from.
        append_observation(journal, id, &run.content, wall_ms);
        Ok(Spent {
            steps: run.spent.steps,
            input_tokens: run.spent.input_tokens,
            output_tokens: run.spent.output_tokens,
            cost_micros: run.spent.cost_micros,
            wall_ms,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use jack_graph::{EdgeKind, GraphEvent, NodeState};
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    /// A counter, so a test can tell "one worker" from "one worker per row" from "race".
    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jack-graph-workers-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    /// A graph holding one goal and `subtasks`, all spawned off it.
    fn graph_with(goal: &str, subtasks: &[&str]) -> Graph {
        let mut graph = Graph::default();
        let mut events = vec![GraphEvent::Node {
            id: goal.to_string(),
            kind: NodeKind::Goal,
            ts: 1,
            fields: json!({}),
        }];
        for (i, id) in subtasks.iter().enumerate() {
            events.push(GraphEvent::Node {
                id: (*id).to_string(),
                kind: NodeKind::Subtask,
                ts: 2 + i as u64,
                fields: json!({ "priority": 1 }),
            });
            events.push(GraphEvent::Edge {
                from: goal.to_string(),
                to: (*id).to_string(),
                kind: EdgeKind::Spawns,
            });
        }
        for event in &events {
            graph.apply(event).expect("apply");
        }
        graph
    }

    #[test]
    fn ready_is_every_subtask_that_is_not_finished() {
        let mut graph = graph_with("g", &["open", "done", "exhausted", "blocked"]);
        graph
            .apply(&GraphEvent::State {
                id: "done".into(),
                state: NodeState::Done,
                ts: 10,
            })
            .expect("state");
        graph
            .apply(&GraphEvent::State {
                id: "exhausted".into(),
                state: NodeState::Exhausted,
                ts: 11,
            })
            .expect("state");
        graph
            .apply(&GraphEvent::State {
                id: "blocked".into(),
                state: NodeState::Blocked,
                ts: 12,
            })
            .expect("state");

        assert_eq!(
            ready_subtasks(&graph),
            vec!["blocked".to_string(), "open".to_string()],
            "done and exhausted are finished; an absent state reads as open"
        );
    }

    #[test]
    fn the_goal_is_never_offered_as_work() {
        let graph = graph_with("g", &["only"]);
        assert_eq!(ready_subtasks(&graph), vec!["only".to_string()]);
    }

    #[test]
    fn an_empty_journal_offers_nothing_and_runs_no_worker() {
        let dir = scratch("empty");
        let journal = Journal::new(dir.join("g.ndjson"));
        let ran = AtomicUsize::new(0);
        let report = run_ready(&journal, dir.join("claims"), |_id| {
            ran.fetch_add(1, Ordering::Relaxed);
            Ok(Spent::default())
        })
        .expect("no store fault");
        assert_eq!(report.claimed, 0);
        assert!(report.tasks.is_empty());
        assert_eq!(ran.load(Ordering::Relaxed), 0, "an empty plan runs nothing");
    }

    #[test]
    fn one_worker_executes_every_ready_row_once() {
        let dir = scratch("one");
        let journal = Journal::new(dir.join("g.ndjson"));
        for event in [
            GraphEvent::Node {
                id: "g".into(),
                kind: NodeKind::Goal,
                ts: 1,
                fields: json!({}),
            },
            GraphEvent::Node {
                id: "a".into(),
                kind: NodeKind::Subtask,
                ts: 2,
                fields: json!({}),
            },
            GraphEvent::Node {
                id: "b".into(),
                kind: NodeKind::Subtask,
                ts: 3,
                fields: json!({}),
            },
        ] {
            journal.append(&event).expect("append");
        }

        let calls: Mutex<HashMap<String, usize>> = Mutex::new(HashMap::new());
        let report = run_ready(&journal, dir.join("claims"), |id| {
            *calls
                .lock()
                .expect("lock")
                .entry(id.to_string())
                .or_insert(0) += 1;
            Ok(Spent {
                steps: 1,
                ..Spent::default()
            })
        })
        .expect("no store fault");

        assert_eq!(report.claimed, 2, "one worker claims both rows in its pass");
        assert_eq!(report.done, 2);
        let calls = calls.into_inner().expect("lock");
        for id in ["a", "b"] {
            assert_eq!(calls.get(id).copied().unwrap_or(0), 1, "{id} ran once");
        }
        assert_eq!(report.spent().steps, 2, "steps are the rows' sum");
        assert_eq!(
            journal.replay().expect("replay").state("a"),
            Some(NodeState::Done),
            "a finished row is recorded done"
        );
    }

    #[test]
    fn four_workers_still_execute_each_row_exactly_once() {
        // The property the CAS exists for: N>1 changes who runs a row, never how often. Six rows
        // over four workers means some workers meet on the same row, which is the interesting case.
        let dir = scratch("four");
        let journal = Journal::new(dir.join("g.ndjson"));
        let ids = ["s0", "s1", "s2", "s3", "s4", "s5"];
        journal
            .append(&GraphEvent::Node {
                id: "g".into(),
                kind: NodeKind::Goal,
                ts: 1,
                fields: json!({}),
            })
            .expect("append");
        for (i, id) in ids.iter().enumerate() {
            journal
                .append(&GraphEvent::Node {
                    id: (*id).to_string(),
                    kind: NodeKind::Subtask,
                    ts: 2 + i as u64,
                    fields: json!({}),
                })
                .expect("append");
        }

        let calls: Mutex<HashMap<String, usize>> = Mutex::new(HashMap::new());
        let workers = 4;
        let report = Pool::new(&Claims::new(dir.join("claims")), &journal)
            .with_workers(workers)
            .run(&ready_subtasks(&journal.replay().expect("replay")), |id| {
                *calls
                    .lock()
                    .expect("lock")
                    .entry(id.to_string())
                    .or_insert(0) += 1;
                Ok(Spent::default())
            })
            .expect("no store fault");

        assert_eq!(report.claimed, ids.len(), "all rows claimed across workers");
        assert_eq!(report.done, ids.len());
        let calls = calls.into_inner().expect("lock");
        for id in ids {
            assert_eq!(
                calls.get(id).copied().unwrap_or(0),
                1,
                "{id} executed exactly once across {workers} workers"
            );
        }
    }

    #[test]
    fn a_transient_failure_returns_the_row_to_open() {
        let dir = scratch("transient");
        let journal = Journal::new(dir.join("g.ndjson"));
        journal
            .append(&GraphEvent::Node {
                id: "flaky".into(),
                kind: NodeKind::Subtask,
                ts: 1,
                fields: json!({}),
            })
            .expect("append");

        let report = run_ready(&journal, dir.join("claims"), |_id| Err(Failure::Transient))
            .expect("a failing subtask is not a pool error");

        assert_eq!(report.retried, 1);
        assert_eq!(
            journal.replay().expect("replay").state("flaky"),
            Some(NodeState::Open),
            "transient means try again, not give up"
        );
    }

    #[test]
    fn a_hard_failure_exhausts_the_row() {
        let dir = scratch("hard");
        let journal = Journal::new(dir.join("g.ndjson"));
        journal
            .append(&GraphEvent::Node {
                id: "broken".into(),
                kind: NodeKind::Subtask,
                ts: 1,
                fields: json!({}),
            })
            .expect("append");

        let report = run_ready(&journal, dir.join("claims"), |_id| Err(Failure::Hard))
            .expect("a failing subtask is not a pool error");

        assert_eq!(report.exhausted, 1);
        assert_eq!(
            journal.replay().expect("replay").state("broken"),
            Some(NodeState::Exhausted),
            "hard means never hand it out unchanged again"
        );
        assert!(
            ready_subtasks(&journal.replay().expect("replay")).is_empty(),
            "an exhausted row is not offered again"
        );
    }

    // ---- #612 Stage 3: the wiring itself ----

    // Every claim below is about the *wiring* — which rows are offered, what prompt they get, what
    // is written back, and how a failure is classed — and none of it needs an inference. The
    // executor is a plain closure, so these run on a machine with no provider (the Jetson, CI).

    #[test]
    fn an_undeclared_plan_runs_at_width_one_however_large_the_cap_is() {
        // The load-bearing invariant (#609): the cap is a ceiling, not a size. A plan whose
        // subtasks declare no `write_set` computes a width of one even when the operator has raised
        // the cap as far as it goes — so "default ON" cannot put a second executor behind work that
        // never said it was independent.
        let graph = graph_with("g", &["a", "b", "c"]);
        let ready = ready_subtasks(&graph);
        assert_eq!(ready.len(), 3, "three subtasks are ready");
        assert_eq!(
            planned_width(&graph, &ready, jack_graph::workers::MAX_WORKERS),
            1,
            "no declared write sets means no parallelism, whatever the cap says"
        );
        // The CAP defaults to the ceiling. Asserted through the pure parse, not `max_width()`,
        // because the latter reads the process environment that every test in this binary shares.
        assert_eq!(
            jack_graph::workers::max_width_from(None),
            jack_graph::workers::MAX_WORKERS,
            "an unset cap is the ceiling; the WIDTH is what stays at one"
        );
    }

    /// A graph whose subtasks each declare a `write_set` at construction.
    ///
    /// Declared in the `Node` event itself rather than by re-applying a second `Node` for the same
    /// id: `Graph::apply` refuses a duplicate id, so "amend the node later" is not a thing the
    /// journal supports — the first record is the node.
    ///
    /// `None` omits the field entirely, which is a different claim from `Some(&[])`: the first says
    /// nothing, the second says "I write nothing". A helper that could only write the key could not
    /// express the distinction the width turns on.
    fn graph_with_write_sets(goal: &str, sets: &[(&str, Option<&[&str]>)]) -> Graph {
        let mut graph = Graph::default();
        graph
            .apply(&GraphEvent::Node {
                id: goal.to_string(),
                kind: NodeKind::Goal,
                ts: 1,
                fields: json!({}),
            })
            .expect("goal");
        for (i, (id, files)) in sets.iter().enumerate() {
            let fields = match files {
                Some(files) => json!({ "write_set": files }),
                None => json!({}),
            };
            graph
                .apply(&GraphEvent::Node {
                    id: (*id).to_string(),
                    kind: NodeKind::Subtask,
                    ts: 2 + i as u64,
                    fields,
                })
                .expect("subtask");
            graph
                .apply(&GraphEvent::Edge {
                    from: goal.to_string(),
                    to: (*id).to_string(),
                    kind: EdgeKind::Spawns,
                })
                .expect("edge");
        }
        graph
    }

    #[test]
    fn subtasks_with_disjoint_write_sets_are_independent_up_to_the_cap() {
        let graph = graph_with_write_sets(
            "g",
            &[
                ("a", Some(&["x.rs"][..])),
                ("b", Some(&["y.rs"][..])),
                ("c", Some(&["z.rs"][..])),
                ("d", Some(&["w.rs"][..])),
            ],
        );
        let ready = ready_subtasks(&graph);
        assert_eq!(ready.len(), 4, "four ready subtasks");
        assert_eq!(
            planned_width(&graph, &ready, 3),
            3,
            "four disjoint subtasks, capped at three"
        );
        assert_eq!(
            planned_width(&graph, &ready, 8),
            4,
            "and all four when the cap allows it"
        );
    }

    #[test]
    fn two_subtasks_sharing_a_file_never_share_a_round() {
        // The code-side guard the design asks for: a shared file is not a shared round. `a` and `b`
        // both write `shared.rs`, so at most one of them may be counted beside a peer.
        let graph = graph_with_write_sets(
            "g",
            &[
                ("a", Some(&["shared.rs", "a.rs"][..])),
                ("b", Some(&["shared.rs", "b.rs"][..])),
            ],
        );
        let ready = ready_subtasks(&graph);
        let chosen = independent_ready(&graph, &ready);
        assert_eq!(
            chosen.len(),
            1,
            "a shared file means they cannot run together: {chosen:?}"
        );
    }

    #[test]
    fn a_declared_empty_set_is_independent_but_an_absent_one_serialises() {
        // The distinction the width turns on (#609). A subtask whose field is present but empty has
        // made a claim — "I write nothing" — so it is independent of every peer and is always
        // counted. A subtask with NO field has claimed nothing, so it may write anything and must
        // never be counted beside a peer. This used to be one behaviour, which made every real plan
        // serial no matter how it was decomposed.
        let nothing: &[&str] = &[];
        let empty = graph_with_write_sets(
            "g",
            &[
                ("a", Some(nothing)),
                ("b", Some(nothing)),
                ("c", Some(nothing)),
            ],
        );
        let ready = ready_subtasks(&empty);
        assert_eq!(ready.len(), 3, "three ready subtasks");
        assert_eq!(
            planned_width(&empty, &ready, 8),
            3,
            "three subtasks that write nothing are independent of everything"
        );

        // An empty subtask does not COLLIDE with a declared one either: it claims no file, so it
        // can never be the reason a peering is refused.
        let mixed = graph_with_write_sets(
            "g",
            &[
                ("declared", Some(&["known.rs"][..])),
                ("empty", Some(&[][..])),
            ],
        );
        assert_eq!(
            planned_width(&mixed, &ready_subtasks(&mixed), 8),
            2,
            "a read-only subtask is independent of a writer"
        );

        // Silence is the case that still serialises, and it serialises ALL peers — the declared
        // one included, because an undeclared subtask could write `known.rs` itself.
        let silent = graph_with_write_sets(
            "g",
            &[("declared", Some(&["known.rs"][..])), ("silent", None)],
        );
        assert_eq!(
            planned_width(&silent, &ready_subtasks(&silent), 8),
            1,
            "one undeclared subtask caps the whole frontier at one"
        );
    }

    #[test]
    fn a_subtask_prompt_carries_its_summary_and_observations() {
        let mut graph = graph_with("g", &["a"]);
        graph
            .apply(&GraphEvent::Node {
                id: "seen".into(),
                kind: NodeKind::Observation,
                ts: 5,
                fields: json!({ "summary": "the build was green" }),
            })
            .expect("apply");
        graph
            .apply(&GraphEvent::Edge {
                from: "a".into(),
                to: "seen".into(),
                kind: EdgeKind::DerivedFrom,
            })
            .expect("apply");

        let prompt = subtask_prompt(&graph, "a");
        // `graph_with` writes no summary, so the id stands in for one — a node without a summary
        // still has to read as a task rather than as an empty prompt.
        assert!(prompt.contains('a'), "the subtask names itself: {prompt:?}");
        assert!(
            prompt.contains("seen"),
            "the observation it derives from is named: {prompt:?}"
        );
        assert!(
            prompt.contains("Derived from"),
            "the observations are framed, not just appended: {prompt:?}"
        );
    }

    #[test]
    fn a_pooled_subtask_gets_its_prompt_and_yields_an_observation() {
        let dir = scratch("pooled");
        let journal = Journal::new(dir.join("g.ndjson"));
        journal
            .append(&GraphEvent::Node {
                id: "a".into(),
                kind: NodeKind::Subtask,
                ts: 1,
                fields: json!({ "summary": "do the thing" }),
            })
            .expect("append");
        // What the executor saw, so the assertions are about the seam rather than a mock.
        let prompts: Mutex<Vec<String>> = Mutex::new(Vec::new());

        let report = run_graph_workers(&journal, dir.join("claims"), |_id, prompt, _declared| {
            prompts.lock().expect("lock").push(prompt.to_string());
            SubtaskRun::done("the subtask finished", 7)
        })
        .expect("no store fault");

        assert_eq!(report.claimed, 1, "the one ready row was claimed");
        assert_eq!(report.done, 1, "and it succeeded");
        assert_eq!(
            prompts.into_inner().expect("lock"),
            vec!["do the thing".to_string()],
            "the sub-agent's prompt is the subtask's own summary"
        );
        assert_eq!(
            report.spent().wall_ms,
            7,
            "the row reports the wall time its executor observed"
        );
        // The result is on the graph as an observation the subtask yields, which is what makes a
        // later subtask able to derive from it.
        let graph = journal.replay().expect("replay");
        let observations: Vec<&jack_graph::Node> = graph
            .nodes()
            .filter(|node| node.kind == NodeKind::Observation)
            .collect();
        assert_eq!(observations.len(), 1, "exactly one observation was written");
        assert!(
            graph.edges().iter().any(|edge| edge.from == "a"
                && edge.kind == EdgeKind::Yields
                && edge.to == observations[0].id),
            "the subtask yields the observation it produced"
        );
    }

    #[test]
    fn a_failed_sub_agent_exhausts_its_row_and_writes_no_observation() {
        let dir = scratch("pooled-fail");
        let journal = Journal::new(dir.join("g.ndjson"));
        journal
            .append(&GraphEvent::Node {
                id: "a".into(),
                kind: NodeKind::Subtask,
                ts: 1,
                fields: json!({}),
            })
            .expect("append");
        let report = run_graph_workers(&journal, dir.join("claims"), |_id, _prompt, _declared| {
            SubtaskRun::failed(Failure::Hard, 3)
        })
        .expect("a failing subtask is not a pool error");

        assert_eq!(report.exhausted, 1, "a hard failure exhausts the row");
        let graph = journal.replay().expect("replay");
        assert_eq!(
            graph.state("a"),
            Some(NodeState::Exhausted),
            "and it is never offered again"
        );
        assert_eq!(
            graph
                .nodes()
                .filter(|node| node.kind == NodeKind::Observation)
                .count(),
            0,
            "a failed run contributes no observation to derive from"
        );
    }

    /// #609 (4): the end-to-end proof that the computed width is REAL — a branching plan that
    /// declares disjoint sets actually reaches the pool at more than one worker, and one whose sets
    /// overlap stays at one.
    ///
    /// Every earlier test pins `planned_width`, which is a pure function of the graph: it proves the
    /// arithmetic and nothing about execution. This drives the same journal through
    /// [`run_graph_workers`] and reads `max_width_used`, which the pool measures by bracketing each
    /// execution with an in-flight counter. If the width were computed and then ignored, the plan
    /// would still run one-at-a-time and this is the assertion that would notice.
    ///
    /// The executor holds every worker that enters until all expected peers have arrived (bounded,
    /// so a genuine serialisation fails the test instead of hanging it). That makes "they overlapped"
    /// an observation rather than a hope about thread timing.
    #[test]
    fn a_disjoint_plan_runs_wide_and_an_overlapping_one_runs_narrow() {
        // Wide: three subtasks, three disjoint files. The frontier supports three, so the pool runs
        // three, and the executor can actually be inside three calls at once — unless the operator
        // has lowered the cap, in which case the honest expectation is the cap.
        let expected = max_width().clamp(1, 3);
        let dir = scratch("pool-wide");
        let journal = Journal::new(dir.join("g.ndjson"));
        journal
            .append(&GraphEvent::Node {
                id: "g".into(),
                kind: NodeKind::Goal,
                ts: 1,
                fields: json!({}),
            })
            .expect("goal");
        for (i, (id, file)) in [("a", "a.rs"), ("b", "b.rs"), ("c", "c.rs")]
            .iter()
            .enumerate()
        {
            journal
                .append(&GraphEvent::Node {
                    id: (*id).to_string(),
                    kind: NodeKind::Subtask,
                    ts: 2 + i as u64,
                    fields: json!({ "write_set": [file] }),
                })
                .expect("subtask");
            journal
                .append(&GraphEvent::Edge {
                    from: "g".into(),
                    to: (*id).to_string(),
                    kind: EdgeKind::Spawns,
                })
                .expect("edge");
        }

        // Every worker that enters announces itself and waits until as many peers as the cap allows
        // have arrived, so the executions genuinely overlap or the wait times out and the test
        // fails. The bound is the computed width, not a fixed three: under a lowered cap a serial
        // run is the CORRECT behaviour and must not be reported as a failure.
        let met = (AtomicUsize::new(0), Mutex::new(()));
        let wide = run_graph_workers(&journal, dir.join("claims"), |_id, _prompt, declared| {
            assert_eq!(
                declared.as_ref().map(Vec::len),
                Some(1),
                "the pool hands each worker the set its own node declared"
            );
            let arrived = met.0.fetch_add(1, Ordering::SeqCst) + 1;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while met.0.load(Ordering::SeqCst) < expected {
                assert!(
                    std::time::Instant::now() < deadline,
                    "only {arrived} worker(s) ever overlapped, expected {expected}: the pool ran serial"
                );
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            let _guard = met.1.lock().expect("lock");
            SubtaskRun::done("done", 1)
        })
        .expect("no store fault");
        assert_eq!(wide.done, 3, "all three subtasks finished");
        assert_eq!(
            wide.max_width_used, expected,
            "disjoint subtasks ran at the computed width, measured by the pool"
        );

        // Narrow: the same three subtasks, but every one of them writes the same file. Code must
        // refuse to pair them, so the pool runs one at a time and the measured width is one.
        let dir = scratch("pool-narrow");
        let journal = Journal::new(dir.join("g.ndjson"));
        journal
            .append(&GraphEvent::Node {
                id: "g".into(),
                kind: NodeKind::Goal,
                ts: 1,
                fields: json!({}),
            })
            .expect("goal");
        for (i, id) in ["a", "b", "c"].iter().enumerate() {
            journal
                .append(&GraphEvent::Node {
                    id: (*id).to_string(),
                    kind: NodeKind::Subtask,
                    ts: 2 + i as u64,
                    fields: json!({ "write_set": ["shared.rs"] }),
                })
                .expect("subtask");
            journal
                .append(&GraphEvent::Edge {
                    from: "g".into(),
                    to: (*id).to_string(),
                    kind: EdgeKind::Spawns,
                })
                .expect("edge");
        }
        let narrow = run_graph_workers(&journal, dir.join("claims"), |_id, _prompt, _declared| {
            SubtaskRun::done("done", 1)
        })
        .expect("no store fault");
        assert_eq!(narrow.done, 3, "all three still ran — one at a time");
        assert_eq!(
            narrow.max_width_used, 1,
            "a shared file means no two of them may ever run together"
        );
    }
}
