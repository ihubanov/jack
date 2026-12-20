//! The **indexed** transcript store (#861) — one SQLite file under `<config_home>/dynmem`.
//!
//! The flat `chunks.jsonl` store ([`crate::vector`]) parses the whole file at every start and holds
//! a resident index over it; on the operator's real store that is 189 MB / 15 810 chunks of parse
//! work before the first turn, and every query streams candidate text back off disk. This module
//! replaces the *row storage* underneath the same store contract with an indexed one.
//!
//! # Derived, never authoritative
//!
//! The raw session transcripts under `<config_home>/projects/` stay the source of truth. This file
//! is an **index**: it can be deleted and rebuilt ([`reindex`]), so a bug in it can never lose a
//! transcript. [`migrate_from_jsonl`] imports an existing `chunks.jsonl` once — idempotent (an
//! already-present id is skipped) and resumable (each turn is its own committed transaction), and it
//! **keeps the JSONL** until the operator removes it.
//!
//! # The switch, and fail-open
//!
//! `JACK_DYNMEM_STORE=jsonl|sqlite` ([`Backend::from_env`]); **sqlite is the default** since #252,
//! filled by the silent migration in [`crate::migration`] and read only once that has verified — a
//! `jsonl` setting is the opt-out. A store that cannot open — missing, corrupt, a schema this build
//! does not understand — never stops a session: [`open`] answers [`Open::FellBack`] and the caller
//! uses the JSONL store with one notice. That is the same posture the embedding tier takes.
//!
//! # FTS5 and the vector column
//!
//! The `chunks_fts` external-content table over `text` is kept in sync by **triggers** on `chunks`,
//! so the two can never disagree and no writer has to remember. Its tokenizer is
//! `unicode61 remove_diacritics 0` with `_` as a token character — the closest FTS5 equivalent of
//! today's `[a-z0-9_]+` [`crate::hybrid::tokenize`], which is needed for the A/B to compare ranking
//! rather than tokenization. The vectors are a BLOB beside the row for now; the `vec0` KNN tables are
//! a later slice, and this one keeps ranking on the resident index so its recall is **identical** to
//! the JSONL store's — the only thing that changes in this slice is where the rows live.
//!
//! # Concurrency
//!
//! WAL, `busy_timeout`, and `synchronous=NORMAL`: several processes share the file (a session and a
//! `reindex`) and a reader never blocks behind a writer. A connection is opened per operation and
//! dropped, so nothing is pinned and [`crate::vector::VectorStore`] stays cheaply `Clone`.
//!
//! A write that meets a `SQLITE_BUSY` lock held longer than `busy_timeout` (a rebuild, a reindex,
//! a migration holding the file past 5 s) is retried with backoff until the holder lets go — see
//! [`with_write_retry`] (#491). The wait is bounded only by the holder staying alive (there is no
//! failure ceiling), and every 30 s it emits a `[store] waiting on the dynmem write lock (Ns, …)`
//! debug line so a wedged holder is visible. `SQLITE_LOCKED` is the same-connection / shared-cache
//! table lock and is returned at once, never retried: another process exiting does not clear it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OpenFlags};

/// Which durable backend a store writes to and opens from (#861, `JACK_DYNMEM_STORE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Backend {
    /// The flat `chunks.jsonl` — the explicit opt-out (`JACK_DYNMEM_STORE=jsonl`).
    Jsonl,
    /// The indexed `<dir>/index.sqlite` — the **default** since #252. An install that sets nothing
    /// gets the index, filled by the background migration, and reads switch only once it verifies.
    #[default]
    Sqlite,
}

impl Backend {
    /// Parse a configured backend.
    ///
    /// #252 flipped the default, so the rule is "sqlite unless the operator says jsonl". A TYPO must
    /// still not silently move a deployment, so the only values that opt out are the exact spellings
    /// `jsonl` and `flat` (trimmed, case-insensitive). Everything else — absent, empty, or an
    /// unrecognised word like `sqlight` — is the default `Sqlite`, which fails open to the JSONL
    /// store by itself if the index cannot be built. A typo therefore costs one notice, never data.
    #[must_use]
    pub fn from_config(value: Option<&str>) -> Self {
        match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("jsonl" | "flat") => Self::Jsonl,
            _ => Self::Sqlite,
        }
    }

    /// The backend the process is configured for (`JACK_DYNMEM_STORE`).
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_config(jack_config::env_first_set(jack_config::DYNMEM_STORE_KEYS).as_deref())
    }
}

/// The store file name inside the store directory.
pub const INDEX_FILE: &str = "index.sqlite";

/// The result of opening the index: either the database, or the reason this build could not have it
/// and the caller must use the JSONL store instead (#861 fail-open).
#[derive(Debug)]
pub enum Open {
    /// The index is open and migrated to the current schema.
    Ok(Database),
    /// The index could not be opened; the payload is the one notice to show the operator.
    FellBack(String),
}

/// An open index. Cheap to construct (one connection per call is opened from the path), and holding
/// no connection itself is what keeps it `Clone`-free of `rusqlite` types.
#[derive(Debug, Clone)]
pub struct Database {
    path: PathBuf,
}

/// The file an index lives at under `dir`.
#[must_use]
pub fn index_path(dir: impl AsRef<Path>) -> PathBuf {
    dir.as_ref().join(INDEX_FILE)
}

/// The schema version this build writes. A file recording a *higher* version was written by a newer
/// Jack and is refused (fail-open to JSONL) rather than half-read.
const SCHEMA_VERSION: i64 = 1;

/// Bumped when the schema changes incompatibly; `reindex` drops and rebuilds from the transcripts.
const SCHEMA: &str = "\
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS chunks(
  id         TEXT PRIMARY KEY,
  session_id TEXT,
  producer   TEXT,
  model      TEXT,
  created_at INTEGER NOT NULL,
  meta       TEXT,
  text       TEXT NOT NULL,
  vec        BLOB,
  vec_dim    INTEGER
);
CREATE INDEX IF NOT EXISTS chunks_session ON chunks(session_id);
CREATE VIRTUAL TABLE IF NOT EXISTS chunks_fts USING fts5(
  text, content='chunks', content_rowid='rowid', tokenize=\"unicode61 remove_diacritics 0 tokenchars '_'\"
);
CREATE TRIGGER IF NOT EXISTS chunks_ai AFTER INSERT ON chunks BEGIN
  INSERT INTO chunks_fts(rowid, text) VALUES (new.rowid, new.text);
END;
CREATE TRIGGER IF NOT EXISTS chunks_ad AFTER DELETE ON chunks BEGIN
  INSERT INTO chunks_fts(chunks_fts, rowid, text) VALUES ('delete', old.rowid, old.text);
END;
CREATE TRIGGER IF NOT EXISTS chunks_au AFTER UPDATE ON chunks BEGIN
  INSERT INTO chunks_fts(chunks_fts, rowid, text) VALUES ('delete', old.rowid, old.text);
  INSERT INTO chunks_fts(rowid, text) VALUES (new.rowid, new.text);
END;
";

/// Open a connection with the store's own pragmas: WAL (readers never block a writer), a bounded busy
/// wait so a contended write retries instead of failing the turn, and `NORMAL` sync (durable enough
/// for a rebuildable index, and far cheaper than the default per-commit fsync).
///
/// # Errors
/// Propagates any `rusqlite` failure — caller decides fall-back or not.
fn connect(path: &Path, write: bool) -> rusqlite::Result<Connection> {
    register_vec();
    let flags = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let conn = Connection::open_with_flags(path, flags)?;
    // #386: the index holds memory chunk text, so a file this call created is narrowed owner-only.
    // The `-wal`/`-shm` siblings live in the same 0700 directory, which is the guard that covers them.
    if write {
        let _ = jack_config::set_mode(path, jack_config::PRIVATE_FILE_MODE);
    }
    conn.busy_timeout(std::time::Duration::from_millis(5_000))?;
    if write {
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        // `journal_mode` answers a row, so it must be queried rather than batched. Switching it takes
        // a lock that the busy handler does not always serve, so with several writers a busy answer is
        // not fatal: the mode is file-wide and `prepare` has already set WAL, so an open that lands
        // beside a live writer simply finds it already on.
        let current: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
        if !current.eq_ignore_ascii_case("wal") {
            let _: String = conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
        }
    }
    Ok(conn)
}

/// Register `sqlite-vec` on this process, once.
///
/// `vec0` must be an available module on EVERY connection that creates or writes one of its tables,
/// so this is registered through SQLite's own auto-extension hook rather than per connection: a
/// `CREATE VIRTUAL TABLE ... USING vec0` on a connection without it fails at runtime. `Once` keeps
/// the (idempotent) registration off the per-operation path.
fn register_vec() {
    static REGISTERED: std::sync::Once = std::sync::Once::new();
    REGISTERED.call_once(|| {
        // SAFETY: `sqlite3_vec_init` has SQLite's extension entry-point signature
        // (`fn(*mut sqlite3, *mut *mut c_char, *const sqlite3_api_routines) -> c_int`), which is
        // exactly the `sqlite3_auto_extension` parameter; `transmute` is how `sqlite-vec`'s own
        // README binds it, because the crate types it more precisely than the C ABI.
        unsafe {
            rusqlite::ffi::sqlite3_auto_extension(Some(std::mem::transmute::<
                *const (),
                unsafe extern "C" fn(
                    *mut rusqlite::ffi::sqlite3,
                    *mut *mut std::os::raw::c_char,
                    *const rusqlite::ffi::sqlite3_api_routines,
                ) -> std::os::raw::c_int,
            >(
                sqlite_vec::sqlite3_vec_init as *const (),
            )));
        }
    });
}

/// The per-dimension `vec0` table name. One table per embedding width, because a `vec0` column has
/// its length fixed in the schema — that is also what makes a mixed-width store impossible to
/// compare by accident.
#[must_use]
pub fn vec_table(dim: usize) -> String {
    format!("chunks_vec_{dim}")
}

/// The embedding width behind a `vec0` table name, or `None` when the name is not one.
///
/// The inverse of [`vec_table`], and deliberately strict: the digits must be the WHOLE tail, which is
/// what separates a width table (`chunks_vec_1536`) from the shadow tables `vec0` keeps beside it
/// (`chunks_vec_1536_chunks`, `_rowids`, `_vector_chunks00`, `_info`). Counting shadows as widths
/// would make a rebuild of one width report four.
#[must_use]
fn vec_table_width(name: &str) -> Option<usize> {
    name.strip_prefix("chunks_vec_")?.parse().ok()
}

/// Every `vec0` table in the file, shadow tables excluded by [`vec_table_width`]'s strictness.
///
/// The one place that walks the widths, so a caller that needs the whole dense side does not
/// re-derive the shadow-table filter and count four entries per width (#289).
///
/// # Errors
/// Propagates a database failure.
fn vec_tables(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare("SELECT name FROM sqlite_master WHERE type='table'")?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    Ok(rows
        .filter_map(Result::ok)
        .filter(|name| vec_table_width(name).is_some())
        .collect())
}

/// Create the `vec0` table for `dim` if it is not there, and say whether it now exists.
///
/// A store accumulates one table per width it has ever seen; an embedder swap adds one and leaves the
/// old rows alone (they are unrankable at the new width for the same reason #227 excludes them).
///
/// # Errors
/// Propagates a database failure — including a `vec0` module that is not registered.
fn ensure_vec_table(conn: &Connection, dim: usize) -> rusqlite::Result<()> {
    conn.execute_batch(&format!(
        "CREATE VIRTUAL TABLE IF NOT EXISTS {} USING vec0(embedding float[{dim}])",
        vec_table(dim)
    ))
}

/// Whether a `vec0` width table of `dim` exists in `conn`'s file — the probe a later write or a test
/// makes before naming one.
///
/// `conn` must be a connection on the index, and must have the `vec0` module registered if it is to
/// be used for anything but this lookup.
#[must_use]
pub fn vec_table_exists(conn: &Connection, dim: usize) -> bool {
    conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1",
        params![vec_table(dim)],
        |r| r.get::<_, i64>(0),
    )
    .map(|n| n > 0)
    .unwrap_or(false)
}

/// What one `reindex` did — the report an operator acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReindexReport {
    /// Rows read from the transcripts and written back into a fresh index.
    pub imported: usize,
    /// Rows the rebuilt index holds once the import is done — the count an operator checks against
    /// the store. Not an "already have it" tally: a rebuild starts from an empty index, so it reads
    /// level with `imported` unless the store repeats an id (`chunks.id` is the primary key, so a
    /// repeat is skipped, not overwritten).
    pub total: usize,
    /// `vec0` tables dropped, one per embedding width the old index had seen.
    pub dropped_vec_tables: usize,
    /// Vectors re-inserted into the rebuilt `vec0` tables, summed over their widths.
    pub restored_vectors: usize,
    /// Where a corrupt index was moved to, when one had to be quarantined to rebuild at all. The
    /// file is renamed, never deleted: it is the only evidence of what went wrong.
    pub quarantined: Option<std::path::PathBuf>,
}

/// Open the index for a rebuild, quarantining a file that will not open at all.
///
/// A corrupt index is one of the cases a rebuild exists for, and it is exactly the case that cannot
/// be opened — `connect` succeeds (the file opens) and then the first statement answers "file is not
/// a database". So the open AND the schema pass are attempted, and only if that fails is the file
/// moved aside and a fresh one built. It is renamed rather than deleted, with any `-wal`/`-shm`
/// beside it: left in place those would be replayed against the new database, and the old file is
/// the only record of what went wrong.
fn open_for_rebuild(path: &Path) -> std::io::Result<(Connection, Option<std::path::PathBuf>)> {
    if let Ok(conn) = connect(path, true) {
        if conn.execute_batch(SCHEMA).is_ok() {
            return Ok((conn, None));
        }
        drop(conn);
    }
    let aside = path.with_extension(format!("corrupt-{}-{}", now_unix(), std::process::id()));
    if path.exists() {
        std::fs::rename(path, &aside).map_err(|e| {
            std::io::Error::new(
                e.kind(),
                format!(
                    "the index at {} is unreadable and could not be moved aside to {}: {e}",
                    path.display(),
                    aside.display()
                ),
            )
        })?;
        for suffix in ["-wal", "-shm"] {
            let side = std::path::PathBuf::from(format!("{}{suffix}", path.display()));
            if side.exists() {
                let _ = std::fs::rename(&side, format!("{}{suffix}", aside.display()));
            }
        }
    }
    let conn = connect(path, true).map_err(|e| bad(path, e))?;
    conn.execute_batch(SCHEMA).map_err(|e| bad(path, e))?;
    Ok((conn, Some(aside)))
}

/// How many imported rows one committed batch of a rebuild covers (#428).
///
/// A rebuild used to import the whole store in ONE transaction, which held the SQLite write lock
/// for the entire run — ~155.7 s for ~22k rows — so a live session's first write stalled behind it
/// (62 s of `[store] waiting on the dynmem write lock`). Committing every [`REBUILD_BATCH_ROWS`]
/// rows releases the write lock between batches, so a live writer gets it within one batch's worth
/// of work instead of the whole rebuild. 512 rows is a few tens of ms of writes and pays ~44
/// commits for a 22k-row store.
const REBUILD_BATCH_ROWS: usize = 512;

