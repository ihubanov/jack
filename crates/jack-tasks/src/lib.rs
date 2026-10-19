//! # jack-tasks — the SAGE-backed task board **view**
//!
//! **SAGE is the single store** (operator ruling `143cabe`, `docs/operator-decisions.md`). This
//! crate is **not** a store: it renders a board view from a SAGE `sage_backlog` payload and keeps
//! an optional **non-authoritative pending-write journal** — a cache that is reconstructible from
//! SAGE and is never the thing a reader consults for truth. The load-bearing property, stated once:
//!
//! > If a local file can disagree with SAGE and WIN, this is a second store and it is wrong.
//!
//! So [`resolve_view`] takes SAGE's rows as authoritative and lets a journal entry **never** change
//! a SAGE-known task's status; a journal entry SAGE does not know is surfaced only as a `pending`
//! row, clearly non-authoritative. The gate `conformance/gates/task-board/` asserts this direction.
//!
//! **No delete path.** A finished task moves by **status** (`planned` → `in_progress` → `done`, or
//! `dropped`); nothing here takes a task away, and there is no such verb in the production code
//! (the gate scans for one). SAGE not forgetting is a designed property, not a gap.
//!
//! ## Clean-room note
//!
//! The upstream tool's on-disk `tasks/<id>/{.lock,.highwatermark}` shape was observed (spec
//! `docs/spec/core/task-board.md`) but is **deliberately not reproduced**: reproducing it would be
//! exactly the second store the ruling forbids. What is kept is the *surface* — a board accounting
//! view. The observed shape and the reason it is not reproduced are recorded in the spec.

#![deny(missing_docs)]

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// The journal directory name under the config home (a **cache**, never authoritative).
pub const JOURNAL_DIR: &str = "tasks-journal";
/// The single journal file inside [`JOURNAL_DIR`].
pub const JOURNAL_FILE: &str = "journal.json";

/// The four observed status words, plus anything else bucketed as `other`.
pub const STATUSES: [&str; 4] = ["planned", "in_progress", "done", "dropped"];

/// One task row of the board view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRow {
    /// The task id (SAGE `memory_id`), or the journal key for a pending-only row.
    pub id: String,
    /// The task content.
    pub content: String,
    /// The status word. For a SAGE-known row this is **SAGE's** status, full stop.
    pub status: String,
    /// The optional domain tag.
    pub domain: Option<String>,
    /// The idempotency key, when present (create-side).
    pub idempotency_key: Option<String>,
    /// `true` for a journal-only row SAGE does not yet know — never authoritative.
    pub pending: bool,
}

/// The board: the rows of a SAGE `sage_backlog` payload (or a resolved view).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Board {
    rows: Vec<TaskRow>,
}

/// Counts per status — the accounting the CLI surface reports.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatusCounts {
    /// `planned`.
    pub planned: usize,
    /// `in_progress`.
    pub in_progress: usize,
    /// `done`.
    pub done: usize,
    /// `dropped`.
    pub dropped: usize,
    /// Anything else (an unknown status word).
    pub other: usize,
}

/// A failure parsing a SAGE backlog payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardError(pub String);

impl fmt::Display for BoardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid SAGE backlog: {}", self.0)
    }
}

impl std::error::Error for BoardError {}

impl Board {
    /// Build the board from a SAGE `sage_backlog` payload: a JSON array of task objects, each
    /// carrying `memory_id`, `content`, and `task_status` (the shape #140's `sage_backlog`
    /// returns — `jack-cli/src/sage.rs`). The per-task shape beyond those three is OPEN, so
    /// unknown fields are ignored rather than rejected.
    pub fn from_sage_backlog(backlog: &Value) -> Result<Self, BoardError> {
        let array = backlog
            .as_array()
            .ok_or_else(|| BoardError("expected a JSON array of tasks".into()))?;
        let mut rows = Vec::with_capacity(array.len());
        for (i, task) in array.iter().enumerate() {
            let id = task
                .get("memory_id")
                .and_then(Value::as_str)
                .ok_or_else(|| BoardError(format!("task[{i}] has no `memory_id`")))?
                .to_owned();
            let status = task
                .get("task_status")
                .and_then(Value::as_str)
                .ok_or_else(|| BoardError(format!("task[{i}] has no `task_status`")))?
                .to_owned();
            rows.push(TaskRow {
                id,
                content: task
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                status,
                domain: task
                    .get("domain_tag")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                idempotency_key: task
                    .get("idempotency_key")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                pending: false,
            });
        }
        Ok(Self { rows })
    }

    /// The rows of the board.
    #[must_use]
    pub fn rows(&self) -> &[TaskRow] {
        &self.rows
    }

