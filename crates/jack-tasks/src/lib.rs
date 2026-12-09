//! # jack-tasks — Jack's **local** task store, plus the legacy board view/journal helpers
//!
//! **#436 (operator ruling, 2026-11-02) supersedes `143cabe` for tasks.** Jack keeps its tasks in
//! **its own store**, not in SAGE memory: SAGE's managed judge judges every memory domain, and a
//! task submitted through `POST /v1/memory/submit` is judged like any other memory. Keeping tasks
//! local removes them from the judge's input entirely, so the judge can go on by default for the
//! rests. A task still moves by **status** (`planned` → `in_progress` → `done`, or `dropped`); no
//! path here takes a task away.
//!
//! [`LocalTaskStore`] is that store: one JSON document under `<config-home>/tasks/`, served for
//! the same reads Jack used to ask SAGE for (create, advance/status, list/board). It is written
//! with a temp-file plus rename, so a reader never observes a half-written document.
//!
//! The **legacy** SAGE-backed view ([`Board`], [`Journal`], [`resolve_view`]) remains for the
//! #175 CLI accounting; the #436 one-time migration ([`LocalTaskStore::migrate_once`]) imports the
//! old SAGE task rows into the local store. `conformance/gates/task-board/` still scans this
//! crate for a delete verb.
//!
//! ## Clean-room note
//!
//! The upstream tool's on-disk `tasks/<id>/{.lock,.highwatermark}` shape was observed (spec
//! `docs/spec/core/task-board.md`) but is **deliberately not reproduced**: its locking protocol
//! and counter meaning are unestablished, so a reproduction would be invention. What is kept is
//! the *surface* — a board accounting view and, since #436, a durable local store of Jack's own
//! design.

#![deny(missing_docs)]

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

/// The local task-store directory name under the config home (#436).
pub const STORE_DIR: &str = "tasks";
/// The one local task-store document inside [`STORE_DIR`].
pub const STORE_FILE: &str = "local-tasks.json";
/// The marker recording that the one-time SAGE migration ran (its presence makes re-runs a no-op).
pub const MIGRATION_MARKER: &str = "migrated-from-sage.json";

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

/// The outcome of one [`LocalTaskStore::migrate_once`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Migration {
    /// `true` when the marker already existed, so nothing was read or written.
    pub already_migrated: bool,
    /// How many SAGE task rows were imported on this run.
    pub imported: usize,
}

/// Jack's **authoritative local task store** (#436).
///
/// One JSON document at `<config-home>/tasks/local-tasks.json`:
///
/// ```json
/// {"schema": 1, "tasks": [{"memory_id": "...", "content": "...", "task_status": "planned",
///                          "domain_tag": "core", "idempotency_key": "sage-task:...",
///                          "created_at": 0, "source": "local"}]}
/// ```
///
/// The rows keep the same key names the SAGE board read returned (`memory_id`, `content`,
/// `task_status`, `domain_tag`, `idempotency_key`), so every existing renderer and parser keeps
/// working unchanged. A create is idempotent on an **agent-independent** key derived from
/// `domain` + `content` (or the caller's explicit key), exactly as the SAGE wire used to derive
/// it, so two sessions creating the same task converge on one row.
///
/// The store does not need a node: it is served in every transport mode, including a broken one.
#[derive(Debug, Clone)]
pub struct LocalTaskStore {
    root: PathBuf,
}

impl LocalTaskStore {
    /// Open the store under a resolved config home — `<config_home>/tasks`.
    #[must_use]
    pub fn new(config_home: impl Into<PathBuf>) -> Self {
        Self {
            root: config_home.into().join(STORE_DIR),
        }
    }