/// Rebuild the index under `dir` from the flat store, by dropping what is there and importing anew.
///
/// For the case a rebuild exists for: the index is derived, so when a rebuild is what the operator
/// asked for, no incremental repair is attempted — the rows and every `vec0` table are deleted, and
/// the store is imported again. The JSONL is untouched, which is what makes this safe to run.
///
/// Import and deletion share ONE connection, so the rebuild is not a write per row through a fresh
/// handle. The import commits in batches ([`REBUILD_BATCH_ROWS`]) rather than in one transaction
/// over the whole store (#428): a single transaction held the SQLite write lock across the entire
/// rebuild — ~155.7 s for ~22k rows on the operator's store — so a live session's first write
/// stalled 62 s waiting on it. Between batches the write lock is released so a live writer gets it.
///
/// A crash mid-import can leave a partially rebuilt index, but reads only move to the index once
/// the marker is `verified`, which the rebuilder writes only after the parity gate passes — so a
/// partial index is never served, and the next start rebuilds it again.
///
/// # Errors
/// Propagates any database or file failure. A missing flat store is an error, not an empty rebuild —
/// "reindex" against nothing would otherwise silently empty a working index.
pub fn reindex_from_jsonl(
    dir: impl AsRef<Path>,
    jsonl: impl AsRef<Path>,
) -> std::io::Result<ReindexReport> {
    let path = index_path(dir.as_ref());
    if !jsonl.as_ref().is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!(
                "no flat store at {} — there is nothing to rebuild the index from",
                jsonl.as_ref().display()
            ),
        ));
    }
    let (mut conn, quarantined) = open_for_rebuild(&path)?;
    // #428: phase 1 — drop the stale `vec0` tables and wipe `chunks` in ONE short transaction that
    // commits before the (long) import begins, so the write lock is not held across the whole
    // rebuild. IMMEDIATE for the same reason `insert` takes it: this transaction reads (the id
    // lookups) and then writes, and under WAL a DEFERRED one takes its write lock only at the
    // upgrade, where a second writer is answered SQLITE_BUSY at once instead of by the busy handler
    // — so a rebuild running beside a live session died "database is locked" rather than waiting
    // out its 5 s.
    let (tables, rowids): (Vec<String>, std::collections::HashMap<String, i64>) = {
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| bad(&path, e))?;
        // Every width the index ever saw, including widths this build's embedder would not produce —
        // a stale `vec0` table left behind is a table whose rows nothing will ever rank.
        //
        // One row per WIDTH, not per table: `vec0` keeps shadow tables beside each vector table
        // (`chunks_vec_N_chunks`, `_rowids`, `_vector_chunksNN`, `_info`), so a bare
        // `LIKE 'chunks_vec_%'` counts four or five tables for a single width and the report then
        // names a number that is not the number of widths. The vector table is exactly
        // `chunks_vec_<digits>`; its shadows all carry a suffix after the digits.
        let tables: Vec<String> = {
            let mut stmt = tx
                .prepare("SELECT name FROM sqlite_master WHERE type='table'")
                .map_err(|e| bad(&path, e))?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|e| bad(&path, e))?;
            rows.filter_map(Result::ok)
                .filter(|name| vec_table_width(name).is_some())
                .collect()
        };
        for table in &tables {
            tx.execute(&format!("DROP TABLE IF EXISTS {table}"), [])
                .map_err(|e| bad(&path, e))?;
            // `vec0`'s shadow tables (`_chunks`, `_rowids`, `_vector_chunksNN`, `_info`) are left
            // behind by a plain DROP of the parent on this extension, and a rebuild recreates the
            // same width from the same store — so they would be re-created against stale contents.
            let prefix = format!("{table}_");
            let shadows: Vec<String> = {
                let mut stmt = tx
                    .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name LIKE ?1")
                    .map_err(|e| bad(&path, e))?;
                let rows = stmt
                    .query_map(params![format!("{prefix}%")], |r| r.get::<_, String>(0))
                    .map_err(|e| bad(&path, e))?;
                rows.filter_map(Result::ok).collect()
            };
            for shadow in shadows {
                tx.execute(&format!("DROP TABLE IF EXISTS {shadow}"), [])
                    .map_err(|e| bad(&path, e))?;
            }
        }
        // #535: a live session addresses a row by its rowid (`ChunkText::Rowid`), so every
        // surviving id has to go back to the rowid it had. Reassigning one would make a session that
        // is already open read another memory's text for the row it was holding.
        let rowids: std::collections::HashMap<String, i64> = {
            let mut stmt = tx
                .prepare("SELECT id, rowid FROM chunks")
                .map_err(|e| bad(&path, e))?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
                .map_err(|e| bad(&path, e))?;
            rows.filter_map(Result::ok).collect()
        };
        tx.execute("DELETE FROM chunks", [])
            .map_err(|e| bad(&path, e))?;
        tx.commit().map_err(|e| bad(&path, e))?;
        (tables, rowids)
    };
    // #428: phase 2 — the import commits in batches, releasing the write lock between them.
    let (imported, restored_vectors, _) = migrate_with(&mut conn, jsonl.as_ref(), &rowids)?;
    // The marker write is one more short transaction (its own commit), not folded into the import.
    conn.execute(
        "INSERT INTO meta(key, value) VALUES ('last_reindex', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![now_unix()],
    )
    .map_err(|e| bad(&path, e))?;
    let total: i64 = conn
        .query_row("SELECT count(*) FROM chunks", [], |r| r.get(0))
        .map_err(|e| bad(&path, e))?;
    Ok(ReindexReport {
        imported,
        total: total as usize,
        dropped_vec_tables: tables.len(),
        restored_vectors,
        quarantined,
    })
}

/// Rows the index holds and the flat store has no line for (#534).
///
/// A verified index is the write target (`reads_from_index`), so every chunk written since the
/// switch exists only in the index: `chunks.jsonl` is frozen at what the parity gate saw. A drift
/// rebuild imports the flat store and deletes everything else, so these rows have to be read out
/// and merged back BEFORE the wipe — otherwise the memory is gone with no trace and no backup.
///
/// # Errors
/// Propagates a database failure, and an index that will not open at all (the operator's fall-back
/// notice is carried as the error, so the caller aborts the rebuild rather than wiping blind).
pub fn index_only_rows(
    dir: impl AsRef<Path>,
    jsonl: impl AsRef<Path>,
) -> std::io::Result<Vec<Row>> {
    let jsonl_ids: std::collections::HashSet<String> =
        crate::migration::jsonl_ids(jsonl)?.into_iter().collect();
    let db = match open(dir) {
        Open::Ok(db) => db,
        Open::FellBack(notice) => return Err(std::io::Error::other(notice)),
    };
    Ok(db
        .rows()?
        .into_iter()
        .map(|(_, row)| row)
        .filter(|row| !jsonl_ids.contains(&row.id))
        .collect())
}

/// How many drift-rebuild index backups are kept (#654).
///
/// The newest copy is the only one a repair can roll back to; the older ones are superseded copies
/// of the same index. #654 showed they never went away — 30 copies, 10.3 GB, most of them from the
/// #631 drift loop. Three keeps a recent rollback point plus the two before it without turning the
/// dynmem directory into a log.
pub const DRIFT_BACKUPS_KEPT: usize = 3;

/// Keep only the newest [`DRIFT_BACKUPS_KEPT`] drift backups in `dir` (#654).
///
/// Ordering is by the epoch stamp in the name, not by mtime, so a copy touched by a backup tool or
/// a `cp -p` is still ranked by WHEN IT WAS TAKEN. Only files matching this module's own name shape
/// are candidates: anything else in the dynmem directory (the live index, its `-wal`/`-shm`, an
/// operator's manual copy) is left alone. Best-effort: a failed delete costs disk, never
/// correctness.
pub fn prune_drift_backups(dir: impl AsRef<Path>) {
    let dir = dir.as_ref();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut backups: Vec<(u64, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            drift_backup_stamp(&name).map(|stamp| (stamp, entry.path()))
        })
        .collect();
    if backups.len() <= DRIFT_BACKUPS_KEPT {
        return;
    }
    // Oldest first; the overflow is dropped from the front.
    backups.sort();
    let doomed = backups.len() - DRIFT_BACKUPS_KEPT;
    for (_, path) in backups.into_iter().take(doomed) {
        let _ = std::fs::remove_file(path);
    }
}

/// The epoch stamp of a backup named `index.sqlite.drift-<unix>-<pid>`, or `None` for anything
/// else in the directory.
fn drift_backup_stamp(name: &str) -> Option<u64> {
    let rest = name.strip_prefix(INDEX_FILE)?.strip_prefix(".drift-")?;
    let (stamp, pid) = rest.split_once('-')?;
    if pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    stamp.parse().ok()
}

/// Copy the index aside before a rebuild wipes it (#534), so a repair gone wrong is recoverable.
///
/// `VACUUM INTO` rather than a file copy: the live index keeps a `-wal` beside it, and a bare copy
/// of the main file misses every page that has not been checkpointed — a backup that silently
/// lacks the newest rows is not a backup. The name carries the second and the pid so two rebuilds
/// cannot overwrite one another's evidence. Best effort by contract: `Ok(None)` means there was no
/// index to copy, which is the fresh-install case and not a failure.
///
/// #654: the copies accumulated unboundedly, so the older ones are pruned here, at backup time —
/// the copy just written is the newest, so the prune always keeps it.
///
/// # Errors
/// Propagates a database failure.
pub fn backup_index(dir: impl AsRef<Path>) -> std::io::Result<Option<PathBuf>> {
    let path = index_path(dir.as_ref());
    if !path.is_file() {
        return Ok(None);
    }
    let dest = dir.as_ref().join(format!(
        "{INDEX_FILE}.drift-{}-{}",
        now_unix(),
        std::process::id()
    ));
    let conn = connect(&path, true).map_err(|e| bad(&path, e))?;
    conn.execute("VACUUM INTO ?1", params![dest.to_string_lossy().as_ref()])
        .map_err(|e| bad(&path, e))?;
    prune_drift_backups(dir.as_ref());
    Ok(Some(dest))
}

/// The current time as SECONDS SINCE THE EPOCH, for the `last_reindex` marker.
///
/// Seconds rather than a formatted stamp: the colophon is read to answer "how stale is this index",
/// which is arithmetic on a number, and it keeps a date library off the dependency list.
#[must_use]
fn now_unix() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{secs}")
}

impl Database {
    /// The `last_reindex` marker, if the index records one — seconds since the epoch, as written.
    ///
    /// # Errors
    /// Propagates a database failure.
    pub fn last_reindex(&self) -> std::io::Result<Option<u64>> {
        let conn = connect(&self.path, false).map_err(|e| bad(&self.path, e))?;
        let value: Option<String> = conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'last_reindex'",
                [],
                |r| r.get(0),
            )
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                other => Err(bad(&self.path, other)),
            })?;
        Ok(value.and_then(|v| v.parse().ok()))
    }
}

/// Open the index for READING ALONE: no directory created, no schema applied, no pragma written.
///
/// [`open`] is the right call when a session is about to use the index and may need it created or
/// migrated. A diagnostic wants the file exactly as it lies — `dynmem migrate --status` must not
/// create an index, bump a schema, or repair anything, because a checker that changes what it
/// measures cannot be run to find out what state the store is in (#314).
///
/// `None` when there is no index file at all, which is a fact worth reporting rather than an error.
#[must_use]
pub fn open_read_only(dir: impl AsRef<Path>) -> Option<Database> {
    let path = index_path(dir.as_ref());
    path.is_file().then_some(Database { path })
}

/// Open (creating or migrating as needed) the index under `dir`.
///
/// A missing directory is created. Everything that can go wrong — an unreadable file, a corrupt
/// database, a newer schema — comes back as [`Open::FellBack`] carrying the one notice, never as an
/// error, because a session must start.
#[must_use]
pub fn open(dir: impl AsRef<Path>) -> Open {
    let path = index_path(dir.as_ref());
    if let Some(parent) = path.parent() {
        // #386: the index lives under `<config-home>/dynmem`, so the directory is created through
        // the ONE choke point — this call may be what first creates the config home itself.
        let _ = jack_config::create_private_dir_all(parent);
    }
    match prepare(&path) {
        Ok(()) => Open::Ok(Database { path }),
        Err(err) => Open::FellBack(format!(
            "dynmem index {} is unusable ({err}); falling back to chunks.jsonl",
            path.display()
        )),
    }
}

/// Create or migrate the schema, refusing a file from a newer build.
///
/// #491: the schema statements here WRITE (`execute_batch(SCHEMA)`, the `user_version` pragma
/// update), so a foreign process holding the SQLite write lock past the 5 s `busy_timeout` would
/// otherwise make `open()` answer [`Open::FellBack`] rather than wait — the same "a budget stops
/// the job" defect, on the open path. The whole sequence is run through [`with_write_retry`], so a
/// live holder is waited out; a newer-schema refusal is not a busy answer and returns at once.
fn prepare(path: &Path) -> std::io::Result<()> {
    with_write_retry(|| {
        let conn = connect(path, true).map_err(|e| bad(path, e))?;
        // `user_version` is SQLite's own slot, so no bootstrap table is needed to read the version
        // of a file that may not have one yet.
        let found: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(|e| bad(path, e))?;
        if found > SCHEMA_VERSION {
            return Err(std::io::Error::other(format!(
                "schema v{found} is newer than this build's v{SCHEMA_VERSION}"
            )));
        }
        conn.execute_batch(SCHEMA).map_err(|e| bad(path, e))?;
        conn.pragma_update(None, "user_version", SCHEMA_VERSION)
            .map_err(|e| bad(path, e))?;
        Ok(())
    })
}

/// A database failure that keeps the `rusqlite` error reachable underneath the `io::Error`.
///
/// `std::io::Error` stays the store's public error type (#491), but the write retry has to tell a
/// brief lock contention from a fatal failure. Carrying the `rusqlite` error as the `io::Error`'s
/// source (rather than flattening it into a string) lets the retry classify it without parsing a
/// message, and keeps `Display` byte-for-byte what it was.
#[derive(Debug)]
struct DbError {
    path: PathBuf,
    source: rusqlite::Error,
}

impl std::fmt::Display for DbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.source)
    }
}

impl std::error::Error for DbError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// The error for "this file is not an index this build can use".
fn bad(db: &Path, err: rusqlite::Error) -> std::io::Error {
    std::io::Error::other(DbError {
        path: db.to_path_buf(),
        source: err,
    })
}

/// Whether SQLite is telling us the file is briefly held by another PROCESS.
///
/// Only `SQLITE_BUSY` (`DatabaseBusy`) is a lock a live holder will drop. `SQLITE_LOCKED`
/// (`DatabaseLocked`, code 6) is the same-connection / shared-cache table lock: the busy handler
/// is not invoked for it and another process exiting does not clear it, so there is nothing to
/// wait out — it is returned at once.
fn is_busy(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(e, _) if e.code == rusqlite::ErrorCode::DatabaseBusy
    )
}

