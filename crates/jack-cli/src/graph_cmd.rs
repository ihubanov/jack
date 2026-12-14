//! `jack graph resume|drop` — the mid-session verdict on rows a brief superseded (#276).
//!
//! #276 pauses every subtask older than the arriving brief, so the pool stops offering work from a
//! plan the operator has moved on from, and prints the ids plus the command to act on them. Until
//! this module existed that command did not exist: the only way back out of a quarantined row was
//! `JACK_RESUME_PLAN=1` at the *next* restart, which made the notice advice the operator could not
//! follow while the session they were in was still running, and left no way at all to RETIRE a row
//! a superseded plan no longer needs.
//!
//! Two verbs, both plain journal appends:
//!
//! * `resume` — the row is current again. `Open`, which is what the frontier dispatches; the pool
//!   replays the journal per round, so the very next round may claim it.
//! * `drop` — the row is retired. `Dropped` is terminal and out of the frontier for ever, so a
//!   later resume does not resurrect it (the state the `TodoWrite` retirement already writes when a
//!   model withdraws an item).
//!
//! ## Why `--journal` and not a session id
//!
//! The notice is printed by the run that holds the graph, so it can name the file directly; a
//! session lookup would add a scan and a slug derivation to a command whose whole input is a list
//! of ids that already came from that file. The path is printed in the notice for the same reason.
//!
//! ## Nothing is inferred
//!
//! Every id is checked: an id that is not on the journal, or is not a subtask, is named and skipped
//! rather than invented into the graph. A row already in the target state is reported as unchanged,
//! not as a failure, so a second identical call is harmless.
//!
//! ## Exit codes
//!
//! `0` every id applied (or was already in that state) · `1` at least one id was refused · `2` the
//! journal could not be read at all.

use std::path::PathBuf;
use std::process::ExitCode;

/// Which way the caller wants the rows moved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    Resume,
    Drop,
}

impl Verdict {
    /// The state a row ends in, and the word the report uses.
    fn state(self) -> jack_graph::NodeState {
        match self {
            Verdict::Resume => jack_graph::NodeState::Open,
            Verdict::Drop => jack_graph::NodeState::Dropped,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Verdict::Resume => "resumed",
            Verdict::Drop => "dropped",
        }
    }
}

/// The ids and the graph they address.
#[derive(Debug, clap::Args)]
pub(crate) struct GraphIdsArgs {
    /// The session's graph journal (`<config-home>/projects/<slug>/<id>.graph.ndjson`).
    #[arg(long = "journal", value_name = "path")]
    pub journal: PathBuf,
    /// The subtask ids to settle, as the notice printed them.
    #[arg(value_name = "id", required = true, num_args = 1..)]
    pub ids: Vec<String>,
}

/// `jack graph <verb>`. A command rather than a flag so a later verb (`list`) has somewhere to go.
#[derive(Debug, clap::Subcommand)]
pub(crate) enum GraphCommand {
    /// Re-open paused subtasks so the pool may dispatch them again
    #[command(hide = true)]
    Resume(GraphIdsArgs),
    /// Retire subtasks for good, out of the restored note and the frontier
    #[command(hide = true)]
    Drop(GraphIdsArgs),
}

/// Entry point for `jack graph resume|drop`.
pub(crate) fn run(command: &GraphCommand) -> ExitCode {
    match command {
        GraphCommand::Resume(args) => apply(args, Verdict::Resume),
        GraphCommand::Drop(args) => apply(args, Verdict::Drop),
    }
}

