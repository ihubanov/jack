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
//! ## Size comes from `JACK_GRAPH_WORKERS`, default 1
//!
//! `Pool::new` already resolves the pool size from that variable and clamps it to
//! `1..=MAX_WORKERS` ([`jack_graph::workers::workers_from_env`]), so unset — or unparseable — is
//! one worker, which is the same single-executor path the loop has today. This module adds no
//! second interpretation of the variable.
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
use jack_graph::{Graph, Journal, NodeKind, NodeState};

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

/// Work every ready subtask in `journal`'s graph with a pool of `JACK_GRAPH_WORKERS` workers.
///
/// `claims_dir` is where the CAS files live; `execute` runs one subtask and reports what it spent.
/// The pool size comes from the environment, so an unset variable is today's single worker and
/// the caller passes no knob.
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
    Pool::new(&claims, journal).run(&ready, execute)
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
}