    /// Open the store under Jack's **one** config home (`JACK_CONFIG_DIR` else `$HOME/.jack`),
    /// resolved through [`jack_config::resolve_config_home`] like every other Jack artefact.
    ///
    /// The store is not written until a create/advance/migration runs, so constructing it has no
    /// filesystem effect.
    #[must_use]
    pub fn from_env() -> Self {
        let explicit = std::env::var("JACK_CONFIG_DIR").ok();
        let explicit = explicit
            .as_deref()
            .map(str::trim)
            .filter(|dir| !dir.is_empty());
        match explicit {
            Some(dir) => Self::new(PathBuf::from(dir)),
            None => {
                let home = std::env::var_os("HOME")
                    .or_else(|| std::env::var_os("USERPROFILE"))
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from("."));
                Self::new(jack_config::resolve_config_home(None, &home))
            }
        }
    }

    /// The store document's path.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.root.join(STORE_FILE)
    }

    /// The migration marker's path.
    #[must_use]
    pub fn marker_path(&self) -> PathBuf {
        self.root.join(MIGRATION_MARKER)
    }

    /// Whether the one-time SAGE migration has already run.
    ///
    /// A **zero-byte** marker means "not migrated": [`Self::reset`] truncates the marker rather
    /// than unlinking it (this crate carries no delete path).
    #[must_use]
    pub fn is_migrated(&self) -> bool {
        std::fs::metadata(self.marker_path())
            .map(|metadata| metadata.len() > 0)
            .unwrap_or(false)
    }

    /// Empty the store and re-arm the one-time migration (the explicit `jack sage wipe --yes`
    /// path only, #436). The board reads empty afterwards, and the next live session imports the
    /// (now empty or re-seeded) SAGE board again.
    ///
    /// # Errors
    ///
    /// An I/O error from the store or marker write.
    pub fn reset(&self) -> io::Result<()> {
        self.write_rows(&[])?;
        fs::write(self.marker_path(), b"")
    }

    /// The board **read**: the stored task rows, optionally filtered by `domain` and paged.
    ///
    /// A missing store is an empty board, not an error.
    pub fn list(
        &self,
        domain: Option<&str>,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> io::Result<Vec<Value>> {
        let rows = self.rows()?.into_iter().filter(|row| match domain {
            Some(domain) if !domain.trim().is_empty() => {
                row.get("domain_tag").and_then(Value::as_str) == Some(domain)
            }
            _ => true,
        });
        let skip = offset.unwrap_or(0) as usize;
        let take = limit.map_or(usize::MAX, |limit| limit as usize);
        Ok(rows.skip(skip).take(take).collect())
    }

    /// Create a task, or return the existing one when its idempotency key is already stored.
    ///
    /// An explicit `idempotency_key` wins; otherwise the key is derived from `domain` + `content`
    /// (the same agent-independent shape the SAGE wire used, #238), so identical creates converge.
    ///
    /// # Errors
    ///
    /// [`io::ErrorKind::InvalidInput`] when `content` is empty; an I/O/parse error from the store.
    pub fn create(
        &self,
        content: &str,
        domain: Option<&str>,
        idempotency_key: Option<&str>,
    ) -> io::Result<Value> {
        let content = content.trim();
        if content.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "`content` is required to create a task",
            ));
        }
        let domain_tag = domain.map(str::trim).filter(|domain| !domain.is_empty());
        let key = idempotency_key
            .map(str::to_owned)
            .filter(|key| !key.is_empty())
            .unwrap_or_else(|| derived_key(domain_tag.unwrap_or_default(), content));
        let mut rows = self.rows()?;
        if let Some(existing) = rows
            .iter()
            .find(|row| row.get("idempotency_key").and_then(Value::as_str) == Some(key.as_str()))
        {
            return Ok(existing.clone());
        }
        let memory_id = format!("task-{}", digest_hex(key.as_bytes()));
        if let Some(existing) = rows
            .iter()
            .find(|row| row.get("memory_id").and_then(Value::as_str) == Some(memory_id.as_str()))
        {
            return Ok(existing.clone());
        }
        let row = json!({
            "memory_id": memory_id,
            "content": content,
            "task_status": "planned",
            "domain_tag": domain_tag,
            "idempotency_key": key,
            "created_at": unix_secs(),
            "source": "local",
        });
        rows.push(row.clone());
        self.write_rows(&rows)?;
        Ok(row)
    }

    /// Advance a task's **status** by its `memory_id`, returning the updated row.
    ///
    /// # Errors
    ///
    /// [`io::ErrorKind::NotFound`] when no row has that id; [`io::ErrorKind::InvalidInput`] for a
    /// status outside [`STATUSES`]; an I/O/parse error from the store.
    pub fn advance(&self, memory_id: &str, status: &str) -> io::Result<Value> {
        if !STATUSES.contains(&status) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unknown task status `{status}`"),
            ));
        }
        let mut rows = self.rows()?;
        let Some(row) = rows
            .iter_mut()
            .find(|row| row.get("memory_id").and_then(Value::as_str) == Some(memory_id))
        else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("no task with memory_id `{memory_id}`"),
            ));
        };
        row["task_status"] = json!(status);
        let updated = row.clone();
        self.write_rows(&rows)?;
        Ok(updated)
    }

    /// Move every **lifecycle-noise** row to `dropped`, returning what was moved (#479).
    ///
    /// #479 removed the two writers that generated this noise, but a store written before the fix
    /// still carries the rows. This is the one-off cleanup: it is a **status move**, never a
    /// delete — the record that a noisy row existed is kept, and a finished task is never taken
    /// away (the crate's standing no-delete rule, and `conformance/gates/task-board` scans for a
    /// delete verb).
    ///
    /// A row counts as noise when its content is one of the two auto-generated shapes:
    ///
    /// - `Multi-step turn completed: …` (the per-turn record, #479)
    /// - `Objective: "…"` (the #303 M4 pin ledger, mis-routed into the task store by #436)
    ///
    /// Only rows still `planned` or `in_progress` are moved: a row an operator already advanced to
    /// `done` or `dropped` keeps its status, so re-running is a no-op and a deliberate `done` is
    /// never rewritten. Returns the ids moved, in store order.
    ///
    /// # Errors
    ///
    /// An I/O/parse error from the store.
    pub fn retire_lifecycle_noise(&self) -> io::Result<Vec<String>> {
        let mut rows = self.rows()?;
        let mut retired = Vec::new();
        for row in &mut rows {
            let status = row.get("task_status").and_then(Value::as_str);
            if status != Some("planned") && status != Some("in_progress") {
                continue;
            }
            let content = row
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !is_lifecycle_noise(content) {
                continue;
            }
            row["task_status"] = json!("dropped");
            if let Some(id) = row.get("memory_id").and_then(Value::as_str) {
                retired.push(id.to_string());
            }
        }
        if !retired.is_empty() {
            self.write_rows(&rows)?;
        }
        Ok(retired)
    }

    /// Import legacy SAGE task rows, skipping any row the local store already knows by
    /// `memory_id` or `idempotency_key`. Returns how many rows were newly imported.
    ///
    /// Idempotent: re-running against the same source imports nothing.
    pub fn import_sage_rows(&self, rows: &[Value]) -> io::Result<usize> {
        let mut local = self.rows()?;
        let mut imported = 0;
        for row in rows {
            let Some(memory_id) = row.get("memory_id").and_then(Value::as_str) else {
                continue;
            };
            let key = row.get("idempotency_key").and_then(Value::as_str);
            let known = local.iter().any(|known| {
                known.get("memory_id").and_then(Value::as_str) == Some(memory_id)
                    || (key.is_some()
                        && known.get("idempotency_key").and_then(Value::as_str) == key)
            });
            if known {
                continue;
            }
            let mut imported_row = row.clone();
            if !imported_row.is_object() {
                continue;
            }
            imported_row["source"] = json!("sage");
            imported_row["task_status"] = json!(row
                .get("task_status")
                .and_then(Value::as_str)
                .unwrap_or("planned"));
            local.push(imported_row);
            imported += 1;
        }
        if imported > 0 {
            self.write_rows(&local)?;
        }
        Ok(imported)
    }

    /// The one-time, idempotent migration from SAGE task records (#436).
    ///
    /// **Trigger:** the CLI calls this once, best-effort, when it has a **live** node at session
    /// start — the only time the old board can be read. When this marker already exists, the call
    /// reads nothing and returns [`Migration::already_migrated`]. A source failure (node down,
    /// refused read) leaves the marker absent, so the next live session retries; local task
    /// operations are unaffected either way.
    ///
    /// **Re-run:** with the marker present it is a no-op. With the marker absent it is still
    /// idempotent — [`Self::import_sage_rows`] skips every row already stored by id or key.
    ///
    /// # Errors
    ///
    /// The source's failure message, or an I/O/parse error from the store/marker.
    pub fn migrate_once<F>(&self, source: F) -> io::Result<Migration>
    where
        F: FnOnce() -> Result<Vec<Value>, String>,
    {
        if self.is_migrated() {
            return Ok(Migration {
                already_migrated: true,
                imported: 0,
            });
        }
        let rows = source()
            .map_err(|detail| io::Error::other(format!("SAGE task read failed: {detail}")))?;
        let imported = self.import_sage_rows(&rows)?;
        self.write_marker(imported)?;
        Ok(Migration {
            already_migrated: false,
            imported,
        })
    }

    /// The stored rows, in insertion order. A missing document is an empty store.
    fn rows(&self) -> io::Result<Vec<Value>> {
        let bytes = match fs::read(self.path()) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        let value: Value = serde_json::from_slice(&bytes).map_err(|err| {
            io::Error::new(io::ErrorKind::InvalidData, format!("{}: {err}", STORE_FILE))
        })?;
        match value.get("tasks") {
            Some(Value::Array(rows)) => Ok(rows.clone()),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{STORE_FILE} has no `tasks` array"),
            )),
        }
    }

    fn write_rows(&self, rows: &[Value]) -> io::Result<()> {
        let document = json!({ "schema": 1, "tasks": rows });
        self.write_atomic(&self.path(), &document)
    }

    fn write_marker(&self, imported: usize) -> io::Result<()> {
        let document = json!({
            "schema": 1,
            "imported": imported,
            "migrated_at": unix_secs(),
        });
        self.write_atomic(&self.marker_path(), &document)
    }

    /// Write `value` to `path` through a sibling temp file and a rename, so a concurrent reader
    /// never sees a partially written document.
    fn write_atomic(&self, path: &Path, value: &Value) -> io::Result<()> {
        fs::create_dir_all(&self.root)?;
        let bytes = serde_json::to_vec(value)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        let temporary = self.root.join(format!(
            ".{STORE_FILE}.{}.{}.tmp",
            std::process::id(),
            unix_nanos()
        ));
        fs::write(&temporary, bytes)?;
        fs::rename(&temporary, path)
    }
}