/// Classify an `io::Error` from this module: is the database briefly held by a live writer?
fn is_busy_io(err: &std::io::Error) -> bool {
    err.get_ref()
        .and_then(|e| e.downcast_ref::<DbError>())
        .is_some_and(|e| is_busy(&e.source))
}

/// How long a contended write sleeps before trying the lock again, and the ceiling its backoff
/// ramps to.
const WRITE_RETRY_FIRST: std::time::Duration = std::time::Duration::from_millis(25);
const WRITE_RETRY_CEILING: std::time::Duration = std::time::Duration::from_millis(250);

/// How often a still-waiting retry says so on the dynmem debug sink (#491).
///
/// A wait that never fails the write must not be invisible: a wedged holder is announced every
/// 30 s, so an operator reading the session's debug file can see why a write is slow instead of
/// guessing at a hang.
const WRITE_WAIT_LOG_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

/// The waiting diagnostic: elapsed seconds on the write lock, and that the holder is unknown.
///
/// SQLite does not expose the write-lock holder's pid, and jack-dynmem keeps no holder-pid record
/// of its own, so the line says `holder=unknown` rather than inventing an id (#491).
fn write_wait_line(waited_secs: u64) -> String {
    format!("[store] waiting on the dynmem write lock ({waited_secs}s, holder=unknown)")
}

/// Run a write, and if SQLite answers `SQLITE_BUSY`, wait for the holder to let go and try again —
/// never giving up on a budget (#491).
///
/// The wait is bounded by the HOLDER'S LIVENESS and nothing else. That is safe because SQLite's
/// write lock is an OS advisory lock: the kernel drops it the instant the holding process exits or
/// crashes, so a lock we can still observe is one a live process is holding. A fixed total budget
/// would instead fail a live-but-slow holder — a rebuild, a reindex, a migration — which is exactly
/// the "a budget never stops the job" rule this issue is about. There is deliberately **no**
/// attempt count or elapsed ceiling that returns an error: a long wait is reported every 30 s on
/// the dynmem debug sink ([`WRITE_WAIT_LOG_INTERVAL`]) and kept waiting.
///
/// Only `SQLITE_BUSY` is retried. `SQLITE_LOCKED` (code 6, [`rusqlite::ErrorCode::DatabaseLocked`])
/// is the same-connection / shared-cache table lock: the busy handler is not invoked for it and
/// another process exiting does not clear it, so there is nothing to wait out and it is returned
/// at once. Equally, any other error is not contention and is returned at once.
fn with_write_retry<T>(op: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    with_write_retry_every(WRITE_WAIT_LOG_INTERVAL, crate::debug::sink().as_deref(), op)
}

/// The interval- and sink-parameterised core of [`with_write_retry`].
///
/// Split out so a test can assert the waiting diagnostic without waiting 30 s and without touching
/// the process environment; the public wrapper fixes the interval at [`WRITE_WAIT_LOG_INTERVAL`]
/// and resolves the sink from the environment.
fn with_write_retry_every<T>(
    wait_log_every: std::time::Duration,
    sink: Option<&Path>,
    mut op: impl FnMut() -> std::io::Result<T>,
) -> std::io::Result<T> {
    let started = std::time::Instant::now();
    let mut reported: u32 = 0;
    let mut delay = WRITE_RETRY_FIRST;
    loop {
        match op() {
            Ok(value) => return Ok(value),
            Err(err) if is_busy_io(&err) => {
                let waited = started.elapsed();
                // Report once per interval crossed: the due time of the next line is
                // `wait_log_every * (reported + 1)`, saturating so a zero interval cannot hang.
                let due = wait_log_every.saturating_mul(reported.saturating_add(1));
                if waited >= due {
                    crate::debug::emit(sink, &write_wait_line(waited.as_secs()));
                    reported = reported.saturating_add(1);
                }
                std::thread::sleep(delay);
                delay = (delay * 2).min(WRITE_RETRY_CEILING);
            }
            Err(err) => return Err(err),
        }
    }
}

impl Database {
    /// The index file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether `id` is already stored.
    ///
    /// # Errors
    /// Propagates a database failure.
    pub fn contains(&self, id: &str) -> std::io::Result<bool> {
        let conn = connect(&self.path, false).map_err(|e| bad(&self.path, e))?;
        let count: i64 = conn
            .query_row(
                "SELECT count(*) FROM chunks WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .map_err(|e| bad(&self.path, e))?;
        Ok(count > 0)
    }

    /// Rows across every `vec0` table — how much of the store the DENSE index can actually rank.
    ///
    /// The counterpart of `len` for the vector side: a rebuild that restored the text and not the
    /// vectors leaves `len` level with the store while this falls to zero, which is what the
    /// `dynmem-index` vitals row has to notice (#861 review).
    ///
    /// # Errors
    /// Propagates a database failure.
    pub fn dense_len(&self) -> std::io::Result<usize> {
        let conn = connect(&self.path, false).map_err(|e| bad(&self.path, e))?;
        let tables = vec_tables(&conn).map_err(|e| bad(&self.path, e))?;
        let mut total = 0usize;
        for table in tables {
            let n: i64 = conn
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
                .map_err(|e| bad(&self.path, e))?;
            total += n as usize;
        }
        Ok(total)
    }

    /// Which rowids the dense index can rank — every `vec0` entry, summed over its widths.
    ///
    /// The membership [`Self::dense_len`] only counts, and the thing `ensure_indexed` diffs against:
    /// a width is not part of the answer, only whether the row is reachable by KNN at all (#289).
    ///
    /// # Errors
    /// Propagates a database failure.
    pub fn dense_ids(&self) -> std::io::Result<HashSet<u64>> {
        let conn = connect(&self.path, false).map_err(|e| bad(&self.path, e))?;
        let tables = vec_tables(&conn).map_err(|e| bad(&self.path, e))?;
        let mut ids = HashSet::new();
        for table in tables {
            let mut stmt = conn
                .prepare(&format!("SELECT rowid FROM {table}"))
                .map_err(|e| bad(&self.path, e))?;
            let rows = stmt
                .query_map([], |r| r.get::<_, i64>(0))
                .map_err(|e| bad(&self.path, e))?;
            for rowid in rows {
                ids.insert(rowid.map_err(|e| bad(&self.path, e))? as u64);
            }
        }
        Ok(ids)
    }

    /// Give the dense index every vector the store already holds and it is missing — **missing ids
    /// only**, so it is cheap to run beside a live session (#289).
    ///
    /// The lag this exists for is a write that reached `chunks` and not `vec0`: the idle backfill's
    /// own `set_vector`, a crash between the two halves of one, anything that got the row durable and
    /// then died. Reindexing the whole store to recover a handful of rows is what the operator was
    /// previously told to do by hand, so this is the automatic stand-in — it only ever INSERTs the
    /// absent entries and never touches a row that is already rankable.
    ///
    /// Returns how many entries it restored; `0` means the index was already level and is the
    /// healthy case, not a failure.
    ///
    /// # Errors
    /// Propagates a database failure, including a `vec0` module that is not registered. A caller on
    /// the turn path should treat that as fail-open: the rows and their text are untouched, so the
    /// only loss is that those rows rank on text alone until the next attempt.
    pub fn ensure_indexed(&self) -> std::io::Result<usize> {
        with_write_retry(|| self.ensure_indexed_once())
    }

    /// One attempt at [`Self::ensure_indexed`], repeated by the retry loop on contention.
    fn ensure_indexed_once(&self) -> std::io::Result<usize> {
        let mut conn = connect(&self.path, true).map_err(|e| bad(&self.path, e))?;
        // IMMEDIATE for the same reason `insert` takes it: this reads (the id lookups) and then
        // writes, and a DEFERRED transaction starting on a read is answered SQLITE_BUSY at once
        // rather than through the busy handler when a live session is writing.
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| bad(&self.path, e))?;
        let indexed = vec_tables(&tx).map_err(|e| bad(&self.path, e))?;
        let mut present: HashSet<u64> = HashSet::new();
        for table in indexed {
            let mut stmt = tx
                .prepare(&format!("SELECT rowid FROM {table}"))
                .map_err(|e| bad(&self.path, e))?;
            let rows = stmt
                .query_map([], |r| r.get::<_, i64>(0))
                .map_err(|e| bad(&self.path, e))?;
            for rowid in rows {
                present.insert(rowid.map_err(|e| bad(&self.path, e))? as u64);
            }
        }
        // Every vector-carrying row, with the width taken from `vec_dim` where it is recorded and
        // from the BLOB only when it is not — the two can only disagree on a row written before the
        // column existed, and the stored blob is always the truth about its own length.
        let candidates: Vec<(u64, Option<i64>, Vec<u8>)> = {
            let mut stmt = tx
                .prepare("SELECT rowid, vec_dim, vec FROM chunks WHERE vec IS NOT NULL")
                .map_err(|e| bad(&self.path, e))?;
            let rows = stmt
                .query_map([], |r| {
                    let rowid: i64 = r.get(0)?;
                    let dim: Option<i64> = r.get(1)?;
                    let vec: Vec<u8> = r.get(2)?;
                    Ok((rowid as u64, dim, vec))
                })
                .map_err(|e| bad(&self.path, e))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|e| bad(&self.path, e))?
        };
        let mut restored = 0usize;
        for (rowid, dim, bytes) in candidates {
            if present.contains(&rowid) || bytes.is_empty() || bytes.len() % 4 != 0 {
                continue;
            }
            let width = match usize::try_from(dim.unwrap_or(0)) {
                Ok(0) | Err(_) => bytes.len() / 4,
                Ok(width) if width * 4 == bytes.len() => width,
                // A `vec_dim` that does not match the blob cannot be indexed at either width, so the
                // blob's own length wins — the same choice `record` makes for a fresh row.
                Ok(_) => bytes.len() / 4,
            };
            ensure_vec_table(&tx, width).map_err(|e| bad(&self.path, e))?;
            tx.execute(
                &format!(
                    "INSERT INTO {}(rowid, embedding) VALUES (?1, ?2)",
                    vec_table(width)
                ),
                params![rowid as i64, &bytes],
            )
            .map_err(|e| bad(&self.path, e))?;
            restored += 1;
        }
        tx.commit().map_err(|e| bad(&self.path, e))?;
        Ok(restored)
    }

    /// Number of rows (vitals and the migration report).
    ///
    /// # Errors
    /// Propagates a database failure.
    pub fn len(&self) -> std::io::Result<usize> {
        let conn = connect(&self.path, false).map_err(|e| bad(&self.path, e))?;
        let n: i64 = conn
            .query_row("SELECT count(*) FROM chunks", [], |r| r.get(0))
            .map_err(|e| bad(&self.path, e))?;
        Ok(n as usize)
    }

    /// Whether the store holds no rows.
    ///
    /// # Errors
    /// Propagates a database failure.
    pub fn is_empty(&self) -> std::io::Result<bool> {
        Ok(self.len()? == 0)
    }

    /// Drop every `vec0` width table that no row in the index can be placed in, returning the widths
    /// dropped — the stale-table half of #314.
    ///
    /// A width table is stale when the store has no row of that width: nothing will ever rank in it,
    /// and worse, an insert that picks it by name fails on a dimension mismatch instead of the write
    /// landing somewhere real. That is the `chunks_vec_6144` case — the table an older build created
    /// by passing the BLOB's byte length (6144) where the float width (1536) belonged.
    ///
    /// The width a table actually holds is measured from the rows, never assumed from its name: a row
    /// counts for a width when its recorded `vec_dim` is that width, or (when `vec_dim` is absent) its
    /// BLOB is that many floats long.
    ///
    /// Only the parent is dropped first, and the shadows are swept AFTER it. `vec0`'s `xDestroy`
    /// takes its `_chunks` / `_rowids` / `_vector_chunksNN` / `_info` shadows with it, so dropping
    /// them first left the parent's own teardown looking for tables already gone — the `SQL logic
    /// error` the first cut hit and the read polluted every row of (#314). Sweeping afterwards is the
    /// belt to that brace: `IF EXISTS` means it costs nothing where `xDestroy` did its job, and still
    /// clears a shadow if some `vec0` build leaves one behind.
    ///
    /// # Errors
    /// Propagates a database failure.
    pub fn prune_stale_vec_tables(&self) -> std::io::Result<Vec<usize>> {
        with_write_retry(|| self.prune_stale_vec_tables_once())
    }

    /// One attempt at [`Self::prune_stale_vec_tables`], repeated by the retry loop on contention.
    fn prune_stale_vec_tables_once(&self) -> std::io::Result<Vec<usize>> {
        let conn = connect(&self.path, true).map_err(|e| bad(&self.path, e))?;
        let mut dropped = Vec::new();
        for table in vec_tables(&conn).map_err(|e| bad(&self.path, e))? {
            let Some(width) = vec_table_width(&table) else {
                continue;
            };
            let held: i64 = conn
                .query_row(
                    "SELECT count(*) FROM chunks WHERE vec_dim = ?1 \
                     OR (vec_dim IS NULL AND length(vec) = ?2)",
                    params![width as i64, (width * 4) as i64],
                    |r| r.get(0),
                )
                .map_err(|e| bad(&self.path, e))?;
            if held > 0 {
                continue;
            }
            // Read the shadow names first — once the parent is gone they can no longer be found.
            let shadows = self.shadow_tables(&conn, &table)?;
            conn.execute(&format!("DROP TABLE IF EXISTS {table}"), [])
                .map_err(|e| bad(&self.path, e))?;
            for shadow in shadows {
                conn.execute(&format!("DROP TABLE IF EXISTS {shadow}"), [])
                    .map_err(|e| bad(&self.path, e))?;
            }
            jack_provider::diag::emit(&format!(
                "jack: dropped stale dynmem vector table {table} — no row in the index is {width}-dim"
            ));
            dropped.push(width);
        }
        Ok(dropped)
    }

    /// Create the `vec0` width table for `dim` if it is absent, through a registered connection.
    ///
    /// The test-side door onto [`ensure_vec_table`], so a fixture can plant a table at a width the
    /// build does not produce (a stale one) without hand-registering the module (#314).
    ///
    /// # Errors
    /// Propagates a database failure.
    pub fn create_vec_table(&self, dim: usize) -> std::io::Result<()> {
        with_write_retry(|| {
            let conn = connect(&self.path, true).map_err(|e| bad(&self.path, e))?;
            ensure_vec_table(&conn, dim).map_err(|e| bad(&self.path, e))
        })
    }

    /// The `vec0` shadow tables belonging to `parent`, which a plain `DROP` of the parent leaves.
    fn shadow_tables(&self, conn: &Connection, parent: &str) -> std::io::Result<Vec<String>> {
        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name LIKE ?1")
            .map_err(|e| bad(&self.path, e))?;
        let rows = stmt
            .query_map(params![format!("{parent}_%")], |r| r.get::<_, String>(0))
            .map_err(|e| bad(&self.path, e))?;
        Ok(rows.filter_map(Result::ok).collect())
    }
}