    /// The row with this id, if any.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&TaskRow> {
        self.rows.iter().find(|r| r.id == id)
    }

    /// Count the rows per status (a `pending` row is counted under its stated status, but is not
    /// authoritative — callers that care consult [`TaskRow::pending`]).
    #[must_use]
    pub fn count_by_status(&self) -> StatusCounts {
        let mut counts = StatusCounts::default();
        for row in &self.rows {
            match row.status.as_str() {
                "planned" => counts.planned += 1,
                "in_progress" => counts.in_progress += 1,
                "done" => counts.done += 1,
                "dropped" => counts.dropped += 1,
                _ => counts.other += 1,
            }
        }
        counts
    }

    /// Add a pending (non-authoritative) row, used by [`resolve_view`].
    fn push_pending(&mut self, key: &str, status: &str) {
        self.rows.push(TaskRow {
            id: key.to_owned(),
            content: String::new(),
            status: status.to_owned(),
            domain: None,
            idempotency_key: Some(key.to_owned()),
            pending: true,
        });
    }
}

/// The lifecycle state of a journal entry. A reconciled entry is **kept** (a status transition in
/// the journal, never taken away) so the trail stays auditable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteState {
    /// Staged locally, not yet confirmed by SAGE.
    Pending,
    /// SAGE now knows this write; the journal copy is retained but no longer live.
    Reconciled,
}

impl WriteState {
    fn as_str(self) -> &'static str {
        match self {
            WriteState::Pending => "pending",
            WriteState::Reconciled => "reconciled",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "reconciled" => WriteState::Reconciled,
            _ => WriteState::Pending,
        }
    }
}

/// One staged write in the journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingWrite {
    /// The task this write targets: a `memory_id` (update) or an `idempotency_key` (create).
    pub target: String,
    /// The status this write means to establish (`planned`/`in_progress`/`done`/`dropped`).
    pub status: String,
    /// Where the entry is in its lifecycle.
    pub state: WriteState,
}

/// The **non-authoritative** pending-write journal — a cache under
/// `<config-home>/tasks-journal/journal.json`, reconstructible from SAGE and never read as truth.
///
/// It exists for one reason: an offline/indeterminate SAGE write must not be forgotten before it
/// can be reconciled (the idempotency problem the ruling names). It is a journal of *intent*, not a
/// record of fact.
#[derive(Debug, Clone)]
pub struct Journal {
    root: PathBuf,
}

impl Journal {
    /// Open the journal under a resolved config home — `<config_home>/tasks-journal`.
    #[must_use]
    pub fn new(config_home: impl Into<PathBuf>) -> Self {
        Self {
            root: config_home.into().join(JOURNAL_DIR),
        }
    }

    /// Open the journal from the **one** config-home resolver
    /// ([`jack_config::resolve_config_home`], `JACK_CONFIG_DIR` else `~/.jack`, #153) — no second
    /// config-dir constant.
    #[must_use]
    pub fn from_resolved(config_dir: Option<&str>, home: &Path) -> Self {
        Self::new(jack_config::resolve_config_home(config_dir, home))
    }

    /// The journal file path.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.root.join(JOURNAL_FILE)
    }

    /// Stage (or re-stage) a write: upsert an entry, always at [`WriteState::Pending`].
    pub fn stage(&self, target: &str, status: &str) -> io::Result<()> {
        let mut entries = self.entries()?;
        match entries.iter_mut().find(|e| e.target == target) {
            Some(entry) => {
                entry.status = status.to_owned();
                entry.state = WriteState::Pending;
            }
            None => entries.push(PendingWrite {
                target: target.to_owned(),
                status: status.to_owned(),
                state: WriteState::Pending,
            }),
        }
        self.write_all(&entries)
    }

    /// All journal entries, in file order. A missing journal is an empty journal, not an error.
    pub fn entries(&self) -> io::Result<Vec<PendingWrite>> {
        let bytes = match fs::read(self.path()) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        let value: Value = serde_json::from_slice(&bytes).map_err(|e| {
            io::Error::new(io::ErrorKind::InvalidData, format!("journal.json: {e}"))
        })?;
        let list = value.get("entries").and_then(Value::as_array);
        let mut out = Vec::new();
        for entry in list.into_iter().flatten() {
            let Some(target) = entry.get("target").and_then(Value::as_str) else {
                continue;
            };
            out.push(PendingWrite {
                target: target.to_owned(),
                status: entry
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                state: WriteState::parse(
                    entry
                        .get("state")
                        .and_then(Value::as_str)
                        .unwrap_or("pending"),
                ),
            });
        }
        Ok(out)
    }

    /// Reconcile against SAGE: every **pending** entry SAGE already knows (by `memory_id` or
    /// `idempotency_key`) becomes [`WriteState::Reconciled`]. SAGE is the arbiter; this method
    /// changes only the journal's *own* bookkeeping and never overrides a SAGE status. Returns the
    /// number of entries newly reconciled.
    pub fn reconcile(&self, sage: &Board) -> io::Result<usize> {
        let mut entries = self.entries()?;
        let mut newly = 0;
        for entry in &mut entries {
            if entry.state != WriteState::Pending {
                continue;
            }
            let known = sage.rows().iter().any(|row| {
                row.id == entry.target
                    || row.idempotency_key.as_deref() == Some(entry.target.as_str())
            });
            if known {
                entry.state = WriteState::Reconciled;
                newly += 1;
            }
        }
        self.write_all(&entries)?;
        Ok(newly)
    }

    fn write_all(&self, entries: &[PendingWrite]) -> io::Result<()> {
        fs::create_dir_all(&self.root)?;
        let list: Vec<Value> = entries
            .iter()
            .map(|e| {
                serde_json::json!({
                    "target": e.target,
                    "status": e.status,
                    "state": e.state.as_str(),
                })
            })
            .collect();
        let doc = serde_json::json!({ "entries": list });
        let bytes =
            serde_json::to_vec(&doc).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        fs::write(self.path(), bytes)
    }
}

