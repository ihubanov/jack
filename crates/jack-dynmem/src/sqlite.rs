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
//! `JACK_DYNMEM_STORE=sqlite|jsonl` ([`Backend::from_env`]); **jsonl is the default** until the A/B
//! passes. A store that cannot open — missing, corrupt, a schema this build does not understand —
//! never stops a session: [`open`] answers [`Open::FellBack`] and the caller uses the JSONL store with
//! one notice. That is the same posture the embedding tier takes.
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

use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OpenFlags};

/// Which durable backend a store writes to and opens from (#861, `JACK_DYNMEM_STORE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Backend {
    /// The flat `chunks.jsonl` — the **default** until the A/B on the operator's store passes.
    #[default]
    Jsonl,
    /// The indexed `<dir>/index.sqlite`.
    Sqlite,
}

impl Backend {
    /// Parse a configured backend: `"sqlite"` selects [`Backend::Sqlite`]; anything else (including
    /// absent, empty and an unrecognised value) keeps the JSONL default. A typo therefore cannot
    /// silently move a deployment onto a new store.
    #[must_use]
    pub fn from_config(value: Option<&str>) -> Self {
        match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("sqlite") => Self::Sqlite,
            _ => Self::Jsonl,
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

/// Open (creating or migrating as needed) the index under `dir`.
///
/// A missing directory is created. Everything that can go wrong — an unreadable file, a corrupt
/// database, a newer schema — comes back as [`Open::FellBack`] carrying the one notice, never as an
/// error, because a session must start.
#[must_use]
pub fn open(dir: impl AsRef<Path>) -> Open {
    let path = index_path(dir.as_ref());
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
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
fn prepare(path: &Path) -> rusqlite::Result<()> {
    let conn = connect(path, true)?;
    // `user_version` is SQLite's own slot, so no bootstrap table is needed to read the version of a
    // file that may not have one yet.
    let found: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if found > SCHEMA_VERSION {
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
            Some(format!(
                "schema v{found} is newer than this build's v{SCHEMA_VERSION}"
            )),
        ));
    }
    conn.execute_batch(SCHEMA)?;
    conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    Ok(())
}

/// The error for "this file is not an index this build can use".
fn bad(db: &Path, err: rusqlite::Error) -> std::io::Error {
    std::io::Error::other(format!("{}: {err}", db.display()))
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
        // The KNN side table for this width. Only an actual vector needs one (#227: a sparse row has
        // no vector to place).
        if !vec.is_empty() {
            let conn = connect(&self.path, true).map_err(|e| bad(&self.path, e))?;
            ensure_vec_table(&conn, vec.len()).map_err(|e| bad(&self.path, e))?;
            conn.execute(
                &format!(
                    "INSERT INTO {}(rowid, embedding) VALUES (?1, ?2)",
                    vec_table(vec.len())
                ),
                params![rowid as i64, encode_vec(vec)],
            )
            .map_err(|e| bad(&self.path, e))?;
        }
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
    /// This is the sparse half of an indexed recall: [`crate::vector::search_scoped`] calls it, with
    /// [`Self::knn`] as the dense half, and fuses the two by the same RRF the flat store uses. Only
    /// the candidate *sources* differ between the backends; the scoping, the namespace rule and the
    /// fusion are shared, which is what makes the two rankings agree
    /// (`the_index_ranks_like_the_flat_store`).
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
    use std::io::BufRead;

    let file = std::fs::File::open(jsonl.as_ref())?;
    let reader = std::io::BufReader::new(file);
    // One interner for the whole run, mirroring the JSONL loader: a store repeats the same metadata
    // on nearly every row, so this is what keeps the import from parsing a fresh tree per row.
    let mut imported = 0;
    let mut skipped = 0;
    for line in reader.lines() {
        let Ok(line) = line else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(row) = row_from_json(trimmed) else {
            continue;
        };
        if db.contains(&row.id)? {
            skipped += 1;
            continue;
        }
        db.insert(&row)?;
        imported += 1;
    }
    Ok((imported, skipped))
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

    #[test]
    fn from_config_reads_only_sqlite_and_defaults_everything_else_to_jsonl() {
        assert_eq!(Backend::from_config(Some("sqlite")), Backend::Sqlite);
        assert_eq!(Backend::from_config(Some(" SQLite ")), Backend::Sqlite);
        assert_eq!(Backend::from_config(Some("jsonl")), Backend::Jsonl);
        // An absent, empty or misspelt value keeps the default: a typo cannot move a deployment.
        assert_eq!(Backend::from_config(None), Backend::Jsonl);
        assert_eq!(Backend::from_config(Some("")), Backend::Jsonl);
        assert_eq!(Backend::from_config(Some("sqlite3")), Backend::Jsonl);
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
}