/// One row as stored — the durable shape, independent of the resident [`crate::vector::Chunk`].
#[derive(Debug, Clone)]
pub struct Row {
    /// Stable id.
    pub id: String,
    /// The session that wrote it (`meta.sessionId`), lifted to a column for the scope filter.
    pub session_id: Option<String>,
    /// The producing endpoint's own model name.
    pub producer: Option<String>,
    /// The canonical namespace of `vec`.
    pub model: Option<String>,
    /// Unix seconds at insert.
    pub created_at: i64,
    /// The remaining caller metadata, JSON.
    pub meta: Option<String>,
    /// The chunk text.
    pub text: String,
    /// The vector, little-endian f32 bytes.
    pub vec: Vec<u8>,
    /// The vector's dimension, so a mixed-width store is visible without decoding.
    pub vec_dim: Option<i64>,
}

/// The vector as the store's BLOB bytes: f32 little-endian, the one encoding a round-trip preserves
/// exactly on every target (a JSON float list loses bits and costs ~5–10× the bytes).
#[must_use]
pub fn encode_vec(vec: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(vec.len() * 4);
    for f in vec {
        out.extend_from_slice(&f.to_le_bytes());
    }
    out
}

/// Decode a stored BLOB back to a vector. A byte length that is not a whole number of `f32`s yields
/// an empty vector rather than a truncated one — a partial vector would be compared at the wrong
/// width.
#[must_use]
pub fn decode_vec(bytes: &[u8]) -> Vec<f32> {
    if bytes.len() % 4 != 0 {
        return Vec::new();
    }
    bytes
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

/// The embedding WIDTH of a stored vector BLOB: its float count, **not** its byte count.
///
/// The two differ by four, and confusing them is what created a stale `chunks_vec_6144` table
/// beside every real `chunks_vec_1536` one (#314): 1536 floats are 6144 bytes, so a `vec0` built
/// from `bytes.len()` is four times too wide and then rejects every real vector with "Expected
/// 6144 dimensions but received 1536" — the index stops being writable while the store is fine.
///
/// A width path that already holds `&[f32]` should use `vec.len()`; this is for the paths holding
/// the [`encode_vec`] BLOB, where `len()` is the wrong quantity.
#[must_use]
pub fn vec_width(bytes: &[u8]) -> usize {
    bytes.len() / 4
}

impl Database {
    /// Every stored row, oldest first — the load path.
    ///
    /// The text is **returned** rather than kept by the caller until it has been fed to the corpus
    /// statistics, so nothing proportional to the text is retained by the store; the returned
    /// [`Row`] carries the rowid in its [`crate::vector::ChunkText`] locator instead.
    ///
    /// # Errors
    /// Propagates a database failure.
    pub fn rows(&self) -> std::io::Result<Vec<(u64, Row)>> {
        let conn = connect(&self.path, false).map_err(|e| bad(&self.path, e))?;
        let mut stmt = conn
            .prepare(
                "SELECT rowid, id, session_id, producer, model, created_at, meta, text, vec, vec_dim \
                 FROM chunks ORDER BY rowid",
            )
            .map_err(|e| bad(&self.path, e))?;
        let mut out = Vec::new();
        let mut rows = stmt.query([]).map_err(|e| bad(&self.path, e))?;
        while let Some(row) = rows.next().map_err(|e| bad(&self.path, e))? {
            out.push((
                row.get::<_, i64>(0).map_err(|e| bad(&self.path, e))? as u64,
                Row {
                    id: row.get(1).map_err(|e| bad(&self.path, e))?,
                    session_id: row.get(2).map_err(|e| bad(&self.path, e))?,
                    producer: row.get(3).map_err(|e| bad(&self.path, e))?,
                    model: row.get(4).map_err(|e| bad(&self.path, e))?,
                    created_at: row.get(5).map_err(|e| bad(&self.path, e))?,
                    meta: row.get(6).map_err(|e| bad(&self.path, e))?,
                    text: row.get(7).map_err(|e| bad(&self.path, e))?,
                    vec: row
                        .get::<_, Option<Vec<u8>>>(8)
                        .map_err(|e| bad(&self.path, e))?
                        .unwrap_or_default(),
                    vec_dim: row.get(9).map_err(|e| bad(&self.path, e))?,
                },
            ));
        }
        Ok(out)
    }

    /// One row's text by rowid — the locator read.
    ///
    /// # Errors
    /// Propagates a database failure. A rowid that no longer exists is `Ok(None)`.
    pub fn text(&self, rowid: u64) -> std::io::Result<Option<String>> {
        let conn = connect(&self.path, false).map_err(|e| bad(&self.path, e))?;
        let found = conn
            .query_row(
                "SELECT text FROM chunks WHERE rowid = ?1",
                params![rowid as i64],
                |r| r.get(0),
            )
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                other => Err(bad(&self.path, other)),
            })?;
        Ok(found)
    }

    /// Insert one chunk-shaped row in its own transaction, returning its rowid — the sqlite write
    /// path, shared by the store's own writers so the column set is named once.
    ///
    /// The session id is lifted out of `meta` into its own indexed column (the shape a scope filter
    /// and the `reindex` order both read), and the vector goes in as bytes plus its dimension.
    ///
    /// # Errors
    /// Propagates a database failure, including a `vec0` table that could not be created.
    pub fn insert_chunk(
        &self,
        id: &str,
        text: &str,
        vec: &[f32],
        model: Option<&str>,
        producer: Option<&str>,
        meta: Option<&serde_json::Value>,
    ) -> std::io::Result<u64> {
        let session_id = meta
            .and_then(|m| m.get("sessionId"))
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let rowid = self.insert(&Row {
            id: id.to_string(),
            session_id,
            producer: producer.map(str::to_string),
            model: model.map(str::to_string),
            created_at: now_secs(),
            meta: meta.map(serde_json::Value::to_string),
            text: text.to_string(),
            vec: encode_vec(vec),
            vec_dim: (!vec.is_empty()).then_some(vec.len() as i64),
        })?;
        debug_assert!(rowid > 0);
        Ok(rowid)
    }

    /// A `vec0` KNN query: the `limit` nearest rowids to `vec`, nearest first, restricted to rows
    /// whose namespace is exactly `model` (or, when `model` is `None`, to rows with no namespace —
    /// the wildcard rule of #227, applied in SQL rather than after the fact).
    ///
    /// # Errors
    /// Propagates a database failure. A width with no `vec0` table yet is `Ok(vec![])`: the store has
    /// no vector at that width, so nothing can be near.
    pub fn knn(
        &self,
        vec: &[f32],
        model: Option<&str>,
        limit: usize,
    ) -> std::io::Result<Vec<(u64, f64)>> {
        if vec.is_empty() {
            return Ok(Vec::new());
        }
        let dim = vec.len();
        let conn = connect(&self.path, false).map_err(|e| bad(&self.path, e))?;
        let table = vec_table(dim);
        let has: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1",
                params![table],
                |r| r.get(0),
            )
            .map_err(|e| bad(&self.path, e))?;
        if has == 0 {
            return Ok(Vec::new());
        }
        // `vec0` reports the distance as `distance = 1 - cosine`; rows are ordered by it and the
        // model filter is applied on the join so the LIMIT is spent on eligible rows.
        let sql = match model {
            Some(_) => format!(
                "SELECT v.rowid, v.distance FROM {table} v JOIN chunks c ON c.rowid = v.rowid \
                 WHERE c.model = ?1 AND v.embedding MATCH ?2 AND k = ?3 ORDER BY v.distance"
            ),
            None => format!(
                "SELECT v.rowid, v.distance FROM {table} v JOIN chunks c ON c.rowid = v.rowid \
                 WHERE c.model IS NULL AND v.embedding MATCH ?1 AND k = ?2 ORDER BY v.distance"
            ),
        };
        let mut stmt = conn.prepare(&sql).map_err(|e| bad(&self.path, e))?;
        let read = |row: &rusqlite::Row<'_>| {
            Ok((
                row.get::<_, i64>(0).unwrap_or(0) as u64,
                row.get::<_, f64>(1).unwrap_or(1.0),
            ))
        };
        let mut out = Vec::new();
        let mut rows = match model {
            Some(m) => stmt
                .query(params![m, encode_vec(vec), limit as i64])
                .map_err(|e| bad(&self.path, e))?,
            None => stmt
                .query(params![encode_vec(vec), limit as i64])
                .map_err(|e| bad(&self.path, e))?,
        };
        while let Some(row) = rows.next().map_err(|e| bad(&self.path, e))? {
            out.push(read(row).map_err(|e| bad(&self.path, e))?);
        }
        Ok(out)
    }

    /// Insert one row in its own transaction, returning its rowid — the locator a [`crate::vector::Chunk`]
    /// keeps instead of the text.
    ///
    /// An id that is already present is a no-op that returns the existing rowid, so a migration can be
    /// re-run and a plain write can stay unconditional.
    ///
    /// # Errors
    /// Propagates a database failure.
    pub fn insert(&self, row: &Row) -> std::io::Result<u64> {
        // #491: a writer that holds the file longer than `busy_timeout` (a rebuild, a reindex, a
        // migration) is waited out rather than failed — see [`with_write_retry`].
        with_write_retry(|| self.insert_once(row))
    }

    /// One attempt at [`Self::insert`] — the body the retry loop repeats until the lock is free.
    fn insert_once(&self, row: &Row) -> std::io::Result<u64> {
        let mut conn = connect(&self.path, true).map_err(|e| bad(&self.path, e))?;
        // IMMEDIATE, not the default DEFERRED: this transaction reads (the id lookup) and then writes,
        // and a deferred one that starts on a read takes its write lock only at the upgrade — where
        // WAL answers SQLITE_BUSY at once instead of running the busy handler, so a second writer
        // fails rather than waits. Taking the write lock up front is what makes `busy_timeout` apply.
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| bad(&self.path, e))?;
        if let Ok(existing) = tx.query_row(
            "SELECT rowid FROM chunks WHERE id = ?1",
            params![row.id],
            |r| r.get::<_, i64>(0),
        ) {
            return Ok(existing as u64);
        }
        tx.execute(
            "INSERT INTO chunks(id, session_id, producer, model, created_at, meta, text, vec, vec_dim) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                row.id,
                row.session_id,
                row.producer,
                row.model,
                row.created_at,
                row.meta,
                row.text,
                if row.vec.is_empty() { None } else { Some(&row.vec) },
                row.vec_dim,
            ],
        )
        .map_err(|e| bad(&self.path, e))?;
        let rowid = tx.last_insert_rowid() as u64;
        // The KNN side table for this width, INSIDE the same transaction. A row's vector is only
        // half-written if `vec0` is maintained elsewhere: the REBUILD path imports through this
        // function, so a version that left this out would restore every `chunks` row and drop the
        // whole dense index on the floor — an index that looks populated and ranks nothing.
        // Only an actual vector needs a table (#227: a sparse row has no vector to place).
        if !row.vec.is_empty() {
            if let Some(dim) = row.vec_dim {
                let dim = dim as usize;
                ensure_vec_table(&tx, dim).map_err(|e| bad(&self.path, e))?;
                tx.execute(
                    &format!(
                        "INSERT INTO {}(rowid, embedding) VALUES (?1, ?2)",
                        vec_table(dim)
                    ),
                    params![rowid as i64, &row.vec],
                )
                .map_err(|e| bad(&self.path, e))?;
            }
        }
        tx.commit().map_err(|e| bad(&self.path, e))?;
        Ok(rowid)
    }

    /// Delete one row by id (and its `vec0` entry), returning whether it existed.
    ///
    /// The FTS side needs no line here: the `chunks_ad` trigger indexes the removal. The vector does,
    /// because `vec0` is a separate table and the width has to be read off the row before it goes —
    /// deleting blindly across every width would be one `DELETE` per width ever seen.
    ///
    /// # Errors
    /// Propagates a database failure.
    pub fn delete(&self, id: &str) -> std::io::Result<bool> {
        with_write_retry(|| self.delete_once(id))
    }

    /// One attempt at [`Self::delete`], repeated by the retry loop on contention.
    fn delete_once(&self, id: &str) -> std::io::Result<bool> {
        let conn = connect(&self.path, true).map_err(|e| bad(&self.path, e))?;
        let found: Option<(i64, Option<i64>)> = conn
            .query_row(
                "SELECT rowid, vec_dim FROM chunks WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                other => Err(bad(&self.path, other)),
            })?;
        let Some((rowid, dim)) = found else {
            return Ok(false);
        };
        if let Some(dim) = dim {
            let _ = conn.execute(
                &format!("DELETE FROM {} WHERE rowid = ?1", vec_table(dim as usize)),
                params![rowid],
            );
        }
        conn.execute("DELETE FROM chunks WHERE rowid = ?1", params![rowid])
            .map_err(|e| bad(&self.path, e))?;
        Ok(true)
    }

    /// The ids the FTS index matches for `query_text`, ranked by FTS5's own BM25 — the whole text
    /// index in one query, instead of scoring every candidate in Rust.
    ///
    /// This is the **nomination** half of an indexed recall: [`crate::vector::search_scoped`] calls
    /// it, with [`Self::knn`] as the dense half. FTS5's score is a different scorer from the
    /// store's own BM25 — a built-in `k1` and an IDF clamped at `1e-6` — so the caller RE-SCORES
    /// these rows and takes the order from its own scorer (#314); only the blocking is FTS's. Rows
    /// come back FTS-ordered, so the caller's re-score is a reorder, not a re-selection: a hit FTS
    /// never nominated cannot be recovered here, which is why the nomination window is wider than
    /// `k`. The scoping, the namespace rule and the fusion are shared with the flat store, which is
    /// what makes the two rankings agree (`the_index_ranks_like_the_flat_store`).
    ///
    /// # Errors
    /// Propagates a database failure. A blank query is `Ok(vec![])` — FTS5 refuses an empty MATCH.
    pub fn fts(&self, query_text: &str, limit: usize) -> std::io::Result<Vec<(u64, f64)>> {
        if query_text.trim().is_empty() {
            return Ok(Vec::new());
        }
        let conn = connect(&self.path, false).map_err(|e| bad(&self.path, e))?;
        let mut stmt = conn
            .prepare(
                "SELECT rowid, bm25(chunks_fts) AS score FROM chunks_fts \
                 WHERE chunks_fts MATCH ?1 ORDER BY score LIMIT ?2",
            )
            .map_err(|e| bad(&self.path, e))?;
        let mut rows = stmt
            .query(params![fts_query(query_text), limit as i64])
            .map_err(|e| bad(&self.path, e))?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().map_err(|e| bad(&self.path, e))? {
            out.push((
                row.get::<_, i64>(0).map_err(|e| bad(&self.path, e))? as u64,
                row.get::<_, f64>(1).map_err(|e| bad(&self.path, e))?,
            ));
        }
        Ok(out)
    }

    /// Replace an existing row wholesale with `row`, returning `false` when the id is absent.
    ///
    /// A store that appends a second line for an id means the later line wins (#706), and a line
    /// can change more than its vector — the text, the metadata, the namespace. `set_vector` only
    /// moves the vector, so a migration that used it alone would leave a superseded line's `text`
    /// behind and the parity probe would then rank the index differently from the store.
    ///
    /// The `vec0` entry is moved only when the vector or its width actually changed: a backfill
    /// that re-sends the same vector should not churn the dense index (and a width change has to
    /// drop the old table's row, which `set_vector` already knows how to do).
    ///
    /// # Errors
    /// Propagates a database failure.
    pub fn replace(&self, row: &Row) -> std::io::Result<bool> {
        with_write_retry(|| self.replace_once(row))
    }

    /// One attempt at [`Self::replace`], repeated by the retry loop on contention.
    fn replace_once(&self, row: &Row) -> std::io::Result<bool> {
        let conn = connect(&self.path, true).map_err(|e| bad(&self.path, e))?;
        // `vec` is nullable (a sparse row has none), so the old value is an `Option` too.
        let existing: Option<(i64, Option<Vec<u8>>, Option<i64>)> = conn
            .query_row(
                "SELECT rowid, vec, vec_dim FROM chunks WHERE id = ?1",
                params![row.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                other => Err(bad(&self.path, other)),
            })?;
        let Some((rowid, old_vec, old_dim)) = existing else {
            return Ok(false);
        };
        // The text is in the UPDATE below and the `chunks_au` trigger rewrites the FTS entry from
        // it, so search follows the supersede for free.
        conn.execute(
            "UPDATE chunks SET session_id = ?2, producer = ?3, model = ?4, created_at = ?5, \
             meta = ?6, text = ?7, vec = ?8, vec_dim = ?9 WHERE id = ?1",
            params![
                row.id,
                row.session_id,
                row.producer,
                row.model,
                row.created_at,
                row.meta,
                row.text,
                if row.vec.is_empty() {
                    None
                } else {
                    Some(&row.vec)
                },
                row.vec_dim,
            ],
        )
        .map_err(|e| bad(&self.path, e))?;
        // `vec0` is churned only on a real change: a backfill that re-sends the same vector would
        // otherwise delete and re-insert the whole dense index for nothing.
        if old_vec.as_deref() == Some(row.vec.as_slice()) && old_dim == row.vec_dim {
            return Ok(true);
        }
        let had_vector = old_vec.is_some_and(|v| !v.is_empty());
        if let Some(old_dim) = old_dim.filter(|_| had_vector) {
            let _ = conn.execute(
                &format!(
                    "DELETE FROM {} WHERE rowid = ?1",
                    vec_table(old_dim as usize)
                ),
                params![rowid],
            );
        }
        if !row.vec.is_empty() {
            // #314: `row.vec` is the stored BLOB, so its `len()` is BYTES — `vec_width` gives the
            // float count the `vec0` table is named by. Using `len()` here created the stale
            // `chunks_vec_6144` and made every 1536-dim insert fail on a dimension mismatch.
            let width = vec_width(&row.vec);
            ensure_vec_table(&conn, width).map_err(|e| bad(&self.path, e))?;
            conn.execute(
                &format!(
                    "INSERT INTO {}(rowid, embedding) VALUES (?1, ?2)",
                    vec_table(width)
                ),
                params![rowid, &row.vec],
            )
            .map_err(|e| bad(&self.path, e))?;
        }
        Ok(true)
    }

    /// Replace one row's vector in place (the `set_vector` path), keeping the text and every other
    /// column untouched.
    ///
    /// Returns `Ok(false)` when there is no row with that id.
    ///
    /// # Errors
    /// Propagates a database failure.
    pub fn set_vector(
        &self,
        id: &str,
        vec: &[f32],
        model: &str,
        producer: &str,
    ) -> std::io::Result<bool> {
        with_write_retry(|| self.set_vector_once(id, vec, model, producer))
    }

    /// One attempt at [`Self::set_vector`], repeated by the retry loop on contention.
    fn set_vector_once(
        &self,
        id: &str,
        vec: &[f32],
        model: &str,
        producer: &str,
    ) -> std::io::Result<bool> {
        let conn = connect(&self.path, true).map_err(|e| bad(&self.path, e))?;
        let rowid: Option<i64> = conn
            .query_row("SELECT rowid FROM chunks WHERE id = ?1", params![id], |r| {
                r.get(0)
            })
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                other => Err(bad(&self.path, other)),
            })?;
        let Some(rowid) = rowid else { return Ok(false) };
        // The OLD width, read before the UPDATE overwrites the column — it names the `vec0` table the
        // stale entry lives in.
        let old_dim: Option<i64> = conn
            .query_row(
                "SELECT vec_dim FROM chunks WHERE rowid = ?1",
                params![rowid],
                |r| r.get(0),
            )
            .unwrap_or(None);
        conn.execute(
            "UPDATE chunks SET vec = ?2, vec_dim = ?3, model = ?4, producer = ?5 WHERE id = ?1",
            params![id, encode_vec(vec), vec.len() as i64, model, producer],
        )
        .map_err(|e| bad(&self.path, e))?;
        // The `vec0` row must move with the vector, or a later KNN would still rank the old one. Drop
        // the old entry at its own width first (the width is what names the table), then place the
        // new one — `vec0` rows carry the rowid as their key, so this is delete-then-insert, not an
        // update.
        if let Some(old_dim) = old_dim {
            let _ = conn.execute(
                &format!(
                    "DELETE FROM {} WHERE rowid = ?1",
                    vec_table(old_dim as usize)
                ),
                params![rowid],
            );
        }
        if !vec.is_empty() {
            ensure_vec_table(&conn, vec.len()).map_err(|e| bad(&self.path, e))?;
            conn.execute(
                &format!(
                    "INSERT INTO {}(rowid, embedding) VALUES (?1, ?2)",
                    vec_table(vec.len())
                ),
                params![rowid, encode_vec(vec)],
            )
            .map_err(|e| bad(&self.path, e))?;
        }
        Ok(true)
    }
}