/// Resolve a board view: **SAGE is authoritative.** The result is SAGE's rows verbatim — a journal
/// entry can never change a SAGE-known task's status — with any journal-only pending write appended
/// as a `pending` (non-authoritative) row.
///
/// # Errors
///
/// Propagates an I/O error only from reading the journal.
pub fn resolve_view(sage: &Board, journal: &Journal) -> io::Result<Board> {
    let mut view = sage.clone();
    let sage_ids: std::collections::HashSet<&str> = sage
        .rows()
        .iter()
        .flat_map(|r| std::iter::once(r.id.as_str()).chain(r.idempotency_key.as_deref()))
        .collect();
    for entry in journal.entries()? {
        if entry.state == WriteState::Reconciled {
            continue;
        }
        // SAGE wins: a staged write for a task SAGE already knows does NOT change its status.
        if sage_ids.contains(entry.target.as_str()) {
            continue;
        }
        view.push_pending(&entry.target, &entry.status);
    }
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jack-tasks-{tag}-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parses_a_sage_backlog_payload() {
        let backlog = serde_json::json!([
            {"memory_id": "t1", "content": "do a", "task_status": "in_progress", "domain_tag": "core"},
            {"memory_id": "t2", "content": "do b", "task_status": "done"},
        ]);
        let board = Board::from_sage_backlog(&backlog).unwrap();
        assert_eq!(board.rows().len(), 2);
        assert_eq!(board.get("t1").unwrap().status, "in_progress");
        assert_eq!(board.count_by_status().in_progress, 1);
        assert_eq!(board.count_by_status().done, 1);
        assert!(board.rows().iter().all(|r| !r.pending));
        // A malformed payload is an error, not a silent empty board.
        assert!(Board::from_sage_backlog(&serde_json::json!({})).is_err());
        assert!(Board::from_sage_backlog(&serde_json::json!([{"content": "x"}])).is_err());
    }

    #[test]
    fn sage_wins_over_a_disagreeing_journal() {
        // SAGE says t1 is in_progress; the local journal wants to say `done`.
        let sage = Board::from_sage_backlog(&serde_json::json!([
            {"memory_id": "t1", "content": "x", "task_status": "in_progress"},
        ]))
        .unwrap();
        let home = scratch("sage-wins");
        let journal = Journal::new(&home);
        journal.stage("t1", "done").unwrap();

        let view = resolve_view(&sage, &journal).unwrap();
        // The direction under test: SAGE wins. The journal must NOT be able to make it `done`.
        assert_eq!(view.get("t1").unwrap().status, "in_progress");
        assert_ne!(view.get("t1").unwrap().status, "done");
        assert!(!view.get("t1").unwrap().pending);
    }

    #[test]
    fn a_journal_only_write_appears_only_as_pending() {
        let sage = Board::from_sage_backlog(&serde_json::json!([])).unwrap();
        let home = scratch("pending-only");
        let journal = Journal::new(&home);
        journal.stage("idem-1", "planned").unwrap();
        let view = resolve_view(&sage, &journal).unwrap();
        let row = view.get("idem-1").unwrap();
        assert!(row.pending, "a journal-only write is non-authoritative");
        assert_eq!(row.status, "planned");
    }

    #[test]
    fn reconcile_marks_known_writes_and_keeps_them() {
        let sage = Board::from_sage_backlog(&serde_json::json!([
            {"memory_id": "idem-1", "content": "x", "task_status": "planned", "idempotency_key": "idem-1"},
        ]))
        .unwrap();
        let home = scratch("reconcile");
        let journal = Journal::new(&home);
        journal.stage("idem-1", "planned").unwrap();
        assert_eq!(journal.reconcile(&sage).unwrap(), 1);
        // Retained (a status transition, never taken away) ...
        let entries = journal.entries().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].state, WriteState::Reconciled);
        // ... and once reconciled it no longer contributes a pending row.
        let view = resolve_view(&sage, &journal).unwrap();
        assert!(view.rows().iter().all(|r| !r.pending));
    }

    #[test]
    fn journal_path_comes_from_the_one_resolver() {
        let home = Path::new("/home/u");
        let journal = Journal::from_resolved(None, home);
        assert_eq!(
            journal.path(),
            jack_config::resolve_config_home(None, home).join("tasks-journal/journal.json")
        );
        let journal = Journal::from_resolved(Some("/tmp/jc"), home);
        assert_eq!(
            journal.path(),
            Path::new("/tmp/jc/tasks-journal/journal.json")
        );
    }
}