/// Whether `content` is one of the two **auto-generated lifecycle shapes** #479 removed as writers.
///
/// A task must be a unit of work (one per issue/MR), never a copy of a turn or of the user's
/// message. Before #479 two writers minted the latter:
///
/// - the per-turn record, `Multi-step turn completed: <n> model call(s), …`
/// - the #303 M4 pin ledger, `Objective: "<the user's message>" (topic …)` — which #436
///   mis-routed into the task store, so every judged turn added one.
///
/// Both are matched on their fixed prefix only, so a real task that merely *mentions* an objective
/// or a multi-step turn is untouched. Kept public so the cleanup and a caller's own reporting agree
/// on one definition rather than two drifting ones.
#[must_use]
pub fn is_lifecycle_noise(content: &str) -> bool {
    let content = content.trim_start();
    content.starts_with("Multi-step turn completed:") || content.starts_with("Objective: \"")
}

/// The **agent-independent** idempotency key for a task create, derived from `domain` + `content`
/// only (the same derivation the SAGE wire used, #238): two concurrent sessions of the same user
/// creating the same task compute the same key and converge on one row.
fn derived_key(domain: &str, content: &str) -> String {
    let mut canonical = Vec::with_capacity(domain.len() + content.len() + 1);
    canonical.extend_from_slice(domain.as_bytes());
    // A `\0` separator so ("ab","c") and ("a","bc") do NOT collide.
    canonical.push(0);
    canonical.extend_from_slice(content.as_bytes());
    format!("sage-task:{}", digest_hex(&canonical))
}