/// Import an existing `chunks.jsonl` into the index: **idempotent** (an id already present is
/// skipped) and **resumable** (every row is its own committed transaction, so an interrupted run
/// keeps what it landed and a re-run continues past it).
///
/// The JSONL is left in place — the source of truth stays readable and a rollback to
/// `JACK_DYNMEM_STORE=jsonl` keeps working. A corrupt line is skipped exactly as the JSONL loader
/// skips it.
///
/// Returns `(imported, skipped)`, counted.
///
/// # Errors
/// Propagates a database failure or an unreadable `chunks.jsonl`.
pub fn migrate_from_jsonl(
    db: &Database,
    jsonl: impl AsRef<Path>,
) -> std::io::Result<(usize, usize)> {
    migrate_from_jsonl_reporting(db, jsonl, &mut |_| {})
}

/// How many lines pass between [`migrate_from_jsonl_reporting`]'s progress calls. Small enough that
/// a real store's figure moves every few seconds, large enough that the marker's
/// temp-file-and-rename is nowhere near the import's cost.
const PROGRESS_EVERY: usize = 32;

/// [`migrate_from_jsonl`], calling `on_progress` with the running `imported` count as it goes.
///
/// The caller renders the figure (the migration marker), so this stays a plain loop over an
/// owned callback and the importer keeps knowing nothing about the marker. Without it `imported`
/// was only ever written when the run ENDED — 0 for the whole of a 20-minute import, so an
/// operator watching vitals saw no progress at all while the run was alive (#271).
///
/// # Errors
/// Propagates a database failure or an unreadable `chunks.jsonl`.
pub fn migrate_from_jsonl_reporting(
    db: &Database,
    jsonl: impl AsRef<Path>,
    on_progress: &mut dyn FnMut(usize),
) -> std::io::Result<(usize, usize)> {
    use std::io::BufRead;

    let file = std::fs::File::open(jsonl.as_ref())?;
    let reader = std::io::BufReader::new(file);
    let mut imported = 0;
    let mut skipped = 0;
    for (index, line) in reader.lines().enumerate() {
        let Ok(line) = line else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(row) = row_from_json(trimmed) else {
            continue;
        };
        // A repeated id is a SUPERSEDE (#706): the loader's rule is last-wins, so the index must
        // take the later line rather than keep the earlier one. This matters during a migration,
        // where a line written mid-run is in the JSONL but may not be in the index yet. The whole
        // row moves, not only the vector — a superseded line can change its text — so the parity
        // probe ranks the same thing from both stores. `replace` doubles as the presence test, and
        // a `false` means the id never landed (a row removed mid-run) so this line inserts it.
        if db.replace(&row)? {
            skipped += 1;
        } else {
            db.insert(&row)?;
            imported += 1;
        }
        // Reported on LINES read, not rows imported: a resumed run skips everything it already
        // has and would otherwise never tick, and a line position that keeps moving is what tells a
        // slow run apart from a stalled one.
        if index % PROGRESS_EVERY == 0 {
            on_progress(imported);
        }
    }
    on_progress(imported);
    Ok((imported, skipped))
}

/// [`migrate_from_jsonl`]'s loop, over a caller's CONNECTION and committing every
/// [`REBUILD_BATCH_ROWS`] rows so the rebuild does not hold the write lock for the whole import
/// (#428), and with the `vec0` side table maintained — the rebuild DELETES every `vec0`
/// table before it calls this, so a loop that only wrote `chunks` rows would restore the text and
/// leave the dense index empty: an index that reports rows and ranks nothing (#861 review).
///
/// There is no `insert()` to lean on here — that opens its own connection and transaction — so the
/// side table is written by hand, per vector, with the width taken from the row's own dimension.
///
/// Returns `(imported, restored_vectors, skipped)`. `skipped` answers "already present", which a
/// rebuild only sees when the store repeats an id.
fn migrate_with(
    conn: &mut rusqlite::Connection,
    jsonl: &Path,
    rowids: &std::collections::HashMap<String, i64>,
) -> std::io::Result<(usize, usize, usize)> {
    use std::io::BufRead;

    let file = std::fs::File::open(jsonl)?;
    let reader = std::io::BufReader::new(file);
    let mut imported = 0;
    let mut restored = 0;
    let mut skipped = 0;
    // The highest rowid any surviving row still needs, so a row the index never had can be given a
    // rowid that cannot collide with a kept one later in the file.
    let mut next_free = rowids.values().copied().max().unwrap_or(0);
    // IMMEDIATE for the same reason `insert` takes it: each batch reads (the id lookups) and then
    // writes, and under WAL a DEFERRED one takes its write lock only at the upgrade, where a second
    // writer is answered SQLITE_BUSY at once instead of by the busy handler.
    let mut tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    let mut in_batch = 0usize;
    for line in reader.lines() {
        let Ok(line) = line else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(row) = row_from_json(trimmed) else {
            continue;
        };
        let present: Option<(i64, Option<i64>)> = tx
            .query_row(
                "SELECT rowid, vec_dim FROM chunks WHERE id = ?1",
                params![row.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                other => Err(std::io::Error::other(other.to_string())),
            })?;
        // A repeated id is a SUPERSEDE (#706, #271): last-wins, as the loader serves it. The
        // rebuild has to agree with that or a reindex would rank a store differently from the one
        // it was told to mirror. The whole row moves, and the `vec0` entry follows only when the
        // vector or its width actually changed — the old width's table has to lose the row before
        // the new one gains it, since a `vec0` key is the rowid.
        if let Some((rowid, old_dim)) = present {
            tx.execute(
                "UPDATE chunks SET session_id = ?2, producer = ?3, model = ?4, created_at = ?5, \
                 meta = ?6, text = ?7, vec = ?8, vec_dim = ?9 WHERE id = ?1",
                params![
                    row.id,
                    row.session_id,
                    row.producer,
                    row.model,
                    row.created_at,
                    row.meta,
                    row.text,
                    if row.vec.is_empty() {
                        None
                    } else {
                        Some(&row.vec)
                    },
                    row.vec_dim,
                ],
            )
            .map_err(|e| std::io::Error::other(e.to_string()))?;
            if let Some(old_dim) = old_dim {
                let _ = tx.execute(
                    &format!(
                        "DELETE FROM {} WHERE rowid = ?1",
                        vec_table(old_dim as usize)
                    ),
                    params![rowid],
                );
            }
            if let (false, Some(dim)) = (row.vec.is_empty(), row.vec_dim) {
                ensure_vec_table(&tx, dim as usize)
                    .map_err(|e| std::io::Error::other(e.to_string()))?;
                tx.execute(
                    &format!(
                        "INSERT INTO {}(rowid, embedding) VALUES (?1, ?2)",
                        vec_table(dim as usize)
                    ),
                    params![rowid, &row.vec],
                )
                .map_err(|e| std::io::Error::other(e.to_string()))?;
                restored += 1;
            }
            skipped += 1;
        } else {
            // #535: a row the index already had goes back under the rowid it had, so a session
            // holding a `ChunkText::Rowid` locator keeps reading its own memory and never
            // another's. A row the index did NOT have takes a rowid ABOVE every kept one: a plain
            // auto-assigned rowid would land on a kept rowid the loop has not reached yet — a jsonl
            // row appended after the switch sits BEFORE the rescued index-only rows in the file —
            // and the later kept insert would die on the UNIQUE constraint over `chunks.rowid`.
            let kept_rowid = rowids.get(&row.id).copied();
            let rowid = match kept_rowid {
                Some(rowid) => rowid,
                None => {
                    next_free += 1;
                    next_free
                }
            };
            tx.execute(
                "INSERT INTO chunks(rowid, id, session_id, producer, model, created_at, meta, \
                 text, vec, vec_dim) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    rowid,
                    row.id,
                    row.session_id,
                    row.producer,
                    row.model,
                    row.created_at,
                    row.meta,
                    row.text,
                    if row.vec.is_empty() {
                        None
                    } else {
                        Some(&row.vec)
                    },
                    row.vec_dim,
                ],
            )
            .map_err(|e| std::io::Error::other(e.to_string()))?;
            imported += 1;
            // #227: a sparse row has no vector, so it needs no `vec0` row either.
            if let (false, Some(dim)) = (row.vec.is_empty(), row.vec_dim) {
                ensure_vec_table(&tx, dim as usize)
                    .map_err(|e| std::io::Error::other(e.to_string()))?;
                tx.execute(
                    &format!(
                        "INSERT INTO {}(rowid, embedding) VALUES (?1, ?2)",
                        vec_table(dim as usize)
                    ),
                    params![rowid, &row.vec],
                )
                .map_err(|e| std::io::Error::other(e.to_string()))?;
                restored += 1;
            }
        }
        in_batch += 1;
        if in_batch >= REBUILD_BATCH_ROWS {
            // #428: commit this batch and open the next, so the write lock is released between
            // them for a live session's write to land.
            tx.commit()
                .map_err(|e| std::io::Error::other(e.to_string()))?;
            tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(|e| std::io::Error::other(e.to_string()))?;
            // A live writer that took the lock between the two batches has taken an auto-assigned
            // rowid — the very id `next_free` would hand a jsonl-only row next, which would fail
            // the explicit-rowid INSERT on `chunks.rowid`. Re-sync so the import stays above it;
            // inside this transaction the write lock is ours, so nothing else can move it again.
            let max_rowid: i64 = tx
                .query_row("SELECT COALESCE(MAX(rowid), 0) FROM chunks", [], |r| {
                    r.get(0)
                })
                .map_err(|e| std::io::Error::other(e.to_string()))?;
            next_free = next_free.max(max_rowid);
            in_batch = 0;
        }
    }
    tx.commit()
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok((imported, restored, skipped))
}