fn apply(args: &GraphIdsArgs, verdict: Verdict) -> ExitCode {
    let journal = jack_graph::Journal::new(&args.journal);
    // A journal that cannot be replayed is a refusal, not an empty graph: pretending the ids are
    // absent would read as "somebody already settled these" when nothing was written.
    let graph = match journal.replay() {
        Ok(graph) => graph,
        Err(err) => {
            eprintln!(
                "graph {}: could not read {}: {err}",
                verdict.word(),
                args.journal.display()
            );
            return ExitCode::from(2);
        }
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    let mut refused = 0usize;
    for id in &args.ids {
        let Some(node) = graph.node(id) else {
            eprintln!("graph {}: {id}: not on this journal", verdict.word());
            refused += 1;
            continue;
        };
        if node.kind != jack_graph::NodeKind::Subtask {
            eprintln!(
                "graph {}: {id}: is a {:?}, not a subtask",
                verdict.word(),
                node.kind
            );
            refused += 1;
            continue;
        }
        if graph.state(id) == Some(verdict.state()) {
            println!("{id}: already {}", verdict.word());
            continue;
        }
        if let Err(err) = journal.append(&jack_graph::GraphEvent::State {
            id: id.clone(),
            state: verdict.state(),
            ts: now,
        }) {
            eprintln!("graph {}: {id}: {err}", verdict.word());
            refused += 1;
            continue;
        }
        println!("{id}: {}", verdict.word());
    }
    if refused > 0 {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A unique scratch dir under the system temp dir (`tempfile` is not a `jack-cli` dependency).
    /// Leaked on purpose: a test dir is a few lines of ndjson and the process is about to exit.
    fn scratch(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("jack-graph-cmd-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    /// A journal holding one goal and two subtasks, both `Open`.
    fn journal(dir: &std::path::Path) -> jack_graph::Journal {
        let journal = jack_graph::Journal::new(dir.join("s.graph.ndjson"));
        journal.seed_goal("the brief", 1).expect("goal");
        for id in ["todo-a", "todo-b"] {
            journal
                .append(&jack_graph::GraphEvent::Node {
                    id: id.to_string(),
                    kind: jack_graph::NodeKind::Subtask,
                    ts: 2,
                    fields: serde_json::json!({ "summary": id }),
                })
                .expect("node");
        }
        journal
    }

    fn args(journal: &jack_graph::Journal, ids: &[&str]) -> GraphIdsArgs {
        GraphIdsArgs {
            journal: journal.path().to_path_buf(),
            ids: ids.iter().map(|id| (*id).to_string()).collect(),
        }
    }

    /// The core of #276's advice: the notice's two commands actually move the row, in the direction
    /// the operator asked — `resume` puts it back in the frontier, `drop` takes it out for good.
    #[test]
    fn each_verb_writes_its_own_state() {
        let dir = scratch("verbs");
        let journal = journal(&dir);
        assert_eq!(
            apply(&args(&journal, &["todo-a"]), Verdict::Resume),
            ExitCode::SUCCESS
        );
        assert_eq!(
            apply(&args(&journal, &["todo-b"]), Verdict::Drop),
            ExitCode::SUCCESS
        );
        let graph = journal.replay().expect("replay");
        assert_eq!(graph.state("todo-a"), Some(jack_graph::NodeState::Open));
        assert_eq!(graph.state("todo-b"), Some(jack_graph::NodeState::Dropped));
        // Dropped is terminal: a later resume must not resurrect it.
        assert_eq!(
            apply(&args(&journal, &["todo-b"]), Verdict::Resume),
            ExitCode::SUCCESS
        );
        assert_eq!(
            journal.replay().expect("replay").state("todo-b"),
            Some(jack_graph::NodeState::Open)
        );
    }

    /// A resumed row is dispatchable again, and stops reading as stale against the brief — both
    /// things `resume` is supposed to achieve, and the reason the verb exists rather than a label
    /// change.
    ///
    /// The arrival itself already parked both rows, so the fresh-list assertion has to be made
    /// against the *frontier*, not the stale query alone: `paused` is out of both, so the stale
    /// list answers empty before the resume too. What makes the post-resume `Open` mean something
    /// is the stamp — a row left at its creation instant (`ts: 2`, older than the brief at 10) would
    /// come back as stale and be parked for ever — so the stale query is asserted after the resume
    /// as well, where it can only pass on the touch stamp.
    #[test]
    fn a_resumed_row_is_dispatchable_and_no_longer_stale() {
        let dir = scratch("unstick");
        let journal = journal(&dir);
        journal.record_brief(10).expect("brief");
        let parked = journal.replay().expect("replay");
        assert!(
            jack_core::graph_workers::ready_subtasks(&parked).is_empty(),
            "the arrival quarantines both rows, so neither is dispatchable yet"
        );
        assert!(
            parked.stale_subtasks_for(10).is_empty(),
            "and neither reads as stale: `paused` is out of that set as it is out of the frontier"
        );

        assert_eq!(
            apply(&args(&journal, &["todo-a"]), Verdict::Resume),
            ExitCode::SUCCESS
        );
        let resumed = journal.replay().expect("replay");
        assert_eq!(resumed.state("todo-a"), Some(jack_graph::NodeState::Open));
        assert_eq!(
            jack_core::graph_workers::ready_subtasks(&resumed),
            vec!["todo-a".to_string()],
            "the resumed row is back in the frontier for the pool's next round"
        );
        assert_eq!(
            resumed.state("todo-b"),
            Some(jack_graph::NodeState::Paused),
            "the sibling the operator left alone stays parked"
        );
        assert!(
            resumed.stale_subtasks_for(10).is_empty(),
            "the resume stamped the row after the brief, so it does not fall straight back to stale"
        );
    }

    /// Nothing is invented: an unknown id and a non-subtask are refused, named, and skipped while
    /// the ids that do exist are still applied.
    #[test]
    fn unknown_and_non_subtask_ids_are_refused_by_name() {
        let dir = scratch("refuse");
        let journal = journal(&dir);
        let code = apply(
            &args(&journal, &["todo-a", "todo-ghost", jack_graph::GOAL_ID]),
            Verdict::Drop,
        );
        assert_eq!(code, ExitCode::from(1));
        let graph = journal.replay().expect("replay");
        assert_eq!(graph.state("todo-a"), Some(jack_graph::NodeState::Dropped));
        assert_eq!(graph.state(jack_graph::GOAL_ID), None);
        assert_eq!(graph.state("todo-ghost"), None);
    }

    /// An unreadable journal is a refusal rather than a silent "already settled".
    #[test]
    fn an_unreadable_journal_refuses() {
        let dir = scratch("torn");
        let path = dir.join("torn.graph.ndjson");
        std::fs::write(&path, "{\"t\":\"node\"}\nnot json\n").expect("write");
        let args = GraphIdsArgs {
            journal: path,
            ids: vec!["todo-a".to_string()],
        };
        assert_eq!(apply(&args, Verdict::Resume), ExitCode::from(2));
    }
}