fn digest_hex(bytes: &[u8]) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
    let mut out = String::with_capacity(digest.as_ref().len() * 2);
    for byte in digest.as_ref() {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn unix_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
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

    // ---- #436: the local task store ----------------------------------------------------------

    /// #436 proof (3): create → list → advance → list keeps the IDENTICAL ids and status words
    /// the SAGE path used, so every reader that consumed the board payload still works.
    #[test]
    fn local_task_store_round_trip_keeps_the_same_ids_and_status() {
        let home = scratch("round-trip");
        let store = LocalTaskStore::new(home.clone());

        let created = store.create("do the thing", Some("core"), None).unwrap();
        let id = created["memory_id"].as_str().unwrap().to_string();
        assert_eq!(created["task_status"], "planned");
        assert_eq!(created["domain_tag"], "core");

        let board = store.list(None, None, None).unwrap();
        assert_eq!(board.len(), 1);
        assert_eq!(board[0]["memory_id"], id.as_str());
        assert_eq!(board[0]["task_status"], "planned");

        let advanced = store.advance(&id, "in_progress").unwrap();
        assert_eq!(advanced["memory_id"], id.as_str());
        assert_eq!(advanced["task_status"], "in_progress");

        let board = store.list(None, None, None).unwrap();
        assert_eq!(board[0]["task_status"], "in_progress");
        assert_eq!(board[0]["memory_id"], id.as_str());

        // The board read is paged and domain-filtered like the wire request was.
        assert_eq!(store.list(Some("core"), None, None).unwrap().len(), 1);
        assert_eq!(store.list(Some("other"), None, None).unwrap().len(), 0);
        assert_eq!(store.list(None, Some(1), Some(1)).unwrap().len(), 0);

        // Advancing an unknown id is a loud NotFound, never a silent no-op.
        assert_eq!(
            store.advance("missing", "done").unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    /// A repeated create converges on one row (agent-independent key), and an explicit key is
    /// honored, so concurrent sessions cannot fork the same task.
    #[test]
    fn a_repeated_create_converges_on_one_row() {
        let home = scratch("idempotent-create");
        let store = LocalTaskStore::new(home.clone());
        let first = store.create("same work", Some("core"), None).unwrap();
        let second = store.create("same work", Some("core"), None).unwrap();
        assert_eq!(first["memory_id"], second["memory_id"]);
        assert_eq!(store.list(None, None, None).unwrap().len(), 1);

        // Domain is part of the derived key; an explicit key is used verbatim.
        let other_domain = store.create("same work", Some("other"), None).unwrap();
        assert_ne!(first["memory_id"], other_domain["memory_id"]);
        let keyed = store
            .create("different text", None, Some("idem-1"))
            .unwrap();
        assert_eq!(keyed["idempotency_key"], "idem-1");
        assert_eq!(
            store
                .create("different text again", None, Some("idem-1"))
                .unwrap()["memory_id"],
            keyed["memory_id"]
        );
    }

    /// The one-time migration writes its marker, imports the SAGE rows, and never re-imports.
    /// #479: the cleanup moves both noise shapes to `dropped`, keeps every real task and any
    /// status an operator already set, and is idempotent on a re-run.
    ///
    /// This is the reported one-off: it must never take a row away (a `dropped` row is still a
    /// record), and it must not rewrite a real task that happens to mention an objective.
    #[test]
    fn retiring_lifecycle_noise_moves_noise_to_dropped_and_keeps_real_tasks() {
        let home = scratch("retire-noise");
        let store = LocalTaskStore::new(home.clone());
        // The two noise shapes, exactly as the removed writers produced them.
        let multi = store
            .create(
                "Multi-step turn completed: 3 model call(s), 1 tool call(s), 0 worker(s), \
                 session s-1. Request not retained in shared memory (it stays in this session's \
                 transcript).",
                Some("core"),
                Some("noise-multistep"),
            )
            .unwrap();
        let objective = store
            .create(
                "Objective: \"ship the release gate now\" (topic release)",
                Some("core"),
                Some("noise-objective"),
            )
            .unwrap();
        // A real task, and a real task that merely *mentions* the words — neither may be touched.
        let real = store
            .create("#479: make tasks real", Some("core"), Some("real-1"))
            .unwrap();
        let mentions = store
            .create(
                "Investigate whether Objective: copies are the only noise",
                Some("core"),
                Some("real-2"),
            )
            .unwrap();
        // A noise row an operator already finished: its status must NOT be rewritten.
        let already_done = store
            .create(
                "Multi-step turn completed: 1 model call(s), 0 tool call(s)",
                Some("core"),
                Some("noise-done"),
            )
            .unwrap();
        store
            .advance(already_done["memory_id"].as_str().unwrap(), "done")
            .unwrap();

        let retired = store.retire_lifecycle_noise().unwrap();
        assert_eq!(
            retired,
            vec![
                multi["memory_id"].as_str().unwrap().to_string(),
                objective["memory_id"].as_str().unwrap().to_string(),
            ],
            "both noise rows were moved, in store order"
        );

        let status_of = |id: &str| {
            let rows = store.list(None, None, None).unwrap();
            let row = rows
                .iter()
                .find(|row| row["memory_id"].as_str() == Some(id))
                .expect("the row is kept, never taken away");
            row["task_status"].as_str().unwrap().to_string()
        };
        let id_of = |row: &Value| row["memory_id"].as_str().unwrap().to_string();
        assert_eq!(status_of(&id_of(&multi)), "dropped");
        assert_eq!(status_of(&id_of(&objective)), "dropped");
        assert_eq!(
            status_of(&id_of(&real)),
            "planned",
            "a real task keeps its status"
        );
        assert_eq!(
            status_of(&id_of(&mentions)),
            "planned",
            "a real task that mentions an objective is not noise"
        );
        assert_eq!(
            status_of(&id_of(&already_done)),
            "done",
            "an already-advanced row keeps the status the operator gave it"
        );
        assert_eq!(
            store.list(None, None, None).unwrap().len(),
            5,
            "nothing was taken away: every row is still there"
        );

        // Re-running moves nothing: the noisy rows are already `dropped`.
        assert!(
            store.retire_lifecycle_noise().unwrap().is_empty(),
            "the cleanup is idempotent"
        );
    }

    /// The noise predicate matches the two auto-generated shapes on their prefix only.
    #[test]
    fn lifecycle_noise_is_recognised_by_its_generated_prefix() {
        assert!(is_lifecycle_noise(
            "Multi-step turn completed: 2 model call(s), 0 tool call(s), session s"
        ));
        assert!(is_lifecycle_noise(
            "Objective: \"do the thing\" (topic release)"
        ));
        // Leading whitespace does not hide a noise row.
        assert!(is_lifecycle_noise(
            "  Multi-step turn completed: 1 model call(s)"
        ));
        // A real task is not noise, including one that names these words mid-sentence.
        assert!(!is_lifecycle_noise("#479: make tasks real"));
        assert!(!is_lifecycle_noise(
            "Investigate whether Objective: copies are the only noise"
        ));
        assert!(!is_lifecycle_noise(""));
    }

    #[test]
    fn migration_imports_once_and_skips_known_rows() {
        let home = scratch("migration");
        let store = LocalTaskStore::new(home.clone());
        let sage_rows = vec![
            json!({"memory_id": "t1", "content": "a", "task_status": "in_progress", "domain_tag": "core"}),
            json!({"memory_id": "t2", "content": "b", "task_status": "done"}),
        ];
        let ran = std::cell::Cell::new(0);
        let first = store
            .migrate_once(|| {
                ran.set(ran.get() + 1);
                Ok(sage_rows.clone())
            })
            .unwrap();
        assert!(!first.already_migrated);
        assert_eq!(first.imported, 2);
        assert!(store.is_migrated());
        assert_eq!(store.list(None, None, None).unwrap().len(), 2);

        // The marker makes the second call a no-op: the source is not even asked.
        let second = store
            .migrate_once(|| {
                ran.set(ran.get() + 1);
                Ok(sage_rows.clone())
            })
            .unwrap();
        assert!(second.already_migrated);
        assert_eq!(second.imported, 0);
        assert_eq!(ran.get(), 1, "the source must not be read after migration");

        // Even with the marker gone, the import itself skips known ids (idempotent re-run).
        fs::remove_file(store.marker_path()).unwrap();
        let third = store.migrate_once(|| Ok(sage_rows.clone())).unwrap();
        assert_eq!(third.imported, 0);
        assert_eq!(store.list(None, None, None).unwrap().len(), 2);
    }

    /// The derived key is agent-independent and uses the NUL separator (the SAGE wire's shape).
    #[test]
    fn the_derived_task_key_is_agent_independent_domain_content() {
        assert_eq!(derived_key("d", "c"), derived_key("d", "c"));
        assert_ne!(derived_key("d", "c"), derived_key("d", "c2"));
        assert_ne!(derived_key("d", "c"), derived_key("d2", "c"));
        assert_ne!(derived_key("ab", "c"), derived_key("a", "bc"));
    }
}