/// One index row as a `chunks.jsonl` line (#534) — the inverse of [`row_from_json`].
///
/// An index-only row (one read from a verified index whose flat store never got a line) is written
/// back into the store before a drift rebuild, so the rebuild imports it like any other row instead
/// of deleting it. `session_id` is a column in the index and a `meta.sessionId` in the line, so a
/// row carrying one is put back the way [`row_from_json`] lifts it out.
#[must_use]
pub fn row_to_json(row: &Row) -> String {
    let mut meta: serde_json::Value = row
        .meta
        .as_deref()
        .and_then(|m| serde_json::from_str(m).ok())
        .unwrap_or(serde_json::Value::Null);
    if let Some(session) = row.session_id.as_deref() {
        if !meta.is_object() {
            meta = serde_json::json!({});
        }
        if let Some(obj) = meta.as_object_mut() {
            obj.entry("sessionId")
                .or_insert_with(|| serde_json::Value::String(session.to_string()));
        }
    }
    serde_json::json!({
        "id": row.id,
        "text": row.text,
        "vec": decode_vec(&row.vec),
        "model": row.model,
        "producer": row.producer,
        "meta": meta,
    })
    .to_string()
}

/// One `chunks.jsonl` line as a [`Row`] — the import's parse, matching the JSONL loader's shape and
/// its leniency (anything unparsable is `None`).
#[must_use]
pub fn row_from_json(line: &str) -> Option<Row> {
    /// The on-disk JSONL row, borrowed.
    #[derive(serde::Deserialize)]
    struct JsonRow<'a> {
        id: std::borrow::Cow<'a, str>,
        #[serde(default, borrow)]
        text: std::borrow::Cow<'a, str>,
        #[serde(default)]
        vec: Vec<f32>,
        #[serde(default)]
        model: Option<&'a str>,
        #[serde(default)]
        producer: Option<&'a str>,
        #[serde(default)]
        meta: Option<serde_json::Value>,
    }

    let row: JsonRow = serde_json::from_str(line).ok()?;
    // The scope column is lifted out of `meta` so the session filter is an index lookup rather than
    // a JSON parse per candidate (the one shape `Scope::permits` reads on every query).
    let session_id = row
        .meta
        .as_ref()
        .and_then(|m| m.get("sessionId"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    Some(Row {
        id: row.id.into_owned(),
        session_id,
        producer: row.producer.map(str::to_string),
        model: row.model.map(crate::embed::canonical_namespace),
        created_at: now_secs(),
        meta: row.meta.map(|m| m.to_string()),
        text: row.text.into_owned(),
        vec_dim: (!row.vec.is_empty()).then_some(row.vec.len() as i64),
        vec: encode_vec(&row.vec),
        // `_` so the borrow of `line` is not held past the move.
        // (nothing else borrows)
    })
}

/// Unix seconds — the `created_at` of a row and of the last reindex.
fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// `query_text` as an FTS5 MATCH expression: each word quoted (so a `:`/`-`/`*` in user text is
/// literal rather than an operator) and OR-ed, which is the nearest FTS5 spelling of the resident
/// `[a-z0-9_]+` tokenizer's "any term" semantics.
#[must_use]
pub fn fts_query(query_text: &str) -> String {
    let terms: Vec<String> = crate::hybrid::tokenize(query_text)
        .into_iter()
        .map(|t| format!("\"{}\"", t.replace('"', "")))
        .collect();
    if terms.is_empty() {
        return "\"\"".to_string();
    }
    terms.join(" OR ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("jack-dynmem-sql-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn db(name: &str) -> Database {
        match open(tmpdir(name)) {
            Open::Ok(db) => db,
            Open::FellBack(notice) => panic!("{notice}"),
        }
    }

    fn row(id: &str, text: &str, session: Option<&str>) -> Row {
        Row {
            id: id.to_string(),
            session_id: session.map(str::to_string),
            producer: Some("test".to_string()),
            model: Some("test-model".to_string()),
            created_at: now_secs(),
            meta: session.map(|s| format!(r#"{{"sessionId":"{s}"}}"#)),
            text: text.to_string(),
            vec: encode_vec(&[1.0, 0.0]),
            vec_dim: Some(2),
        }
    }

    /// #252 flipped the default: sqlite unless the operator names jsonl, and a TYPO is still not a
    /// silent move (it lands on the default, which fails open to the JSONL store by itself).
    #[test]
    fn from_config_defaults_to_sqlite_and_only_jsonl_or_flat_opts_out() {
        assert_eq!(Backend::from_config(Some("jsonl")), Backend::Jsonl);
        assert_eq!(Backend::from_config(Some(" JSONL ")), Backend::Jsonl);
        assert_eq!(Backend::from_config(Some("flat")), Backend::Jsonl);
        // Absent, empty or misspelt all mean the default, which is now the index.
        assert_eq!(Backend::from_config(None), Backend::Sqlite);
        assert_eq!(Backend::from_config(Some("")), Backend::Sqlite);
        assert_eq!(Backend::from_config(Some("sqlite3")), Backend::Sqlite);
        assert_eq!(Backend::from_config(Some("sqlight")), Backend::Sqlite);
        assert_eq!(Backend::default(), Backend::Sqlite);
    }

    /// The vector BLOB is the one encoding a round trip preserves exactly — which is the whole reason
    /// it is a BLOB and not a JSON float list.
    #[test]
    fn a_vector_survives_the_blob_round_trip_exactly() {
        let v = [0.0f32, 1.0, -1.0, 0.1, f32::MIN, f32::MAX];
        assert_eq!(decode_vec(&encode_vec(&v)), v.to_vec());
        // A byte length that is not a whole f32 is refused as a whole, never truncated.
        assert!(decode_vec(&[0, 0, 0, 0, 0]).is_empty());
        assert!(decode_vec(&[]).is_empty());
    }

    #[test]
    fn open_creates_the_file_and_records_its_schema_version() {
        let dir = tmpdir("open");
        let db = match open(&dir) {
            Open::Ok(db) => db,
            Open::FellBack(n) => panic!("{n}"),
        };
        assert!(db.path().exists());
        assert!(db.is_empty().unwrap());
        let conn = connect(db.path(), false).unwrap();
        let v: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, SCHEMA_VERSION);
    }

    /// A file written by a NEWER build is refused rather than half-read, and the refusal is a
    /// fall-back — never an error that would stop the session.
    #[test]
    fn a_newer_schema_falls_back_instead_of_opening() {
        let dir = tmpdir("newer");
        std::fs::create_dir_all(&dir).unwrap();
        let path = index_path(&dir);
        {
            let conn = connect(&path, true).unwrap();
            conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
                .unwrap();
        }
        match open(&dir) {
            Open::FellBack(notice) => assert!(notice.contains("newer"), "{notice}"),
            Open::Ok(_) => panic!("a newer schema must not open"),
        }
    }

    /// A corrupt file is the same shape of failure as a newer one: fall back, say so, keep the
    /// session alive.
    #[test]
    fn a_corrupt_index_falls_back() {
        let dir = tmpdir("corrupt");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(index_path(&dir), b"this is not a database at all").unwrap();
        match open(&dir) {
            Open::FellBack(notice) => assert!(notice.contains("unusable"), "{notice}"),
            Open::Ok(_) => panic!("a corrupt index must not open"),
        }
    }

    #[test]
    fn an_inserted_row_reads_back_with_its_columns_and_a_stable_rowid() {
        let db = db("insert");
        let rowid = db
            .insert(&row("a", "the convention is tabs", Some("s1")))
            .unwrap();
        assert_eq!(db.len().unwrap(), 1);
        assert_eq!(
            db.text(rowid).unwrap().as_deref(),
            Some("the convention is tabs")
        );
        assert!(db.contains("a").unwrap());
        let rows = db.rows().unwrap();
        assert_eq!(rows[0].1.session_id.as_deref(), Some("s1"));
        assert_eq!(decode_vec(&rows[0].1.vec), vec![1.0, 0.0]);
    }

    /// Re-inserting an id is a no-op that answers the EXISTING rowid, so a migration can be re-run
    /// without duplicating and a writer can stay unconditional.
    #[test]
    fn a_repeated_id_is_a_no_op_returning_the_existing_rowid() {
        let db = db("dedupe");
        let first = db.insert(&row("a", "one", None)).unwrap();
        let again = db.insert(&row("a", "two", None)).unwrap();
        assert_eq!(first, again);
        assert_eq!(db.len().unwrap(), 1);
        assert_eq!(db.text(first).unwrap().as_deref(), Some("one"));
    }

    #[test]
    fn a_missing_row_reads_as_none_and_deletes_as_false() {
        let db = db("missing");
        assert_eq!(db.text(999).unwrap(), None);
        assert!(!db.delete("nope").unwrap());
    }

    /// #861: FTS and the vector table must FOLLOW a delete — the `chunks_ad` trigger removes the
    /// index entry, and the `vec0` row is removed beside it. A stale entry would recall a row that is
    /// gone.
    #[test]
    fn fts_and_vec_stay_in_sync_after_a_delete() {
        let db = db("delete-sync");
        db.insert_chunk("a", "apple pie recipe", &[1.0, 0.0], Some("m"), None, None)
            .unwrap();
        assert_eq!(
            db.fts("apple", 10).unwrap().len(),
            1,
            "fts should match before"
        );
        assert_eq!(
            db.knn(&[1.0, 0.0], Some("m"), 10).unwrap().len(),
            1,
            "knn before"
        );

        assert!(db.delete("a").unwrap());
        assert_eq!(db.len().unwrap(), 0);
        assert!(
            db.fts("apple", 10).unwrap().is_empty(),
            "fts must be empty after"
        );
        assert!(
            db.knn(&[1.0, 0.0], Some("m"), 10).unwrap().is_empty(),
            "knn must be empty after"
        );
    }

    /// The `chunks_au` trigger re-indexes the new text on an UPDATE — `set_vector` must not leave the
    /// old text matchable.
    #[test]
    fn an_update_reindexes_the_text_and_replaces_the_vector() {
        let db = db("update-sync");
        db.insert_chunk("a", "apple pie", &[1.0, 0.0], Some("m"), None, None)
            .unwrap();
        assert!(db.set_vector("a", &[0.0, 1.0], "m", "test").unwrap());
        assert!(!db.set_vector("absent", &[1.0, 0.0], "m", "test").unwrap());

        let hits = db.knn(&[0.0, 1.0], Some("m"), 5).unwrap();
        assert_eq!(hits.len(), 1, "the new vector must be the one indexed");
        assert_eq!(decode_vec(&db.rows().unwrap()[0].1.vec), vec![0.0, 1.0]);
        // Re-writing changed no text, so the same term still matches exactly once.
        assert_eq!(db.fts("apple", 5).unwrap().len(), 1);
    }

    /// The namespace filter is applied in SQL, so a foreign model's vector is never in the KNN
    /// result even when it is nearer (#227).
    #[test]
    fn knn_filters_by_namespace_in_the_query() {
        let db = db("knn-ns");
        db.insert_chunk("mine", "x", &[1.0, 0.0], Some("m"), None, None)
            .unwrap();
        db.insert_chunk("other", "y", &[1.2, 0.0], Some("other"), None, None)
            .unwrap();
        let hits = db.knn(&[1.0, 0.0], Some("m"), 10).unwrap();
        assert_eq!(hits.len(), 1);
        // `None` is the wildcard case: no namespace at all.
        assert!(db.knn(&[1.0, 0.0], None, 10).unwrap().is_empty());
    }

    /// A width with no table yet is an empty result, not an error — the store simply holds no vector
    /// at that dimension.
    #[test]
    fn knn_on_an_unseen_width_is_empty() {
        let db = db("knn-width");
        assert!(db.knn(&[1.0, 0.0, 0.0], Some("m"), 5).unwrap().is_empty());
        assert!(db.knn(&[], Some("m"), 5).unwrap().is_empty());
    }

    /// Drop a row's `vec0` entry behind the store's back — the state a crash between a row's two
    /// writes leaves, which is what `ensure_indexed` exists to repair (#289).
    fn unindex(db: &Database, id: &str) {
        let conn = connect(db.path(), true).unwrap();
        let (rowid, dim): (i64, Option<i64>) = conn
            .query_row(
                "SELECT rowid, vec_dim FROM chunks WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        conn.execute(
            &format!(
                "DELETE FROM {} WHERE rowid = ?1",
                vec_table(dim.unwrap() as usize)
            ),
            params![rowid],
        )
        .unwrap();
    }

    /// The lag a crash leaves is repaired from the rows already held: only the MISSING ids are
    /// inserted, the entry that was there is not duplicated, and a second run is a no-op.
    #[test]
    fn ensure_indexed_restores_only_the_missing_ids() {
        let db = db("catch-up");
        db.insert_chunk("stale", "apple", &[1.0, 0.0], Some("m"), None, None)
            .unwrap();
        db.insert_chunk("level", "pear", &[0.0, 1.0], Some("m"), None, None)
            .unwrap();
        unindex(&db, "stale");
        let level_rowid = db
            .rows()
            .unwrap()
            .into_iter()
            .find(|(_, r)| r.id == "level")
            .unwrap()
            .0;
        assert_eq!(db.dense_len().unwrap(), 1, "one entry is behind the store");
        assert_eq!(db.dense_ids().unwrap(), HashSet::from([level_rowid]));

        assert_eq!(db.ensure_indexed().unwrap(), 1, "exactly the missing one");
        assert_eq!(db.dense_len().unwrap(), 2);
        assert_eq!(db.dense_ids().unwrap().len(), 2);
        // The restored row is rankable again, and the one that was already there kept its entry.
        assert_eq!(db.knn(&[1.0, 0.0], Some("m"), 5).unwrap()[0].0, 1);
        assert_eq!(
            db.ensure_indexed().unwrap(),
            0,
            "a level index has nothing to add"
        );
        assert_eq!(db.dense_len().unwrap(), 2);
    }

    /// A sparse row has no vector to place, so it can never be indexed — the catch-up must not
    /// invent an entry for one, and an empty index is the healthy "already level" answer.
    #[test]
    fn ensure_indexed_leaves_sparse_rows_alone() {
        let db = db("catch-up-sparse");
        db.insert_chunk("with", "apple", &[1.0, 0.0], Some("m"), None, None)
            .unwrap();
        db.insert_chunk("without", "pear", &[], None, None, None)
            .unwrap();
        assert_eq!(db.dense_len().unwrap(), 1);
        assert_eq!(db.ensure_indexed().unwrap(), 0);
        assert_eq!(db.dense_len().unwrap(), 1);
    }

    #[test]
    fn fts_query_quotes_terms_and_or_joins_them() {
        assert_eq!(fts_query("Apple pie"), "\"apple\" OR \"pie\"");
        // Punctuation is literal, not an operator, and a bare quote cannot open a string.
        assert_eq!(fts_query("a:b \"c"), "\"a\" OR \"b\" OR \"c\"");
        assert!(fts("blank"));
        fn fts(text: &str) -> bool {
            !super::fts_query(text).is_empty()
        }
    }

    /// A blank query is an empty result rather than an FTS5 syntax error.
    #[test]
    fn a_blank_fts_query_is_empty() {
        let db = db("fts-blank");
        db.insert_chunk("a", "apple", &[1.0, 0.0], Some("m"), None, None)
            .unwrap();
        assert!(db.fts("   ", 5).unwrap().is_empty());
    }

    /// Two connections writing at once — what WAL plus `busy_timeout` exist for. Neither writer may
    /// fail, and every row must land.
    #[test]
    fn concurrent_writers_on_separate_connections_all_land() {
        let db = db("concurrent");
        let path = db.path().to_path_buf();
        let writers: Vec<_> = (0..4)
            .map(|w| {
                let path = path.clone();
                std::thread::spawn(move || {
                    let db = Database { path };
                    for i in 0..10 {
                        let id = format!("w{w}-{i}");
                        db.insert(&row(&id, "concurrent row", None)).unwrap();
                    }
                })
            })
            .collect();
        for w in writers {
            w.join().unwrap();
        }
        assert_eq!(db.len().unwrap(), 40);
    }

    /// #491 REPRODUCTION: a write that outlives the 5 s `busy_timeout` must not fail the turn.
    ///
    /// One connection holds the SQLite write lock (an `IMMEDIATE` transaction left open) for 6 s —
    /// the shape of a rebuild, a reindex or a migration running beside a live session. A second
    /// connection then calls the store's ordinary write path, `Database::insert`. On unmodified main
    /// the 5 s busy budget expires first and this fails with "database is locked"; the fix makes it
    /// wait out the live holder and land.
    #[test]
    fn a_write_survives_a_lock_held_past_the_busy_timeout() {
        use std::sync::mpsc;
        let db = db("busy-lock-6s");
        let path = db.path().to_path_buf();

        // The holder: a raw connection on the same file takes the write lock and keeps it for 6 s.
        // A channel tells the test when the lock is actually held, so there is no sleep race.
        let (held_tx, held_rx) = mpsc::channel();
        let holder_path = path.clone();
        let holder = std::thread::spawn(move || {
            let conn = Connection::open(&holder_path).unwrap();
            conn.execute_batch("BEGIN IMMEDIATE").unwrap();
            conn.execute(
                "INSERT INTO chunks(id, text, created_at) VALUES ('holder','holder',0)",
                [],
            )
            .unwrap();
            held_tx.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_secs(6));
            conn.execute_batch("COMMIT").unwrap();
        });

        held_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("holder took the write lock");

        // The contested write: the store's own path, a second connection, exactly what a session
        // calls while a rebuild/migration holds the file.
        let started = std::time::Instant::now();
        let res = db.insert(&row("contended", "written during a held lock", None));
        let waited = started.elapsed();

        holder.join().unwrap();
        assert!(
            res.is_ok(),
            "a write must wait out a live lock holder, not fail it (waited {waited:?}): {:?}",
            res.err()
        );
        assert_eq!(
            res.unwrap(),
            db.insert(&row("contended", "written during a held lock", None))
                .unwrap(),
            "the contended write landed and a repeat is idempotent"
        );
        assert!(db.contains("contended").unwrap());
    }

    /// #491 REPRODUCTION (open path): `open()` must wait out a live lock holder rather than
    /// falling back to the JSONL store.
    ///
    /// The schema statements in `prepare()` — `execute_batch(SCHEMA)` and the `user_version`
    /// pragma update — are writes, so a foreign process holding the SQLite write lock past the 5 s
    /// `busy_timeout` made `open()` answer `Open::FellBack` after 5 s: the same "a budget stops the
    /// job" defect, on the open path. With the retry in `prepare()` it waits out the holder and
    /// returns `Open::Ok`.
    #[test]
    fn open_survives_a_lock_held_past_the_busy_timeout() {
        use std::sync::mpsc;
        let dir = tmpdir("open-busy-lock-6s");
        std::fs::create_dir_all(&dir).unwrap();
        // Build the index once so the file, WAL mode and schema exist before the lock is taken.
        let path = index_path(&dir);
        match open(&dir) {
            Open::Ok(_) => {}
            Open::FellBack(n) => panic!("{n}"),
        }

        // A raw connection on the same file holds the write lock for 6 s.
        let (held_tx, held_rx) = mpsc::channel();
        let holder_path = path.clone();
        let holder = std::thread::spawn(move || {
            let conn = Connection::open(&holder_path).unwrap();
            conn.execute_batch("BEGIN IMMEDIATE").unwrap();
            conn.execute(
                "INSERT INTO chunks(id, text, created_at) VALUES ('holder','holder',0)",
                [],
            )
            .unwrap();
            held_tx.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_secs(6));
            conn.execute_batch("COMMIT").unwrap();
        });

        held_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("holder took the write lock");

        let started = std::time::Instant::now();
        let opened = open(&dir);
        let waited = started.elapsed();

        holder.join().unwrap();
        match opened {
            Open::Ok(_) => {}
            Open::FellBack(notice) => panic!(
                "open() must wait out a live lock holder, not fall back (waited {waited:?}): {notice}"
            ),
        }
        // The index the open returns is usable — the holder's row and the schema are both there.
        match open(&dir) {
            Open::Ok(db) => assert!(db.contains("holder").unwrap()),
            Open::FellBack(n) => panic!("{n}"),
        }
    }

    /// A `SQLITE_BUSY` contention error the retry layer can classify, wrapped like a real one.
    fn busy_err() -> std::io::Error {
        bad(
            Path::new("test-index.sqlite"),
            rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error {
                    code: rusqlite::ErrorCode::DatabaseBusy,
                    extended_code: 5,
                },
                Some("database is locked".into()),
            ),
        )
    }

    /// A `SQLITE_LOCKED` error: the same-connection / shared-cache table lock, code 6.
    fn locked_err() -> std::io::Error {
        bad(
            Path::new("test-index.sqlite"),
            rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error {
                    code: rusqlite::ErrorCode::DatabaseLocked,
                    extended_code: 6,
                },
                Some("database table is locked".into()),
            ),
        )
    }

    /// #491: only `SQLITE_BUSY` is a lock another PROCESS will release by exiting. `SQLITE_LOCKED`
    /// (code 6) is the same-connection / shared-cache table lock — the busy handler is not invoked
    /// for it and another process exiting does not clear it, so it is returned at once.
    #[test]
    fn a_locked_error_is_returned_at_once_and_never_retried() {
        let mut calls = 0;
        let err = with_write_retry(|| -> std::io::Result<()> {
            calls += 1;
            Err(locked_err())
        })
        .expect_err("a SQLITE_LOCKED answer is returned, not waited out");
        assert_eq!(calls, 1, "SQLITE_LOCKED (code 6) must not be retried");
        assert!(err.to_string().contains("locked"), "{err}");
    }

    /// #491: a `SQLITE_BUSY` answer IS retried, and the retry succeeds once the lock is free.
    #[test]
    fn a_busy_error_is_retried_until_the_write_lands() {
        let mut calls = 0;
        let value = with_write_retry(|| {
            calls += 1;
            if calls < 3 {
                Err(busy_err())
            } else {
                Ok(42u32)
            }
        })
        .expect("SQLITE_BUSY is waited out until the holder lets go");
        assert_eq!(value, 42);
        assert!(
            calls > 1,
            "DatabaseBusy must be retried, saw {calls} call(s)"
        );
    }

    /// #491: a wait longer than the log interval emits the waiting diagnostic on the dynmem sink,
    /// naming the lock, the elapsed seconds and that the holder is unknown (SQLite does not expose
    /// the write-lock holder's pid).
    #[test]
    fn a_long_wait_emits_a_debug_line_once_per_interval() {
        let dir = tmpdir("wait-log");
        std::fs::create_dir_all(&dir).unwrap();
        let sink = dir.join("debug.log");
        let mut calls = 0;
        let value =
            with_write_retry_every(std::time::Duration::from_millis(5), Some(&sink), || {
                calls += 1;
                if calls < 3 {
                    Err(busy_err())
                } else {
                    Ok(7u32)
                }
            })
            .expect("the busy write lands");
        assert_eq!(value, 7);
        let body = std::fs::read_to_string(&sink).expect("the waiting line was written");
        assert!(
            body.contains("[store] waiting on the dynmem write lock ("),
            "the waiting diagnostic must name the lock and the elapsed seconds: {body:?}"
        );
        assert!(body.contains("holder=unknown"), "{body:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The public wrapper's interval is the 30 s the supervisor asked for, and the line shape is
    /// the exact one documented for it.
    #[test]
    fn the_wait_line_shape_and_interval_are_pinned() {
        assert_eq!(WRITE_WAIT_LOG_INTERVAL, std::time::Duration::from_secs(30));
        assert_eq!(
            write_wait_line(30),
            "[store] waiting on the dynmem write lock (30s, holder=unknown)"
        );
    }

    /// The migration is idempotent AND resumable: a second run imports nothing and skips every row,
    /// which is what makes an interrupted run safe to repeat.
    #[test]
    fn migrating_the_same_jsonl_twice_imports_nothing_the_second_time() {
        let dir = tmpdir("migrate-twice");
        std::fs::create_dir_all(&dir).unwrap();
        let jsonl = dir.join("chunks.jsonl");
        std::fs::write(
            &jsonl,
            "{\"id\":\"a\",\"text\":\"one\",\"vec\":[1.0,0.0],\"model\":\"m\"}\n\
             {\"id\":\"b\",\"text\":\"two\",\"vec\":[0.0,1.0],\"model\":\"m\"}\n",
        )
        .unwrap();
        let db = match open(&dir) {
            Open::Ok(db) => db,
            Open::FellBack(n) => panic!("{n}"),
        };

        assert_eq!(migrate_from_jsonl(&db, &jsonl).unwrap(), (2, 0));
        assert_eq!(db.len().unwrap(), 2);
        assert_eq!(migrate_from_jsonl(&db, &jsonl).unwrap(), (0, 2));
        assert_eq!(db.len().unwrap(), 2, "the second run must add nothing");
        // The JSONL itself is left in place, so a rollback to the JSONL backend still works.
        assert!(jsonl.exists());
    }

    /// The progress callback sees the figure move BEFORE the import is over (#271): a run that
    /// only reported at the end showed `0` for the whole of a 20-minute import. It reports on
    /// lines read, so a resumed run — which imports nothing while it skips what it already has —
    /// still ticks.
    #[test]
    fn the_migration_reports_its_progress_before_it_ends() {
        let dir = tmpdir("migrate-progress");
        std::fs::create_dir_all(&dir).unwrap();
        let jsonl = dir.join("chunks.jsonl");
        let rows = PROGRESS_EVERY * 2 + 1;
        let mut text = String::new();
        for n in 0..rows {
            text.push_str(&format!(
                "{{\"id\":\"id-{n}\",\"text\":\"t\",\"vec\":[]}}\n"
            ));
        }
        std::fs::write(&jsonl, text).unwrap();
        let db = match open(&dir) {
            Open::Ok(db) => db,
            Open::FellBack(n) => panic!("{n}"),
        };

        let mut ticks: Vec<usize> = Vec::new();
        let (imported, skipped) =
            migrate_from_jsonl_reporting(&db, &jsonl, &mut |i| ticks.push(i)).unwrap();
        assert_eq!((imported, skipped), (rows, 0));
        assert!(
            ticks.len() >= 3,
            "it must tick as it goes, not once: {ticks:?}"
        );
        assert_eq!(
            ticks.first(),
            Some(&1),
            "the first tick follows the first row"
        );
        assert!(
            ticks.iter().any(|&t| t > 0 && t < rows),
            "a mid-run tick carries a partial figure, not 0 and not the total: {ticks:?}"
        );
        assert_eq!(
            ticks.last(),
            Some(&rows),
            "the last tick is the final count"
        );
    }

    /// A resumed run skips everything it already has, so `imported` never moves — the tick still
    /// has to fire, or a resumed run looks exactly like a hung one.
    #[test]
    fn a_resumed_migration_still_ticks_while_it_skips() {
        let dir = tmpdir("migrate-progress-resume");
        std::fs::create_dir_all(&dir).unwrap();
        let jsonl = dir.join("chunks.jsonl");
        let mut text = String::new();
        for n in 0..PROGRESS_EVERY * 2 {
            text.push_str(&format!(
                "{{\"id\":\"id-{n}\",\"text\":\"t\",\"vec\":[]}}\n"
            ));
        }
        std::fs::write(&jsonl, text).unwrap();
        let db = match open(&dir) {
            Open::Ok(db) => db,
            Open::FellBack(n) => panic!("{n}"),
        };
        migrate_from_jsonl(&db, &jsonl).unwrap();

        let mut ticks = 0;
        let (imported, skipped) =
            migrate_from_jsonl_reporting(&db, &jsonl, &mut |_| ticks += 1).unwrap();
        assert_eq!(imported, 0);
        assert_eq!(skipped, PROGRESS_EVERY * 2);
        assert!(
            ticks >= 2,
            "a skipping run still reports it is alive: {ticks}"
        );
    }

    /// A corrupt line is skipped rather than aborting the import — the same leniency the JSONL loader
    /// shows.
    #[test]
    fn a_corrupt_jsonl_line_is_skipped_by_the_migration() {
        let dir = tmpdir("migrate-corrupt");
        std::fs::create_dir_all(&dir).unwrap();
        let jsonl = dir.join("chunks.jsonl");
        std::fs::write(
            &jsonl,
            "not json\n{\"id\":\"a\",\"text\":\"one\",\"vec\":[]}\n{}\n",
        )
        .unwrap();
        let db = match open(&dir) {
            Open::Ok(db) => db,
            Open::FellBack(n) => panic!("{n}"),
        };
        assert_eq!(migrate_from_jsonl(&db, &jsonl).unwrap(), (1, 0));
        assert_eq!(db.len().unwrap(), 1);
    }

    /// The import lifts `sessionId` out of `meta` into its own column, because that is the column the
    /// scope filter indexes.
    #[test]
    fn the_migration_lifts_the_session_id_into_its_own_column() {
        let dir = tmpdir("migrate-session");
        std::fs::create_dir_all(&dir).unwrap();
        let jsonl = dir.join("chunks.jsonl");
        std::fs::write(
            &jsonl,
            "{\"id\":\"a\",\"text\":\"one\",\"vec\":[],\"meta\":{\"sessionId\":\"s9\"}}\n",
        )
        .unwrap();
        let db = match open(&dir) {
            Open::Ok(db) => db,
            Open::FellBack(n) => panic!("{n}"),
        };
        migrate_from_jsonl(&db, &jsonl).unwrap();
        assert_eq!(db.rows().unwrap()[0].1.session_id.as_deref(), Some("s9"));
    }

    /// A rebuild starts from an empty index: rows the index held but the store never did are gone
    /// afterwards, because the store is the source of truth and the index is derived from it.
    #[test]
    fn a_reindex_drops_rows_the_store_does_not_have() {
        let dir = tmpdir("reindex-drops");
        std::fs::create_dir_all(&dir).unwrap();
        let jsonl = dir.join("chunks.jsonl");
        std::fs::write(&jsonl, "{\"id\":\"keep\",\"text\":\"one\",\"vec\":[]}\n").unwrap();
        let db = match open(&dir) {
            Open::Ok(db) => db,
            Open::FellBack(n) => panic!("{n}"),
        };
        db.insert(&row("gone", "two", None)).unwrap();
        reindex_from_jsonl(&dir, &jsonl).unwrap();
        let ids: Vec<String> = db.rows().unwrap().into_iter().map(|(_, r)| r.id).collect();
        assert_eq!(ids, vec!["keep".to_string()]);
    }

    /// A rebuild applies last-wins too (#271): the id set it produces must be the one the parity
    /// gate and the loader agree on, so a rewritten line's second record replaces the first
    /// rather than being skipped as "already present".
    #[test]
    fn a_reindex_supersedes_a_rewritten_line_instead_of_skipping_it() {
        let dir = tmpdir("reindex-supersede");
        std::fs::create_dir_all(&dir).unwrap();
        let jsonl = dir.join("chunks.jsonl");
        std::fs::write(
            &jsonl,
            "{\"id\":\"a\",\"text\":\"first\",\"vec\":[]}\n\
             {\"id\":\"a\",\"text\":\"rewritten\",\"vec\":[]}\n",
        )
        .unwrap();
        let db = match open(&dir) {
            Open::Ok(db) => db,
            Open::FellBack(n) => panic!("{n}"),
        };
        let report = reindex_from_jsonl(&dir, &jsonl).unwrap();
        let rows = db.rows().unwrap();
        assert_eq!(rows.len(), 1, "one row per id, not one per line");
        assert_eq!(rows[0].1.text, "rewritten", "the later line wins");
        assert_eq!(report.imported, 1, "the id landed once");
    }

    /// Every `vec0` table the old index had is dropped, so a rebuild cannot inherit a stale width.
    #[test]
    fn a_reindex_drops_the_stale_vector_tables_and_reports_them() {
        let dir = tmpdir("reindex-vec");
        std::fs::create_dir_all(&dir).unwrap();
        let jsonl = dir.join("chunks.jsonl");
        std::fs::write(&jsonl, "{\"id\":\"a\",\"text\":\"one\",\"vec\":[]}\n").unwrap();
        let db = match open(&dir) {
            Open::Ok(db) => db,
            Open::FellBack(n) => panic!("{n}"),
        };
        let mut with_vec = row("a", "one", None);
        with_vec.vec = encode_vec(&[1.0, 0.0, 0.0]);
        with_vec.vec_dim = Some(3);
        db.insert(&with_vec).unwrap();
        let report = reindex_from_jsonl(&dir, &jsonl).unwrap();
        assert_eq!(report.dropped_vec_tables, 1, "the width the old index used");
    }

    /// The marker is what the vitals row reports, so a rebuild has to write it and a fresh index
    /// has to have no marker at all.
    #[test]
    fn only_a_rebuild_writes_the_last_reindex_marker() {
        let dir = tmpdir("reindex-marker");
        std::fs::create_dir_all(&dir).unwrap();
        let jsonl = dir.join("chunks.jsonl");
        std::fs::write(&jsonl, "{\"id\":\"a\",\"text\":\"one\",\"vec\":[]}\n").unwrap();
        let db = match open(&dir) {
            Open::Ok(db) => db,
            Open::FellBack(n) => panic!("{n}"),
        };
        assert_eq!(db.last_reindex().unwrap(), None);
        reindex_from_jsonl(&dir, &jsonl).unwrap();
        assert!(db.last_reindex().unwrap().is_some());
    }

    /// Reindexing with no flat store would silently empty a working index, so it is an error — and
    /// the index must survive it.
    #[test]
    fn a_missing_flat_store_is_an_error_and_leaves_the_index_alone() {
        let dir = tmpdir("reindex-missing");
        std::fs::create_dir_all(&dir).unwrap();
        let db = match open(&dir) {
            Open::Ok(db) => db,
            Open::FellBack(n) => panic!("{n}"),
        };
        db.insert(&row("a", "one", None)).unwrap();
        let err = reindex_from_jsonl(&dir, dir.join("chunks.jsonl")).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
        assert_eq!(db.len().unwrap(), 1);
    }

    /// (1) A rebuild restores the VECTORS, not just the rows: KNN finds the same hits after it as
    /// before. The regression this pins — the import writing `chunks` and not `vec0` — left the index
    /// full of text, empty of vectors, and ranking nothing.
    #[test]
    fn a_rebuild_keeps_the_hits_knn_finds() {
        let dir = tmpdir("reindex-knn");
        std::fs::create_dir_all(&dir).unwrap();
        let jsonl = dir.join("chunks.jsonl");
        let mut dense = row("a", "one", None);
        dense.vec = encode_vec(&[1.0, 0.0, 0.0]);
        dense.vec_dim = Some(3);
        std::fs::write(
            &jsonl,
            format!(
                "{{\"id\":\"a\",\"text\":\"one\",\"model\":\"test-model\",\"vec\":{:?}}}\n",
                vec![1.0f32, 0.0, 0.0]
            ),
        )
        .unwrap();
        let db = match open(&dir) {
            Open::Ok(db) => db,
            Open::FellBack(n) => panic!("{n}"),
        };
        db.insert(&dense).unwrap();
        let before = db.knn(&[1.0f32, 0.0, 0.0], Some("test-model"), 5).unwrap();
        assert_eq!(before.len(), 1, "precondition: the vector is rankable");
        let report = reindex_from_jsonl(&dir, &jsonl).unwrap();
        let after = db.knn(&[1.0f32, 0.0, 0.0], Some("test-model"), 5).unwrap();
        assert_eq!(after, before, "the same hits survive the rebuild");
        assert_eq!(report.restored_vectors, 1, "and it says so");
    }

    /// (3) A corrupt index is one of the cases a rebuild exists for, so it must rebuild rather than
    /// answer "file is not a database" — and the unreadable file is moved aside, not deleted.
    #[test]
    fn a_corrupt_index_is_moved_aside_and_rebuilt() {
        let dir = tmpdir("reindex-corrupt");
        std::fs::create_dir_all(&dir).unwrap();
        let jsonl = dir.join("chunks.jsonl");
        std::fs::write(&jsonl, "{\"id\":\"a\",\"text\":\"one\",\"vec\":[]}\n").unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let _ = match open(&dir) {
            Open::Ok(db) => db,
            Open::FellBack(n) => panic!("{n}"),
        };
        std::fs::write(index_path(&dir), b"this is not a database at all").unwrap();
        let report = reindex_from_jsonl(&dir, &jsonl).unwrap();
        assert_eq!(
            report.imported, 1,
            "the store was read despite the corrupt index"
        );
        let aside = report.quarantined.expect("the corrupt file is reported");
        assert!(
            aside.is_file(),
            "moved aside and KEPT at {}",
            aside.display()
        );
        assert_eq!(
            std::fs::read(&aside).unwrap(),
            b"this is not a database at all",
            "the bytes are the evidence, so they are preserved"
        );
        let db = match open(&dir) {
            Open::Ok(db) => db,
            Open::FellBack(n) => panic!("{n}"),
        };
        assert_eq!(db.len().unwrap(), 1, "the new index is readable and full");
    }

    /// (4) A rebuild meets a live writer instead of dying on it: `insert` takes an IMMEDIATE
    /// transaction so `busy_timeout` applies, and the rebuild has to do the same.
    #[test]
    fn a_rebuild_waits_for_a_writer_holding_the_lock() {
        use std::sync::mpsc;
        let dir = tmpdir("reindex-busy");
        std::fs::create_dir_all(&dir).unwrap();
        let jsonl = dir.join("chunks.jsonl");
        std::fs::write(&jsonl, "{\"id\":\"a\",\"text\":\"one\",\"vec\":[]}\n").unwrap();
        let _db = match open(&dir) {
            Open::Ok(db) => db,
            Open::FellBack(n) => panic!("{n}"),
        };
        let (held_tx, held_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel();
        let path = index_path(&dir);
        let writer = std::thread::spawn(move || {
            let conn = connect(&path, true).unwrap();
            let tx = conn.unchecked_transaction().unwrap();
            tx.execute(
                "INSERT INTO chunks(id, text, created_at) VALUES ('held','held',0)",
                [],
            )
            .unwrap();
            held_tx.send(()).unwrap();
            // Hold the write lock until the rebuild has had time to try and take it.
            std::thread::sleep(std::time::Duration::from_millis(600));
            tx.commit().unwrap();
            go_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
        });
        held_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        // This is the assertion that matters: it returns Ok rather than "database is locked".
        let res = reindex_from_jsonl(&dir, &jsonl);
        assert!(
            res.is_ok(),
            "reindex waited out the writer: {:?}",
            res.err()
        );
        assert_eq!(res.unwrap().imported, 1);
        let _ = go_tx.send(());
        writer.join().unwrap();
    }

    /// #428: the drift rebuild held the SQLite write lock for the WHOLE import — measured on
    /// 0.2.4603 at ~155.7 s wall (`~/.jack/debug/jack-1331143.txt`: backed up 00:15:51.627Z,
    /// rebuilt 00:18:27.293Z) — so a live session's first write stalled 62 s
    /// (`[store] waiting on the dynmem write lock (62s, holder=unknown) seq=12`). The rebuild must
    /// commit in batches and let the write lock go between them, so a live writer waits for one
    /// batch instead of the whole import.
    ///
    /// The observable is what ANOTHER connection can see mid-rebuild. Under WAL a reader never
    /// blocks behind the writer, so a second connection's `count(*)` is the committed state at that
    /// instant. A single-transaction rebuild shows the reader only 0 rows and then every row — the
    /// two ends, never in between. A batched rebuild shows the intermediate counts (one per
    /// committed batch), which is exactly the lock being released between batches. The store is
    /// several batches' worth of rows and every row carries a padded text so each batch takes long
    /// enough for the polling reader to land inside it.
    #[test]
    fn a_rebuild_commits_in_batches_so_the_write_lock_is_not_held_for_the_whole_import() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        let dir = tmpdir("reindex-batches");
        std::fs::create_dir_all(&dir).unwrap();
        let jsonl = dir.join("chunks.jsonl");
        // Several batches' worth of rows, independent of the implementation's batch size: what is
        // asserted is that SOME partially-imported state becomes visible, not what the size is.
        let rows = 2048usize;
        // Padding so a batch of imports is not so fast that the polling reader misses the committed
        // state it opens.
        let pad = "x".repeat(1024);
        let mut text = String::new();
        for i in 0..rows {
            text.push_str(&format!(
                "{{\"id\":\"r{i}\",\"text\":\"row {i} {pad}\",\"vec\":[]}}\n"
            ));
        }
        std::fs::write(&jsonl, text).unwrap();
        let db = match open(&dir) {
            Open::Ok(db) => db,
            Open::FellBack(n) => panic!("{n}"),
        };
        let path = index_path(&dir);
        // A second connection on the same index, the way a live session's writer holds one.
        let viewer = connect(&path, false).unwrap();
        let done = Arc::new(AtomicBool::new(false));
        let flag = done.clone();
        let thread_dir = dir.clone();
        let thread_jsonl = jsonl.clone();
        let rebuild = std::thread::spawn(move || {
            let out = reindex_from_jsonl(&thread_dir, &thread_jsonl);
            flag.store(true, Ordering::SeqCst);
            out
        });
        // Sample what the OTHER connection sees as committed, until the rebuild is over. WAL never
        // blocks this reader behind the writer, so the sample is the committed state, not a wait.
        let mut seen = std::collections::HashSet::new();
        while !done.load(Ordering::SeqCst) {
            let n: i64 = viewer
                .query_row("SELECT count(*) FROM chunks", [], |r| r.get(0))
                .unwrap();
            seen.insert(n);
        }
        let report = rebuild.join().unwrap().unwrap();
        assert_eq!(report.imported, rows, "every row is imported");
        assert_eq!(db.len().unwrap(), rows, "and the index holds them");
        assert!(
            seen.iter().any(|&n| n > 0 && (n as usize) < rows),
            "#428: the rebuild held the write lock for the whole import — another connection \
             never saw a partially-imported index (it saw {seen:?}); the rebuild must commit in \
             batches and let the write lock go between them"
        );
    }

    /// #654: a drift rebuild copies the whole index aside every time and nothing removed the old
    /// copies (30 copies, 10.3 GB on the operator's machine). Backing up must prune the older ones,
    /// keeping only the newest [`DRIFT_BACKUPS_KEPT`] (3), and leave anything else in the directory
    /// alone.
    #[test]
    fn drift_backups_are_pruned_to_the_newest_three_at_backup_time() {
        let dir = tmpdir("drift-prune");
        std::fs::create_dir_all(&dir).unwrap();
        match open(&dir) {
            Open::Ok(_) => {}
            Open::FellBack(n) => panic!("{n}"),
        }
        // Ten older copies, as the #631 drift loop left behind, plus a foreign file.
        for stamp in 1..=10u64 {
            std::fs::write(dir.join(format!("{INDEX_FILE}.drift-{stamp}-7")), b"old").unwrap();
        }
        std::fs::write(dir.join("mine.sqlite"), b"keep").unwrap();
        let newest = backup_index(&dir).unwrap().expect("the index exists");
        assert!(newest.is_file(), "the copy just written is kept");
        let mut backups: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(&format!("{INDEX_FILE}.drift-")))
            .collect();
        backups.sort();
        assert_eq!(
            backups.len(),
            DRIFT_BACKUPS_KEPT,
            "#654: the prune must keep only the newest 3 backups (found {backups:?})"
        );
        // The two newest of the old copies survive alongside the fresh one; the oldest is gone.
        assert!(dir.join(format!("{INDEX_FILE}.drift-10-7")).exists());
        assert!(dir.join(format!("{INDEX_FILE}.drift-9-7")).exists());
        assert!(
            !dir.join(format!("{INDEX_FILE}.drift-1-7")).exists(),
            "the oldest is pruned"
        );
        assert!(
            dir.join("mine.sqlite").exists(),
            "a foreign file is never touched"
        );
    }
}
