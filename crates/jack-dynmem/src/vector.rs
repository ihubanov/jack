//! The on-disk vector store for the conversation transcript (`vectorStore.ts`, ported).
//!
//! Deliberately a plain, bundleable store — chunks persist as JSONL (`{id,text,vec,model,meta}`
//! per line) and the **index** loads into memory. The default backend ranks by brute-force cosine,
//! milliseconds at transcript scale; the optional SQLite backend (#861) ranks from its own FTS5 and
//! `vec0` indexes instead, which is what the scale finding asks for. It is **embedding-agnostic**: callers pass the query vector in, so it needs no network and
//! is fully unit-testable with fixture vectors. **Fail-open**: a corrupt line is skipped, never
//! thrown.
//!
//! # Chunk text stays on disk (#574)
//!
//! The store's text dominates its size and grows with session length, so holding every [`Chunk`]'s
//! text in a `Vec<String>` made resident memory ~3× the file: a measured 512 MB store produced
//! 1557 MiB peak RSS and one contiguous 1539 MiB anonymous mapping, which is the recurrence in
//! #574. Capping that by **discarding** memories is explicitly refused — it silently loses
//! recallable content. So this module splits the row instead:
//!
//! * **Resident**: the id, the vector, the namespace ([`Chunk::model`]), the producer
//!   ([`Chunk::producer`]), `meta`, and the BM25 **corpus statistics**
//!   ([`crate::hybrid::CorpusStats`]) — per-document token *lengths*, document frequencies and `n`.
//! * **On disk**: the text. [`Chunk::text`] carries a byte `(offset, len)` into `chunks.jsonl`, not
//!   the bytes. The offset is the text's position *inside its line*, recorded at open by locating it
//!   in the line already being parsed, and at write by the file length before the append.
//! * **Fetched per query**: the text of the `k` candidates a search returns, and — because a BM25
//!   score cannot be computed without the document's own term frequencies — the text of each
//!   *candidate* is streamed once per query to score it (see [`search_scoped`]). Nothing is
//!   retained: the read is a `seek` + `read`, so no page is pinned after the call.
//!
//! **Ranking is unchanged, not merely similar.** [`crate::hybrid::Bm25Query`] reproduces
//! [`crate::hybrid::bm25_scores`] bit-for-bit over the same statistics
//! (`the_streaming_scorer_reproduces_the_in_memory_index_exactly` pins the equality of every score,
//! not just the order). The statistics remain **store-wide** (#220), as they always were.
//!
//! A row whose text cannot be located in its line — a JSON escape (`\n`, `\"`, a non-ASCII
//! surrogate pair) makes the field longer on disk than the string it decodes to — keeps its decoded
//! text in [`ChunkText::Resident`] instead. That is a minority of rows, it is exact, and it is the
//! one shape for which an `(offset, len)` is not honest.
//!
//! # Vectors are namespaced by the model that produced them (#227)
//!
//! Two embedders' vectors are not comparable — cosine between an fp16 model's output and another
//! model's output is noise, so a mixed store corrupts recall *silently*. Every stored vector
//! therefore records its producing model ([`Chunk::model`]), and a dense query names its own model
//! ([`QueryVector`]); a chunk produced by a different model is excluded from that query's candidate
//! pool outright.
//!
//! **A NULL namespace is a wildcard, never a gap.** A row written before this field existed (or
//! without an embedder) has no namespace; it is returned by **every** model's query and ranked on
//! its text. Its vector, however, is never cosine-scored — an unattributable vector cannot be
//! compared with any model's. Such rows are **not** backfilled to the configured model: relabelling
//! an old vector is the silent corruption this field exists to stop. [`unnamespaced_rows`] makes
//! their presence reportable rather than inferred.

use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::embed::cosine;
use crate::hybrid::{order_desc, rrf_fuse_scores, Bm25Query, CorpusStats, BM25_B, BM25_K1, RRF_K0};

/// Where a chunk's text lives — the #574 split between the resident index and the on-disk text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChunkText {
    /// The text of a chunk that has not been persisted yet: the write path holds the bytes it is
    /// about to append, and [`add_chunk`] replaces this with the offset it landed at.
    Pending(String),
    /// The text's byte range **inside `chunks.jsonl`** — `len` bytes starting at `off`, which is an
    /// offset into the file, not into the line. Read with a `seek` + `read`; never retained.
    OnDisk {
        /// Byte offset of the text field's contents in the store file.
        off: u64,
        /// Byte length of the field's contents — the UTF-8 length of the text.
        len: u32,
    },
    /// The decoded text held in memory, for a row whose text could not be addressed on disk (a JSON
    /// escape makes it longer in the line than in the string) or whose file cannot be re-read.
    Resident(String),
    /// #861: the row's SQLite `rowid` — the locator used when the store's backend is
    /// [`Backend::Sqlite`]. It addresses the text in `index.sqlite` instead of the JSONL file, and is
    /// what a sqlite-loaded chunk carries in place of [`ChunkText::OnDisk`].
    Rowid(u64),
}

/// One stored transcript chunk.
///
/// #574: **no `Serialize`/`Deserialize` on this type on purpose.** The on-disk row is not this
/// struct any more — its `text` is a byte range, not the bytes — so the two shapes are kept apart
/// deliberately rather than by a `skip` attribute that would silently serialize an empty string and
/// truncate the store on the next append. Serialization happens in one place ([`RowOut`]) and
/// parsing in one place ([`Row`]).
#[derive(Debug, Clone, PartialEq)]
pub struct Chunk {
    /// Stable id (dedupe key).
    pub id: String,
    /// **Where** the chunk text is — never the text itself unless it could not be addressed on disk
    /// (#574). Read it with [`Chunk::text`] / [`VectorStore::text`].
    pub text: ChunkText,
    /// The embedding.
    pub vec: Vec<f32>,
    /// The **model that produced `vec`** — the vector's namespace (#227).
    ///
    /// Recorded with the vector because a vector cannot be compared with one from another model,
    /// and config alone cannot say which model wrote an existing line. `None` means the chunk
    /// carries no vector (the sparse-only production path) or the line predates this field; such a
    /// chunk is never dense-scored, it only ever ranks on its text. Absent on old lines, so the
    /// store still opens fail-open.
    ///
    /// #475: this is the **canonical** space id, not the name the endpoint happened to serve. The
    /// fleet host's `Alibaba-NLP/gte-Qwen2-1.5B-instruct` and this laptop's `gte-Qwen2-1.5B-instruct`
    /// are one measured-interchangeable space, so they must share one namespace or recall splits.
    /// Which endpoint actually wrote the row is [`Chunk::producer`].
    pub model: Option<String>,
    /// The **producing endpoint's own name** for the model, as the embedder reported it (#475).
    ///
    /// Provenance, deliberately separate from [`Chunk::model`]: the namespace is shared so both
    /// embedders serve one recall, but an operator still needs to know which one wrote a given
    /// vector (the fleet host vs the local GPU/CPU tier). Recorded by [`add_chunk`] from the value the
    /// caller supplied, before it is canonicalised. `None` on rows written before this field and on
    /// sparse-only rows.
    pub producer: Option<String>,
    /// Optional caller metadata, shared rather than owned per row.
    ///
    /// #574 residual: this is the last resident term of the store. On a 1.2M-row production store it
    /// costs ~909 MiB (measured: 1198.3 MiB with `meta`, 289.7 MiB without, identical row count),
    /// because every row parsed its own `serde_json` tree — a `BTreeMap` node per key plus a separate
    /// `String` per value, ~770 B/row.
    ///
    /// It cannot be pushed to disk the way `text` was: `jack_core::dynmem::Scope::permits` reads
    /// `sessionId` from it for **every candidate on every query**, so an on-disk range would put a
    /// whole-corpus read on the query path. But it does not need to be *per row* either. Real stores
    /// are near-constant here — 2 distinct `sessionId` across 16,352 sampled rows — so the load path
    /// [interns](MetaInterner) equal metadata and identical rows share one tree. The `Arc` is what
    /// makes that sharing possible, and it also removes the deep clone from [`Chunk::clone`].
    pub meta: Option<Arc<Value>>,
}

impl Chunk {
    /// A chunk whose text is not persisted yet — the only way to build one for [`add_chunk`], which
    /// replaces [`ChunkText::Pending`] with the on-disk range it wrote.
    #[must_use]
    pub fn new(
        id: impl Into<String>,
        text: impl Into<String>,
        vec: Vec<f32>,
        model: Option<String>,
        producer: Option<String>,
        meta: Option<Value>,
    ) -> Self {
        Self {
            id: id.into(),
            text: ChunkText::Pending(text.into()),
            vec,
            model,
            producer,
            meta: meta.map(Arc::new),
        }
    }

    /// The locator's rowid, when this chunk came from the sqlite backend (#861) — the one update
    /// path that must keep the locator rather than writing a new one.
    #[must_use]
    pub fn rowid_of(&self) -> Option<u64> {
        match &self.text {
            ChunkText::Rowid(rowid) => Some(*rowid),
            _ => None,
        }
    }

    /// The chunk's text, if this handle can produce it without the file — a [`ChunkText::Pending`]
    /// or [`ChunkText::Resident`] chunk. A locator chunk ([`ChunkText::OnDisk`],
    /// [`ChunkText::Rowid`]) yields `None` here: its bytes live in the store, so read them through
    /// [`VectorStore::text`].
    #[must_use]
    pub fn text(&self) -> Option<&str> {
        match &self.text {
            ChunkText::Pending(text) | ChunkText::Resident(text) => Some(text),
            // Both locator forms need the store to resolve them.
            ChunkText::OnDisk { .. } | ChunkText::Rowid(_) => None,
        }
    }
}

/// Shares equal [`Chunk::meta`] values between rows, so a store whose rows repeat the same metadata
/// pays for **one** `serde_json` tree instead of one per row (#574 residual).
///
/// Real stores are near-constant here — 2 distinct `sessionId` across 16,352 sampled rows, 4 roles —
/// so the ~770 B/row those trees cost collapses to a handful of allocations. Measured cost of the
/// duplication on a 1.2M-row store: 909 MiB (1198.3 MiB with `meta`, 289.7 MiB without).
///
/// Two deliberate design choices:
///
/// * **Hashed, not keyed.** A `HashMap<String, Arc<Value>>` would store a serialized key per entry,
///   and a store whose metas are all distinct (each classified chunk carries its own `edges`) would
///   then hold a key per row — *worse* than the duplication it removes. This keeps only the hash, and
///   confirms a hit with a real [`Value`] comparison, so a hash collision can never alias two
///   different metas: the comparison is the source of truth, the hash is only a bucket selector.
/// * **Capped.** Once the table is full it stops interning and every further row gets its own `Arc`.
///   A pathological store is then exactly as it is today — no regression — while a realistic one gets
///   the whole saving.
#[derive(Debug)]
struct MetaInterner {
    /// `(hash, value)` pairs. A `Vec`, not a map: the table is tiny by design (the cap is far below
    /// the number of rows), and a linear scan of a handful of `u64`s beats hashing a second time.
    table: Vec<(u64, Arc<Value>)>,
}

/// How many distinct metas are shared before interning gives up. The point is to cover the real case
/// (a couple of session ids and roles) with room to spare, not to index a per-row-unique store.
const META_INTERN_CAP: usize = 256;

/// #861: how many rows the index is asked for, per signal, per query. The pool is a multiple of the
/// requested `k` because the scope and namespace filters below can veto most of it — a session
/// scoped recall in a store holding many sessions would otherwise be handed a pool of other
/// sessions' rows — with a floor so small `k` still has room to be filtered.
const INDEX_POOL_FACTOR: usize = 8;
const INDEX_POOL_MIN: usize = 64;

impl MetaInterner {
    fn new() -> Self {
        Self { table: Vec::new() }
    }

    /// The shared handle for `value`, reusing an equal one already held when possible.
    fn intern(&mut self, value: Value) -> Arc<Value> {
        let hash = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            // `Value` is not `Hash`, so the canonical byte encoding stands in for it. The string is
            // transient — it is dropped here, before the row is retained — so it costs no residency.
            serde_json::to_string(&value)
                .unwrap_or_default()
                .hash(&mut h);
            h.finish()
        };
        if let Some((_, held)) = self
            .table
            .iter()
            .find(|(h, held)| *h == hash && **held == value)
        {
            return Arc::clone(held);
        }
        let shared = Arc::new(value);
        if self.table.len() < META_INTERN_CAP {
            self.table.push((hash, Arc::clone(&shared)));
        }
        shared
    }
}

/// An id → chunk-index index over the load, so a **duplicate** line can supersede the row before it
/// instead of becoming a second row (#706).
///
/// # Why a hash and not a `HashMap<String, usize>`
///
/// A production store is ~1.2M rows (#574). Keying by an owned id `String` would retain a second
/// copy of every id — ~24 B of header plus the id itself per row, well over 100 MB during the load —
/// which is the resident-memory regression #574 exists to prevent. So the key is the id's **hash**
/// (8 bytes per slot) and the entry is confirmed by comparing the stored chunk's real id, which is
/// already resident: the hash only selects the bucket, the comparison is the source of truth.
///
/// A hash collision between two *different* ids cannot be allowed to hide a duplicate, so a second
/// id under an occupied hash spills into `collisions` and is found by a linear scan. Collisions are
/// vanishingly rare for real ids, so that list stays empty in practice.
#[derive(Debug, Default)]
struct IdIndex {
    /// id hash → index of the chunk carrying that id.
    slots: HashMap<u64, usize>,
    /// `(hash, index)` for ids whose hash was already taken by a different id.
    collisions: Vec<(u64, usize)>,
}

impl IdIndex {
    fn hash_of(id: &str) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        id.hash(&mut h);
        h.finish()
    }

    /// Record `id` at `index`, or return the index it is **already** filed at.
    ///
    /// The comparison against `chunks` is what makes a hash collision harmless: an occupied bucket
    /// with a different id is a collision, not a duplicate.
    fn claim(&mut self, id: &str, index: usize, chunks: &[Chunk]) -> Option<usize> {
        let hash = Self::hash_of(id);
        if let Some(&held) = self.slots.get(&hash) {
            if chunks.get(held).is_some_and(|chunk| chunk.id == id) {
                return Some(held);
            }
            if let Some(&(_, other)) = self
                .collisions
                .iter()
                .find(|(h, i)| *h == hash && chunks.get(*i).is_some_and(|c| c.id == id))
            {
                return Some(other);
            }
            self.collisions.push((hash, index));
            return None;
        }
        self.slots.insert(hash, index);
        None
    }
}

/// One parsed `chunks.jsonl` line, borrowed from the line buffer it was parsed out of (#574).
///
/// The borrow is the point: a `Cow::Borrowed` text points **into** the line, so the store can
/// compute the field's byte range in the file from the buffer it already holds, with no second
/// parse and no escaping guesswork. A text that needed JSON unescaping comes back `Cow::Owned` —
/// decoded, no longer pointing at the file — and is kept resident by [`open_vector_store`].
#[derive(Deserialize)]
struct Row<'a> {
    id: Cow<'a, str>,
    #[serde(default, borrow)]
    text: Cow<'a, str>,
    #[serde(default)]
    vec: Vec<f32>,
    #[serde(default)]
    model: Option<&'a str>,
    #[serde(default)]
    producer: Option<&'a str>,
    #[serde(default)]
    meta: Option<Value>,
}

/// One `chunks.jsonl` line as it is written (#574).
///
/// The key set, the order and the `skip_serializing_if` rules are **unchanged** from the `Chunk`
/// derive this replaces: `{"id","text","vec"[,"model"][,"producer"][,"meta"]}`. Operator machines
/// hold stores written by that derive and other crates' tests parse the literal shape, so the format
/// is pinned by `a_row_writes_the_same_shape_the_derive_did` rather than left to a derive to keep.
#[derive(Serialize)]
struct RowOut<'a> {
    id: &'a str,
    text: &'a str,
    vec: &'a [f32],
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    producer: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    meta: Option<&'a Value>,
}

/// A query embedding **together with the model that produced it** — one value, so a dense query
/// cannot be posed without naming its vector's namespace (#227).
///
/// A [`Chunk`] is dense-eligible for this query only when its [`Chunk::model`] equals
/// [`QueryVector::model`]; a vector from any other model is excluded, never merely down-ranked.
#[derive(Debug, Clone, Copy)]
pub struct QueryVector<'a> {
    /// The query embedding.
    pub vec: &'a [f32],
    /// The model that produced `vec` — the one namespace this query may draw vectors from.
    pub model: &'a str,
}

/// One ranked hit: the matched chunk (resident index fields) **and** its text, which was fetched
/// from disk for this hit alone (#574).
///
/// The text is a [`Cow`] borrowed from the chunk for a resident row and owned for an on-disk one, so
/// the caller cannot tell the two apart and neither is retained after the call.
#[derive(Debug, Clone)]
pub struct SearchHit<'a> {
    /// The chunk's resident fields — id, vector, namespace, producer, meta. Its [`Chunk::text`] is
    /// the *locator*, not the text; [`SearchHit::text`] is the text.
    pub chunk: &'a Chunk,
    /// The chunk's text, fetched for this hit.
    pub text: Cow<'a, str>,
}

impl SearchHit<'_> {
    /// The hit's id (the dedupe key), for callers that only need the identifier.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.chunk.id
    }
}

/// An open store: its directory, its JSONL file, its resident chunk index, and the store-wide BM25
/// statistics (#574 — the statistics stay resident, the text does not).
#[derive(Debug, Clone)]
pub struct VectorStore {
    /// The store directory.
    pub dir: PathBuf,
    /// The JSONL chunk file.
    pub file: PathBuf,
    /// The resident chunk index, in insertion order. Each chunk's text is a locator (see
    /// [`ChunkText`]), never a copy of the bytes.
    pub chunks: Vec<Chunk>,
    /// Store-wide BM25 corpus statistics (#574, #220): per-document token lengths, document
    /// frequencies and `n`. Index-aligned with `chunks` — `stats.len[i]` is `chunks[i]`'s length.
    stats: CorpusStats,
    /// #861: the SQLite index backing this store, when the backend is `sqlite`. `None` is the flat
    /// JSONL store — the default — and the two are otherwise indistinguishable to a caller.
    ///
    /// It is a path handle, not a live connection: a connection opened per operation keeps this
    /// struct `Clone` and pins nothing across a session.
    db: Option<crate::sqlite::Database>,
    /// #252: whether READS come from the index. Distinct from `db.is_some()`, which says only
    /// whether there is an index to write to: during a migration and until it is verified, the index
    /// is open and dual-written while recall still answers from the JSONL.
    reads_from_index: bool,
    /// #862: `rowid` → resident index, for resolving the index's own hits (FTS5 and `vec0` both
    /// answer in rowids) back to a [`Chunk`]. Empty on the JSONL backend, which ranks every candidate
    /// directly and so never needs the reverse lookup.
    by_rowid: HashMap<u64, usize>,
}

impl VectorStore {
    /// The store-wide BM25 statistics (#574). Global by design: the scoped read narrows the
    /// **candidates**, never these (#220).
    #[must_use]
    pub fn stats(&self) -> &CorpusStats {
        &self.stats
    }

    /// Fetch one chunk's text: straight out of the chunk when it is resident, otherwise a `seek` +
    /// `read` of the chunk's byte range in the store file (#574).
    ///
    /// Returns `None` only when an on-disk chunk's bytes could not be read back — a truncated,
    /// replaced or unreadable file. The caller keeps the hit (a recall that arrived and lost its
    /// text is visible; a hit silently dropped is not) and the failure is reported to the debug sink.
    #[must_use]
    pub fn text<'a>(&self, chunk: &'a Chunk) -> Option<Cow<'a, str>> {
        match &chunk.text {
            ChunkText::Pending(text) | ChunkText::Resident(text) => Some(Cow::Borrowed(text)),
            ChunkText::OnDisk { off, len } => match read_range(&self.file, *off, *len) {
                Some(text) => Some(Cow::Owned(text)),
                None => {
                    crate::debug::emit(
                        crate::debug::sink().as_deref(),
                        &format!("[store] unreadable_text id={}", chunk.id),
                    );
                    None
                }
            },
            // #861: the sqlite locator. Nothing is pinned: the read is one indexed lookup on a
            // per-operation connection. A missing row reads as unreadable text for the same reason an
            // unreadable range does — the hit is kept and its loss is reported, never dropped.
            ChunkText::Rowid(rowid) => match self
                .db
                .as_ref()
                .and_then(|db| db.text(*rowid).ok())
                .flatten()
            {
                Some(text) => Some(Cow::Owned(text)),
                None => {
                    crate::debug::emit(
                        crate::debug::sink().as_deref(),
                        &format!("[store] unreadable_text id={}", chunk.id),
                    );
                    None
                }
            },
        }
    }
}

/// Read `len` bytes at `off` from `file` and decode them as UTF-8 — the fetch half of #574.
///
/// A fresh handle per read is deliberate for the single-chunk accessor: the store is shared behind a
/// `Mutex` across threads and a long-lived cursor would need its own lock or `&mut`. A query that
/// reads many candidates shares one handle instead (see [`search_scoped`]).
fn read_range(file: &Path, off: u64, len: u32) -> Option<String> {
    #[cfg(test)]
    read_probe::bump();
    let mut f = std::fs::File::open(file).ok()?;
    read_at(&mut f, off, len)
}

/// #428: a per-thread count of [`read_range`] calls (the per-open form), so a test can pin that a
/// JSONL load superseding an on-disk row does not pay a fresh `File::open` per superseded row.
/// Thread-local so parallel tests never see each other's count.
#[cfg(test)]
mod read_probe {
    use std::cell::Cell;

    thread_local! {
        static READ_RANGE_CALLS: Cell<usize> = const { Cell::new(0) };
    }

    /// Reset the per-thread counter to zero.
    pub fn reset() {
        READ_RANGE_CALLS.with(|c| c.set(0));
    }

    /// How many times `read_range` has been called on this thread since [`reset`].
    pub fn count() -> usize {
        READ_RANGE_CALLS.with(Cell::get)
    }

    /// Record one `read_range` call.
    pub fn bump() {
        READ_RANGE_CALLS.with(|c| c.set(c.get() + 1));
    }
}

/// The same read against an already-open handle — the form a multi-candidate query uses so it pays
/// one `open` per query rather than one per candidate.
fn read_at(f: &mut std::fs::File, off: u64, len: u32) -> Option<String> {
    f.seek(SeekFrom::Start(off)).ok()?;
    let mut buf = vec![0u8; len as usize];
    f.read_exact(&mut buf).ok()?;
    String::from_utf8(buf).ok()
}

/// Open (or create) the store at `dir`, loading any persisted chunks. A corrupt line is skipped,
/// never thrown.
///
/// #574: the file is read **line by line** through a `BufReader`, never with `fs::read_to_string`
/// (that whole-file form allocated the entire store as one contiguous `String`, so a 3 GB chunk file
/// demanded a single 3 GB mapping). Each parsed line's text is **located, not copied**: the row is
/// parsed *borrowing* the line buffer, the text's position inside that buffer becomes a file offset,
/// and the text is then dropped with the buffer. Text that JSON-escaping makes unaddressable is kept
/// resident instead (see [`ChunkText`]).
///
/// The same pass builds the store-wide BM25 statistics ([`CorpusStats`]) — one tokenization of every
/// document, exactly as the old whole-store index did — so **open cost is unchanged in order** while
/// nothing proportional to the text is retained.
///
/// # Last-wins dedupe (#706)
///
/// A store may hold more than one line for the same id: [`set_vector`] appends a new line rather than
/// rewriting the file, so a vector backfill can supersede a row without a whole-file rewrite. The
/// **later** line is the authoritative one and replaces the earlier row **in place** (its position is
/// kept, so insertion order — and every index-aligned structure — is unchanged), and the corpus
/// statistics are moved from the superseded text to the surviving one.
///
/// In-memory position therefore differs between the two writers by design: [`add_chunk`] refuses to
/// write a second line at all, so the only duplicate a store can hold is the deliberate supersede
/// append that this pass resolves.
#[must_use]
pub fn open_vector_store(dir: impl AsRef<Path>) -> VectorStore {
    open_vector_store_with(dir, crate::sqlite::Backend::from_env())
}

/// [`open_vector_store`] with the backend stated instead of read from the environment — the form the
/// tests drive, so a case cannot be decided by whatever `JACK_DYNMEM_STORE` the runner happens to
/// carry.
///
/// # The switch and the migration (#252)
///
/// This is where "sqlite by default" is made seamless. On the sqlite backend:
///
/// * a **verified** marker (`migration.json`) means the index is trusted and reads come from it;
/// * otherwise the JSONL is loaded and — if nothing else holds the migrator lock — a background
///   thread starts the migration. The thread is never joined here, so the store is handed back with
///   the first turn free to run against JSONL. A process that loses the try-lock simply starts on
///   JSONL and retries next start.
/// * dual-writes are armed meanwhile (the index is open, reads are not switched), so chunks written
///   before the switch land in both stores and a downgrade stays lossless.
#[must_use]
pub fn open_vector_store_with(
    dir: impl AsRef<Path>,
    backend: crate::sqlite::Backend,
) -> VectorStore {
    let dir = dir.as_ref().to_path_buf();
    let file = dir.join("chunks.jsonl");
    // #386: `<config-home>/dynmem` is created owner-only, config home included.
    let _ = jack_config::create_private_dir_all(&dir);
    let mut store = VectorStore {
        dir,
        file,
        chunks: Vec::new(),
        stats: CorpusStats::new(),
        db: None,
        by_rowid: HashMap::new(),
        reads_from_index: false,
    };
    if backend == crate::sqlite::Backend::Sqlite {
        // #428: the verified marker is a claim about the index its run wrote, not a licence to trust
        // whatever the flat store has become since. Its `count` and `index_sha` are the identity the
        // parity gate proved, so `chunks.jsonl` must still answer to that identity — otherwise the
        // index is stale, serving it would miss the newer memories, and the marker has to be demoted
        // and the index rebuilt. Computed before the removal below so a drifted source is never the
        // one requirement 4 deletes.
        let verified = crate::migration::is_verified(&store.dir);
        let drift = if verified {
            crate::migration::read(&store.dir)
                .and_then(|state| flat_store_drifted(&store.dir, &state))
        } else {
            None
        };
        // #252 requirement 4: only a LATER version removes the flat store, and only once the marker
        // it inherits is verified. Done before the load, so the load sees the file that is actually
        // there.
        if drift.is_none() {
            maybe_remove_flat_store(&store.dir);
        }
        match crate::sqlite::open(&store.dir) {
            crate::sqlite::Open::Ok(db) => {
                if verified && drift.is_none() && store.load_from(&db).is_ok() {
                    store.db = Some(db);
                    store.reads_from_index = true;
                    // #289: the vector and its `vec0` entry are two writes, so a process killed
                    // between them leaves a row that is durable and unrankable. Every start is
                    // therefore also the catch-up for the start before it — off this path, on the
                    // same thread shape the migration uses, and inserting only the ids the index is
                    // missing. The store has just been loaded, so the count it gates on is free, and
                    // a level index never pays for the diff.
                    let expected = store.chunks.iter().filter(|c| !c.vec.is_empty()).count();
                    spawn_index_catch_up(store.dir.clone(), expected);
                    return store;
                }
                if let Some(reason) = drift {
                    // #428: a verified marker over an index the flat store has moved past. Reads
                    // must go back to the JSONL (which the load below does) and the marker is
                    // demoted so the next start — or the rebuild just spawned, off this turn —
                    // repairs instead of trusting it. The rebuild is the FULL reindex, not the
                    // additive migration: an index-only row (one whose jsonl line was never written
                    // or was lost) has to be re-merged into the store, not dropped.
                    //
                    // #535: only ONE session may touch the marker. Sibling sessions open the same
                    // store at the same moment, and a session that cannot own the rebuild must not
                    // demote a marker whose owner is mid-repair — it stays on the JSONL and leaves
                    // both the marker and the index to the session that holds the lock.
                    match crate::migration::try_lock(&store.dir) {
                        Some(lock) => {
                            // The probe is dropped before the rebuild is spawned: its thread takes
                            // the lock itself, so holding it here would deadlock the very rebuild.
                            // Two siblings can both pass this probe; only one then wins the lock,
                            // and the loser's rebuild is a no-op — one rebuild, never two.
                            drop(lock);
                            jack_provider::diag::emit(&format!(
                                "jack: dynmem index {} has drifted from chunks.jsonl ({reason}); \
                                 serving chunks.jsonl and rebuilding the index off this turn",
                                crate::sqlite::index_path(&store.dir).display()
                            ));
                            crate::migration::write(
                                &store.dir,
                                &crate::migration::State::ended("failed", Some(reason), 0, 0),
                            )
                            .ok();
                            // Dual-writes stay armed (the index is open, reads are not switched) so
                            // a chunk written while the rebuild runs lands in both stores.
                            store.db = Some(db);
                            spawn_drift_reindex(store.dir.clone());
                        }
                        None => {
                            jack_provider::diag::emit(&format!(
                                "jack: dynmem index {} has drifted from chunks.jsonl ({reason}); \
                                 another session already owns the rebuild — serving chunks.jsonl",
                                crate::sqlite::index_path(&store.dir).display()
                            ));
                            store.db = Some(db);
                        }
                    }
                } else if verified {
                    // The marker said verified and the index will not read. That is exactly the
                    // fail-open case: one notice, JSONL, and the marker is demoted so the next start
                    // migrates again instead of believing it.
                    jack_provider::diag::emit(&format!(
                        "jack: dynmem index {} would not load despite a verified marker; \
                         serving chunks.jsonl and re-migrating next start",
                        crate::sqlite::index_path(&store.dir).display()
                    ));
                    crate::migration::write(
                        &store.dir,
                        &crate::migration::State::ended(
                            "failed",
                            Some("the index would not load".to_string()),
                            0,
                            0,
                        ),
                    )
                    .ok();
                } else {
                    // Reads stay on the JSONL, writes go to both. The migration runs behind the
                    // turn, on its own thread and its own try-lock.
                    store.db = Some(db);
                    spawn_migration(store.dir.clone());
                }
            }
            crate::sqlite::Open::FellBack(notice) => {
                // One notice, and only one: the switch says sqlite and the operator is getting the
                // JSONL store. Through the seam, so a live TUI shows it instead of writing under the
                // frame (#791).
                jack_provider::diag::emit(&format!("jack: {notice}"));
            }
        }
    } else if crate::migration::is_verified(&store.dir) {
        // #631: the backend is a per-PROCESS choice (`JACK_DYNMEM_STORE`) while the store directory
        // is shared, so a jsonl session and a sqlite session can be writing one directory at the
        // same time. A verified marker names an index some process already proved, and that index is
        // the store the sqlite session reads and writes; a jsonl session that appended only its own
        // line would leave the index without the row and the marker describing a flat store that
        // had moved past it. So a verified index is held open here too and every write lands in
        // both stores — through the same dual-write arm the pre-switch sqlite session uses. Reads
        // stay on the flat store, which is the backend this session was asked for.
        //
        // Only a VERIFIED marker is worth keeping in step: on an unverified store there is no index
        // another session trusts yet, and starting one here would be the jsonl session's own
        // migration — the migration belongs to the sqlite start (#252).
        if let crate::sqlite::Open::Ok(db) = crate::sqlite::open(&store.dir) {
            store.db = Some(db);
        }
    }
    store.load_from_jsonl();
    store
}

/// The catch-up's own record, so a `vitals` in ANOTHER process can report "catching up" instead of
/// sending the operator to `jack dynmem reindex` at a store that is repairing itself (#289).
pub const CATCH_UP_FILE: &str = "catch-up.json";

/// How long a `running` record may stand before its process is presumed dead. A catch-up is a handful
/// of INSERTs, so minutes is already generous; past this a stale record must not keep claiming the
/// repair is in hand.
const CATCH_UP_STALE_SECS: u64 = 300;

/// What a lag is doing, as `vitals` needs it stated: nothing recorded, being repaired, or a repair
/// that has already failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatchUpVerdict {
    /// No record, or a finished one, and the index is still short — the lag stands un-answered.
    Unrecorded,
    /// A catch-up is in hand right now, with how much was found behind when it started.
    CatchingUp {
        /// Vectors found missing when the attempt began.
        behind: usize,
        /// How many of them have been placed so far (0 while it is still diffing).
        restored: usize,
    },
    /// The last attempt ended in an error. The rows and their text are untouched; the repair did not
    /// happen.
    Failed {
        /// The error the attempt ended on.
        reason: String,
    },
}

/// The path of the catch-up record in `dir`.
#[must_use]
pub fn catch_up_path(dir: impl AsRef<Path>) -> PathBuf {
    dir.as_ref().join(CATCH_UP_FILE)
}

/// Unix seconds for the record's `at`.
fn catch_up_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Write the record. Fail-open: a record that will not write never fails the catch-up it describes.
fn record_catch_up(dir: &Path, state: &str, behind: usize, restored: usize, reason: Option<&str>) {
    #[derive(Serialize)]
    struct Owned<'a> {
        state: &'a str,
        behind: usize,
        restored: usize,
        at: u64,
        reason: Option<&'a str>,
    }
    let text = serde_json::to_string(&Owned {
        state,
        behind,
        restored,
        at: catch_up_now(),
        reason,
    });
    if let Ok(text) = text {
        let _ = std::fs::write(catch_up_path(dir), text);
    }
}

/// Read [`CATCH_UP_FILE`] into a verdict, with a `running` record older than
/// [`CATCH_UP_STALE_SECS`] read as failed rather than as a repair that is still coming.
#[must_use]
pub fn catch_up_verdict(dir: impl AsRef<Path>) -> CatchUpVerdict {
    #[derive(Deserialize)]
    struct Owned {
        state: String,
        behind: usize,
        restored: usize,
        at: u64,
        reason: Option<String>,
    }
    let Ok(text) = std::fs::read_to_string(catch_up_path(dir)) else {
        return CatchUpVerdict::Unrecorded;
    };
    let Ok(rec) = serde_json::from_str::<Owned>(&text) else {
        return CatchUpVerdict::Unrecorded;
    };
    match rec.state.as_str() {
        "running" if catch_up_now().saturating_sub(rec.at) <= CATCH_UP_STALE_SECS => {
            CatchUpVerdict::CatchingUp {
                behind: rec.behind,
                restored: rec.restored,
            }
        }
        "running" => CatchUpVerdict::Failed {
            reason: format!(
                "an attempt started {} second(s) ago and never finished",
                catch_up_now().saturating_sub(rec.at)
            ),
        },
        "failed" => CatchUpVerdict::Failed {
            reason: rec
                .reason
                .unwrap_or_else(|| "no reason recorded".to_string()),
        },
        // `done` and anything a later build adds: the lag was answered or will be, and the caller's
        // own counts are the truth about whether it still stands.
        _ => CatchUpVerdict::Unrecorded,
    }
}

/// Catch the dense index up behind the turn (#289).
///
/// The repair for a lag the store did not commit in one step: the row's `vec` reached `chunks` and
/// its `vec0` entry did not — a kill between the two writes, the index half of a dual-write that
/// failed while the flat half landed, anything that got the vector durable and then died. This is
/// **not** a reindex: [`crate::sqlite::Database::ensure_indexed`] diffs the ids and INSERTs only the
/// absent entries, so it is cheap beside a live session and never touches a rankable row.
///
/// `expected` is how many rows carry a vector — counted off the store this thread's caller has just
/// loaded, so the gate costs no extra read. `ensure_indexed` materialises every vector in the store,
/// which is not a price to pay on every start of a healthy 365 MB store, and the two counts answer
/// "is there anything to do" without touching a blob.
///
/// Spawned rather than awaited, for the reason the migration is: the store must come back to the
/// caller with its first turn free. Fail-open in both directions — a thread that will not spawn, or
/// a catch-up that errors, leaves the rows and their text exactly as they were, so the only loss is
/// that those rows rank on text alone until the next start tries again.
fn spawn_index_catch_up(dir: PathBuf, expected: usize) {
    let spawned = std::thread::Builder::new()
        .name("dynmem-index-catch-up".to_string())
        .spawn(move || {
            // Re-opened on this thread rather than moved: the store holds the same `Database` clone
            // and a second handle is what the per-operation connection model expects anyway.
            let crate::sqlite::Open::Ok(db) = crate::sqlite::open(&dir) else {
                return;
            };
            let behind_count = match db.dense_len() {
                Ok(dense) => expected.saturating_sub(dense),
                // A count that will not read is treated as a lag: the catch-up is fail-open, so a
                // store that turns out to be level pays one no-op diff and nothing else.
                Err(_) => expected.max(1),
            };
            if behind_count == 0 {
                return;
            }
            // Stated BEFORE the work, so a `vitals` during it reads "catching up" rather than a bare
            // lag and sends nobody to the reindex command.
            record_catch_up(&dir, "running", behind_count, 0, None);
            match db.ensure_indexed() {
                Ok(restored) => {
                    record_catch_up(&dir, "done", behind_count, restored, None);
                    if restored > 0 {
                        jack_provider::diag::emit(&format!(
                            "jack: dynmem dense index was {restored} vector(s) behind; caught it up \
                             (no manual reindex needed)"
                        ));
                    }
                }
                Err(err) => {
                    record_catch_up(&dir, "failed", behind_count, 0, Some(&err.to_string()));
                    crate::debug::emit(
                        crate::debug::sink().as_deref(),
                        &format!("[store] index_catch_up_failed err={err}"),
                    );
                }
            }
        });
    if let Err(err) = spawned {
        crate::debug::emit(
            crate::debug::sink().as_deref(),
            &format!("[store] catch_up_thread_failed err={err}"),
        );
    }
}

/// Start [`run_migration`] on its own thread. Never joined: the store is returned to the caller as
/// soon as this is spawned, so the first turn is never made to wait for a 365 MB import.
fn spawn_migration(dir: PathBuf) {
    let spawned = std::thread::Builder::new()
        .name("dynmem-migration".to_string())
        .spawn(move || run_migration(dir));
    if let Err(err) = spawned {
        crate::debug::emit(
            crate::debug::sink().as_deref(),
            &format!("[store] migration_thread_failed err={err}"),
        );
    }
}

/// The migration itself: one try-lock, the disk check, the import, and the parity gate that decides
/// whether the marker may say `verified`.
///
/// Every exit writes a terminal marker, so a reader always learns what happened. A failure that is
/// not the parity gate's (an unreadable store, a disk that filled mid-import) is the same `failed`
/// state: stays on JSONL, retried next start.
///
/// #428: a marker whose reason carries [`DRIFT_REASON_PREFIX`] is a retry of a drift demotion, and
/// takes the FULL rebuild ([`run_rebuild`]) rather than the additive import — the additive one can
/// add rows the flat store gained but can never drop an index-only row, so a drift would never
/// re-verify.
fn run_migration(dir: PathBuf) {
    use crate::migration::{jsonl_path, State};
    let Some(_lock) = crate::migration::try_lock(&dir) else {
        // Another process migrates. It stays on JSONL and asks again next start.
        return;
    };
    // The deterministic pause the tests (and an operator diagnosing with the hold file) use.
    crate::migration::respect_hold(&dir, std::time::Duration::from_secs(60));
    let jsonl = jsonl_path(&dir);
    let total = crate::migration::jsonl_ids(&jsonl)
        .map(|ids| ids.len())
        .unwrap_or(0);
    // Read BEFORE the `running` marker below overwrites it: the reason is the retry's memory of a
    // drift demotion, and the additive path must not swallow it.
    let drift_retry = crate::migration::read(&dir).is_some_and(|state| {
        state
            .reason
            .as_deref()
            .is_some_and(|reason| reason.starts_with(DRIFT_REASON_PREFIX))
    });
    // Requirement 7: two full copies exist for a release cycle, so there must be room for the second
    // one. A skip is not a failure — it is retried next start when there is room.
    if let Err(reason) = crate::migration::has_room(&dir) {
        crate::migration::write(
            &dir,
            &State::ended("skipped_low_disk", Some(reason), 0, total),
        )
        .ok();
        return;
    }
    if drift_retry && jsonl.is_file() {
        run_rebuild(&dir, &jsonl, total);
        return;
    }
    crate::migration::write(&dir, &State::running(total)).ok();
    // A fresh install has no flat store at all: nothing to import, and the index is trivially what
    // the store says it is. Verified with an empty probe rather than a "missing file" failure, so a
    // brand-new deployment switches on its SECOND start instead of failing every start forever.
    if !jsonl.is_file() {
        let mut done = State::ended("complete", None, 0, 0);
        done.verified = true;
        // `count`/`index_sha` are still filled: the deletion rule's freshness check compares them
        // against the index, and a marker that left them empty would describe nothing — so a later
        // version could never delete the flat store this run's dual-writes then create.
        done.count = 0;
        done.index_sha = Some(crate::migration::ids_sha(std::iter::empty::<String>()));
        crate::migration::write(&dir, &done).ok();
        return;
    }
    let db = match crate::sqlite::open(&dir) {
        crate::sqlite::Open::Ok(db) => db,
        crate::sqlite::Open::FellBack(notice) => {
            crate::migration::write(&dir, &State::ended("failed", Some(notice), 0, total)).ok();
            return;
        }
    };
    // #314: a `vec0` table belonging to a width the store no longer has can only hurt — nothing
    // ranks in it, and the moment an insert names it the write fails on a dimension mismatch while
    // the store itself is fine. Pruned here, before the import, so a table left by an older build
    // (the `chunks_vec_6144` a bytes-vs-floats bug created) is gone by the time anything reads or
    // writes the dense side. Best effort: a prune that fails must not stop a migration that would
    // otherwise work, so the error is a notice and the import carries on.
    match db.prune_stale_vec_tables() {
        Ok(dropped) if dropped.is_empty() => {}
        Ok(dropped) => jack_provider::diag::emit(&format!(
            "jack: dynmem migration dropped {} stale vector table(s) at width(s) {dropped:?} — \
             no row in the store has that width",
            dropped.len()
        )),
        Err(err) => jack_provider::diag::emit(&format!(
            "jack: dynmem could not prune stale vector tables: {err}"
        )),
    }
    // The figure is written DURING the run, not only after it (#271): a 20-minute import that only
    // recorded `imported` at the end read as `0` throughout, so vitals could not tell a slow run
    // from a stalled one. Only the counters a watcher needs are refreshed per tick, so the run's
    // identity (`started_at`, `migrated_by`) survives the rewrites.
    let mut progress = State::running(total);
    let mut tick = |imported: usize| {
        progress.imported = imported;
        crate::migration::write(&dir, &progress).ok();
    };
    let imported = match crate::sqlite::migrate_from_jsonl_reporting(&db, &jsonl, &mut tick) {
        Ok((imported, _skipped)) => imported,
        Err(err) => {
            crate::migration::write(
                &dir,
                &State::ended(
                    "failed",
                    Some(format!("the import stopped: {err}")),
                    db.len().unwrap_or(0),
                    total,
                ),
            )
            .ok();
            return;
        }
    };
    // Requirement 3: nothing is trusted until the index is proven to mirror the store. A mismatch
    // keeps JSONL, records why, and is retried next start.
    match verify_parity(&dir, &db, &jsonl) {
        Ok(count) => {
            let mut done = State::ended("complete", None, imported, total);
            done.verified = true;
            done.count = count;
            done.index_sha = Some(crate::migration::ids_sha(
                db.rows()
                    .map(|rows| rows.into_iter().map(|(_, row)| row.id).collect::<Vec<_>>())
                    .unwrap_or_default(),
            ));
            crate::migration::write(&dir, &done).ok();
        }
        Err(reason) => {
            // `count` is recorded even though this marker is unverified: `ended` leaves it at 0, so
            // a failed gate used to read `count=0` beside `imported=1534` and the two figures could
            // not be told apart from "the import landed nothing". `count` is what the index really
            // holds, `imported` what this run inserted; equal figures with a mismatch mean the two
            // stores contain the same number of rows and the defect is elsewhere (a stale probe
            // copy, an id swapped for another), not a short import.
            let mut ended = State::ended("failed", Some(reason), imported, total);
            ended.count = db.len().unwrap_or(0);
            crate::migration::write(&dir, &ended).ok();
        }
    }
}

/// Rebuild the index from the flat store — the drift repair (#428), the same full reindex
/// `dynmem reindex` drives.
///
/// Not the additive [`crate::sqlite::migrate_from_jsonl`]: a drift can leave the index holding a row
/// the flat store does not (an index-only row, a line never written or lost), and only
/// [`crate::sqlite::reindex_from_jsonl`]'s `DELETE FROM chunks` drops it. The flat store is the
/// source of truth and is untouched.
///
/// Called with the migrator lock already held (both callers take it before reaching here). Every exit
/// writes a terminal marker: a success writes the verified marker a later open trusts, and a failure
/// keeps the drift reason so the next start retries the FULL rebuild rather than falling back to the
/// additive import.
/// Merge index-only rows back into the flat store before a drift rebuild (#534).
///
/// Returns how many rows were appended. A store with no index file is the fresh-install case and
/// answers `Ok(0)`; an index that will not open is an `Err`, because rebuilding over a store whose
/// index could not be read is the wipe this exists to prevent.
fn rescue_index_only_rows(dir: &Path, jsonl: &Path) -> std::io::Result<usize> {
    let rows = match crate::sqlite::index_only_rows(dir, jsonl) {
        Ok(rows) => rows,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(err),
    };
    if rows.is_empty() {
        return Ok(0);
    }
    let mut out = String::new();
    for row in &rows {
        out.push_str(&crate::sqlite::row_to_json(row));
        out.push('\n');
    }
    // One append under the store's own append discipline, so a session writing at the same moment
    // cannot interleave into the middle of a line. #386: born owner-only.
    let mut file = jack_config::open_private_append(jsonl)?;
    file.write_all(out.as_bytes())?;
    file.sync_all()?;
    Ok(rows.len())
}

/// The safety gate every rebuild of the derived index must pass before it wipes anything (#534):
///
/// * the index-only rows are merged back into the flat store, so the wipe cannot drop a memory that
///   only the index held; and
/// * the index itself is copied aside, so a repair that goes wrong is still recoverable.
///
/// `Err` is the operator-worded reason the rebuild must be REFUSED — a failed step refuses the
/// rebuild exactly as the other does, because the invariant is "nothing wiped without a backup" and
/// a wipe after a failed safety step is the #534 loss through a side door. BOTH callers go through
/// here — the drift rebuild and `jack dynmem reindex` — so the invariant has one implementation and
/// the command is no longer a second door around it.
fn prepare_rebuild(dir: &Path, jsonl: &Path) -> Result<(), String> {
    match rescue_index_only_rows(dir, jsonl) {
        Ok(rescued) if rescued > 0 => jack_provider::diag::emit(&format!(
            "jack: dynmem drift rebuild found {rescued} index-only row(s) with no line in \
             chunks.jsonl; they are being merged back into the store before the rebuild"
        )),
        Ok(_) => {}
        Err(err) => {
            return Err(format!(
                "the index-only rows could not be rescued, so the rebuild was refused rather \
                 than lose them: {err}"
            ))
        }
    }
    match crate::sqlite::backup_index(dir) {
        Ok(Some(path)) => jack_provider::diag::emit(&format!(
            "jack: dynmem index backed up to {} before the drift rebuild",
            path.display()
        )),
        Ok(None) => {}
        Err(err) => {
            return Err(format!(
                "the index could not be backed up, so the rebuild was refused rather than wipe \
                 the store without one: {err}"
            ))
        }
    }
    Ok(())
}

/// Rebuild the index from the flat store behind the same safety gate the drift rebuild uses
/// (#534), for `jack dynmem reindex`.
///
/// The command used to call [`crate::sqlite::reindex_from_jsonl`] directly, which is a
/// `DELETE FROM chunks` with neither the index-only rescue nor a backup: on a store whose verified
/// index is the write target, an operator running the repair deleted the newest rows with no copy
/// anywhere. Routing it here closes that second door.
///
/// # Errors
/// Propagates the rebuild's database failure, or the refusal reason when the gate's rescue or
/// backup step failed — the store is then left exactly as it was found.
pub fn reindex_safely(dir: &Path, jsonl: &Path) -> std::io::Result<crate::sqlite::ReindexReport> {
    prepare_rebuild(dir, jsonl).map_err(std::io::Error::other)?;
    crate::sqlite::reindex_from_jsonl(dir, jsonl)
}

fn run_rebuild(dir: &Path, jsonl: &Path, total: usize) {
    use crate::migration::State;
    crate::migration::write(dir, &State::running(total)).ok();
    // #534: a verified index is the WRITE target, so every chunk written since the switch exists
    // only there — the flat store is frozen at what the parity gate saw. A rebuild imports the flat
    // store and deletes everything else, so these rows have to go back into the store BEFORE the
    // wipe, or the memory is gone with no trace — and the index is backed up beside the rescue so a
    // repair that goes wrong is recoverable. Either step failing REFUSES the rebuild: rebuilding
    // when the rescue or the backup failed is the very loss those steps exist to prevent.
    if let Err(reason) = prepare_rebuild(dir, jsonl) {
        crate::migration::write(
            dir,
            &State::ended(
                "failed",
                Some(format!("{DRIFT_REASON_PREFIX}: {reason}")),
                0,
                total,
            ),
        )
        .ok();
        return;
    }
    let imported = match crate::sqlite::reindex_from_jsonl(dir, jsonl) {
        Ok(report) => report.imported,
        Err(err) => {
            // Kept as a drift failure so the next start retries the rebuild, not the additive
            // import — the additive one cannot drop the index-only rows a drift leaves behind.
            crate::migration::write(
                dir,
                &State::ended(
                    "failed",
                    Some(format!("{DRIFT_REASON_PREFIX}: the rebuild failed: {err}")),
                    0,
                    total,
                ),
            )
            .ok();
            return;
        }
    };
    let db = match crate::sqlite::open(dir) {
        crate::sqlite::Open::Ok(db) => db,
        crate::sqlite::Open::FellBack(notice) => {
            crate::migration::write(dir, &State::ended("failed", Some(notice), 0, total)).ok();
            return;
        }
    };
    // The same gate the migration closes on: the rebuild is not trusted until it is proven to mirror
    // the flat store, and only then does the marker say `verified`.
    match verify_parity(dir, &db, jsonl) {
        Ok(count) => {
            let mut done = State::ended("complete", None, imported, total);
            done.verified = true;
            done.count = count;
            done.index_sha = Some(crate::migration::ids_sha(
                db.rows()
                    .map(|rows| rows.into_iter().map(|(_, row)| row.id).collect::<Vec<_>>())
                    .unwrap_or_default(),
            ));
            crate::migration::write(dir, &done).ok();
            jack_provider::diag::emit(&format!(
                "jack: dynmem index rebuilt from chunks.jsonl after a drift ({imported} row(s)); \
                 reads may come from the index again"
            ));
        }
        Err(reason) => {
            crate::migration::write(
                dir,
                &State::ended(
                    "failed",
                    Some(format!(
                        "{DRIFT_REASON_PREFIX}: the rebuild did not verify: {reason}"
                    )),
                    imported,
                    total,
                ),
            )
            .ok();
        }
    }
}

/// Start the drift rebuild ([`run_rebuild`]) on its own thread, the way [`spawn_migration`] does: the
/// store comes back to the caller with its first turn free, and the turn never waits on a rebuild.
///
/// The caller has already demoted the marker to a `failed` reason carrying [`DRIFT_REASON_PREFIX`],
/// which is what tells [`run_migration`] to take the full rebuild on this thread and on every retry.
fn spawn_drift_reindex(dir: PathBuf) {
    let spawned = std::thread::Builder::new()
        .name("dynmem-drift-reindex".to_string())
        .spawn(move || run_migration(dir));
    if let Err(err) = spawned {
        crate::debug::emit(
            crate::debug::sink().as_deref(),
            &format!("[store] drift_reindex_thread_failed err={err}"),
        );
    }
}

/// How many query samples the parity probe replays, and the `k` it compares at.
const PARITY_SAMPLES: usize = 3;
const PARITY_K: usize = 5;
/// How many hits each side ranks before `PARITY_K` is compared — see the window note in
/// [`verify_parity_once`].
const PARITY_WINDOW: usize = PARITY_K * 4;
/// How many times a `parity mismatch` is re-probed before it is believed (see [`verify_parity`]).
const PARITY_ATTEMPTS: usize = 3;

/// Read-side failures are immediate; only the two races are worth another shot. Module-level so the
/// classification itself has a unit test — the historical bug was a classification one.
fn parity_retryable(reason: &str) -> bool {
    reason.starts_with("parity mismatch") || reason.starts_with("parity misrank")
}

/// Prove the index mirrors the flat store before reads may be switched to it.
///
/// Two halves, both required:
///
/// * **the id set and its count** — the index holds exactly the chunk ids the store holds;
/// * **a sample recall parity probe** — for up to [`PARITY_SAMPLES`] chunk texts, the same sparse
///   query at the same `k` returns the same hit ids in the same order from both. This slice keeps
///   ranking identical by design, so any difference is a real defect in the import and worth refusing.
///
/// A parity mismatch is retried a few times before it is believed. The block being verified is
/// still live: another session's dual-write lands a row in the index and the JSONL at two instants,
/// so a single-shot compare can catch the two stores either side of one write and read a genuine
/// agreement as a defect. A persistent mismatch is still refused — the retry only absorbs the race.
///
/// **Every parity failure retries, not just the id-set one.** Both halves race against the
/// dual-write, and a row landing mid-probe shifts the recall ranking as readily as the id set: it
/// can enter this probe's frozen copy, or the index, and push a sampled hit out of the top `k` on
/// one side only. Historically the classification was `reason.starts_with("parity mismatch")` while
/// the recall half prefixed its error `recall parity mismatch`, so the recall race was never retried
/// and a live store could fail the gate on the first shot alone.
///
/// Returns the index's row count on success.
fn verify_parity(dir: &Path, db: &crate::sqlite::Database, jsonl: &Path) -> Result<usize, String> {
    let mut last = String::new();
    for attempt in 0..PARITY_ATTEMPTS {
        match verify_parity_once(dir, db, jsonl) {
            Ok(count) => return Ok(count),
            Err(err) => {
                if !parity_retryable(&err) {
                    return Err(err);
                }
                last = err;
                if attempt + 1 < PARITY_ATTEMPTS {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
        }
    }
    Err(last)
}

/// Recompute the sparse score `search` ranked one hit by, so the gate can compare SCORES rather
/// than only id sequences (#531).
///
/// `search` answers in hits, not scores, so the value is re-derived: [`Bm25Query::new`] over the
/// store's own [`CorpusStats`], with `doc_len` from `stats.len` — the value the ranker passes on
/// both arms (see [`search_scoped`] and [`index_rank`]). Same expression, same order, so the value
/// is bit-identical to the one the ranker used. `stats.len` is index-aligned with `chunks`, and the
/// hit borrows its chunk out of that list, so the slot is found by pointer identity rather than a
/// second id lookup.
fn parity_hit_score(store: &VectorStore, bm25: &Bm25Query, hit: &SearchHit<'_>) -> f64 {
    let doc_len = store
        .chunks
        .iter()
        .position(|chunk| std::ptr::eq(chunk, hit.chunk))
        .and_then(|i| store.stats.len.get(i).copied())
        .unwrap_or(0);
    bm25.score(&hit.text, doc_len)
}

fn verify_parity_once(
    dir: &Path,
    db: &crate::sqlite::Database,
    jsonl: &Path,
) -> Result<usize, String> {
    // The frozen copy is taken first and BOTH halves read it. The block is dual-written from the
    // start of the run, so the live file can gain a row while this check runs — a row that is
    // (correctly) in both stores, but which the id-set compare would still read as "one extra in the
    // store" if it read the live file. Copying first and using the copy for the id set as well as the
    // probe keeps the two halves one instant; `verify_parity` retries the residual race.
    let copy = dir.join(format!(".migration-probe-{}", std::process::id()));
    std::fs::copy(jsonl, &copy).map_err(|e| format!("the probe copy failed: {e}"))?;
    let index_ids: Vec<String> = match db.rows() {
        Ok(rows) => rows.into_iter().map(|(_, row)| row.id).collect(),
        Err(err) => {
            let _ = std::fs::remove_file(&copy);
            return Err(format!(
                "the index could not be read for verification: {err}"
            ));
        }
    };
    let mut sorted_index = index_ids.clone();
    sorted_index.sort_unstable();
    let mut sorted_jsonl = match crate::migration::jsonl_ids(&copy) {
        Ok(ids) => ids,
        Err(err) => {
            let _ = std::fs::remove_file(&copy);
            return Err(format!("chunks.jsonl is unreadable: {err}"));
        }
    };
    sorted_jsonl.sort_unstable();
    if sorted_index != sorted_jsonl {
        let _ = std::fs::remove_file(&copy);
        return Err(format!(
            "parity mismatch: the index holds {} id(s), the store {} — {} missing, {} extra",
            sorted_index.len(),
            sorted_jsonl.len(),
            sorted_jsonl
                .iter()
                .filter(|id| sorted_index.binary_search(id).is_err())
                .count(),
            sorted_index
                .iter()
                .filter(|id| sorted_jsonl.binary_search(id).is_err())
                .count(),
        ));
    }
    // The recall half, over the SAME frozen copy the id set was taken from — one instant, so a row
    // dual-written while this runs cannot make the two halves disagree with each other.
    let mut flat = VectorStore {
        dir: dir.to_path_buf(),
        file: copy.clone(),
        chunks: Vec::new(),
        stats: CorpusStats::new(),
        db: None,
        by_rowid: HashMap::new(),
        reads_from_index: false,
    };
    flat.load_from_jsonl();
    let mut indexed = VectorStore {
        dir: dir.to_path_buf(),
        file: copy.clone(),
        chunks: Vec::new(),
        stats: CorpusStats::new(),
        db: Some(db.clone()),
        by_rowid: HashMap::new(),
        reads_from_index: true,
    };
    let loaded = indexed.load_from(db);
    if let Err(err) = loaded {
        let _ = std::fs::remove_file(&copy);
        return Err(format!(
            "the index could not be loaded for verification: {err}"
        ));
    }
    let queries: Vec<String> = flat
        .chunks
        .iter()
        .filter_map(|chunk| flat.text(chunk).map(Cow::into_owned))
        .filter(|text| !text.trim().is_empty())
        .take(PARITY_SAMPLES)
        .map(|text| text.chars().take(120).collect())
        .collect();
    let mut outcome = Ok(index_ids.len());
    for query in queries {
        // Rank a window wide enough that a chunk which entered the block mid-probe — and so is
        // eligible for the top `k` on one side but not yet the other — does not on its own read as
        // a ranking defect. Ranking is then judged on the WINDOW, the short-list the two stores
        // agree on, and the two failures are named apart:
        //
        // * a sampled hit the index cannot produce at all is `missing` — the import lost a row,
        //   which is a different bug from a ranking one and must not be reported as it;
        // * a hit both stores hold but place differently is `misrank` — and only when it crossed
        //   the top-`k` line, since a swap at position 7 is not a parity break for `k = 5`.
        // Both sides through the REAL recall path (#314): the probe used to call a gate-only
        // variant of the index side, so a fix that lived only in the probe could make parity pass
        // while live SQLite recall still ranked differently — the gate would then hide the very
        // difference it exists to catch. Same entry point on both stores, same `None` query.
        let indexed_hits = search(&indexed, None, &query, PARITY_WINDOW);
        let flat_hits = search(&flat, None, &query, PARITY_WINDOW);
        let ranked: Vec<String> = indexed_hits.iter().map(|h| h.id().to_string()).collect();
        let got: Vec<String> = ranked.iter().take(PARITY_K).cloned().collect();
        let want: Vec<String> = flat_hits
            .iter()
            .take(PARITY_K)
            .map(|h| h.id().to_string())
            .collect();
        // Store order is the expectation: every store hit must be ranked by the index.
        let Some(missing) = want.iter().find(|id| !ranked.contains(id)) else {
            if got == want {
                continue;
            }
            // #531: the gate exists to catch the #314 defect — two stores ranking with DIFFERENT
            // SCORERS, which moves a hit because its SCORE differs. A swap between two hits the
            // ranker scored EXACTLY EQUAL is not that: `order_desc` is stable on ties, so a tie is
            // broken by candidate order, and the two stores hold their chunks in different orders
            // after a rescue-and-rebuild (the rescued index-only row is APPENDED to chunks.jsonl
            // while #535 keeps its rowid in the index). So the two top-`k` are compared as ID →
            // SCORE maps, not as id sequences: the SET must match (a different hit in the top `k`
            // is a misrank, tie or not), and every id both sides rank must carry the SAME score
            // (a swap among equal scores is a reorder, a swap of unequal scores is the defect).
            // Only the top `k` is compared, exactly where the id compare looked — a reorder below
            // the `k` line is the window's business, not a parity break for `k`. Each side is
            // scored for its own hits with the same `Bm25Query` constructor the ranker uses and the
            // `doc_len` its own ranker passed, so "equal" is bit-for-bit: no tolerance is being
            // widened, and a real scorer difference is still a misrank.
            let index_bm25 = Bm25Query::new(&query, &indexed.stats, BM25_K1, BM25_B);
            let store_bm25 = Bm25Query::new(&query, &flat.stats, BM25_K1, BM25_B);
            let index_scores: HashMap<&str, f64> = indexed_hits
                .iter()
                .take(PARITY_K)
                .map(|h| (h.id(), parity_hit_score(&indexed, &index_bm25, h)))
                .collect();
            let store_scores: HashMap<&str, f64> = flat_hits
                .iter()
                .take(PARITY_K)
                .map(|h| (h.id(), parity_hit_score(&flat, &store_bm25, h)))
                .collect();
            let tied = index_scores.len() == store_scores.len()
                && index_scores
                    .iter()
                    .all(|(id, score)| store_scores.get(id) == Some(score));
            if tied {
                continue;
            }
            outcome = Err(format!(
                "parity misrank for {query:?}: index {got:?}, store {want:?}"
            ));
            break;
        };
        outcome = Err(format!(
            "parity mismatch: recall missing {missing:?} from the index for {query:?}: \
             index {got:?}, store {want:?}"
        ));
        break;
    }
    let _ = std::fs::remove_file(&copy);
    outcome
}

/// Requirement 4: drop the flat store once a LATER version finds a verified marker — rename
/// `chunks.jsonl` to `chunks.jsonl.bak` on the first such start, and delete the `.bak` on the start
/// after that. When the JSONL is already gone, only the second half applies.
///
/// The marker's `count` and `index_sha` are re-checked against the index itself ("fresh") because a
/// verified marker describes the index its run wrote, not any index that later replaced it: a
/// `reindex` or a downgrade can leave the marker standing beside different rows. Deleting the flat
/// store under an index that is not the one verified is the only unrecoverable mistake available
/// here, so it is a gate rather than a check.
fn maybe_remove_flat_store(dir: &Path) {
    let bak = dir.join(crate::migration::JSONL_BAK);
    let has_jsonl = dir.join(crate::migration::JSONL_FILE).is_file();
    if !has_jsonl && !bak.exists() {
        return;
    }
    if !crate::migration::should_remove_jsonl(dir) {
        return;
    }
    let Some(state) = crate::migration::read(dir) else {
        return;
    };
    // Freshness: the index must still be the one the marker verified.
    match crate::sqlite::open(dir) {
        crate::sqlite::Open::Ok(db) => {
            let fresh = db.len().is_ok_and(|len| len == state.count)
                && db.rows().is_ok_and(|rows| {
                    state.index_sha.as_deref()
                        == Some(
                            crate::migration::ids_sha(rows.into_iter().map(|(_, r)| r.id)).as_str(),
                        )
                });
            if !fresh {
                return;
            }
        }
        crate::sqlite::Open::FellBack(err) => {
            crate::debug::emit(
                crate::debug::sink().as_deref(),
                &format!("[store] jsonl_remove_skipped index_unusable err={err}"),
            );
            return;
        }
    }
    // A JSONL that is already gone cannot be renamed; the `.bak` from that rename is just completed
    // now. `remove_flat_store` does both in one step and reports which half it did.
    if !has_jsonl {
        let outcome = if std::fs::remove_file(&bak).is_ok() {
            crate::migration::RemoveOutcome::DeletedAfterRename
        } else {
            crate::migration::RemoveOutcome::Failed("the .bak could not be removed".to_string())
        };
        report_removal(outcome);
        return;
    }
    report_removal(crate::migration::remove_flat_store(dir));
}

/// The reason prefix a drift demotion carries, so a LATER start knows to retry with the FULL reindex
/// rather than the additive migration (#428).
///
/// The additive `migrate_from_jsonl` can add the rows the flat store gained, but it can never drop a
/// row the index holds and the flat store does not — so a drift this prefix records must be repaired
/// by [`crate::sqlite::reindex_from_jsonl`] every time it is retried, not just on the open that first
/// noticed it.
const DRIFT_REASON_PREFIX: &str = "the flat store drifted from the index";

/// Whether the flat store no longer answers to the identity a verified marker recorded (#428).
///
/// The marker's `count` and `index_sha` are the identity the parity gate proved for `chunks.jsonl`
/// when the index was verified — the same two-hop comparison [`maybe_remove_flat_store`] makes
/// against the index. The flat store is append-only and the source of truth, so any later
/// divergence means the index the marker describes is stale: serving it would miss the newer rows,
/// and (because reads come from the index) new writes would stop landing in the jsonl at all.
///
/// `None` when the flat store still answers to the marker, or when there is no flat store to compare
/// (a fresh install, or one whose jsonl an earlier version already retired). An unreadable jsonl is
/// `None` too: that is a fail-open fall-back to JSONL reads, not a reason to demote a verified
/// marker.
fn flat_store_drifted(dir: &Path, state: &crate::migration::State) -> Option<String> {
    let jsonl = crate::migration::jsonl_path(dir);
    if !jsonl.is_file() {
        return None;
    }
    let Ok(ids) = crate::migration::jsonl_ids(&jsonl) else {
        return None;
    };
    // The cheap half first: a count that already disagrees needs no hash.
    if ids.len() != state.count {
        return Some(format!(
            "{DRIFT_REASON_PREFIX}: chunks.jsonl holds {} chunk(s) and the marker recorded {}",
            ids.len(),
            state.count
        ));
    }
    let sha = crate::migration::ids_sha(ids);
    if state.index_sha.as_deref() != Some(sha.as_str()) {
        return Some(format!(
            "{DRIFT_REASON_PREFIX}: chunks.jsonl's chunk ids are not the ones the marker recorded"
        ));
    }
    None
}

/// One parity probe: the same text ranked at [`PARITY_K`] from both stores (#314).
pub struct StatusProbe {
    /// The query text, taken from the store itself so it is a real one.
    pub query: String,
    /// What the index ranked.
    pub index: Vec<String>,
    /// The sparse score each index hit carried, aligned with [`StatusProbe::index`] (#531).
    pub index_scores: Vec<f64>,
    /// What the flat store ranked.
    pub store: Vec<String>,
    /// The sparse score each store hit carried, aligned with [`StatusProbe::store`] (#531).
    pub store_scores: Vec<f64>,
}

impl StatusProbe {
    /// Whether the two agree exactly — same ids, same order.
    ///
    /// #531: a swap between two hits the ranker scored EXACTLY EQUAL is not a disagreement. Ties are
    /// broken by candidate order, and the two stores hold their chunks in different orders after a
    /// rescue-and-rebuild — so, as the parity gate does, this compares ID → SCORE: the id set must
    /// match, and every shared id must carry the same score. This keeps the probe and the gate on
    /// one definition of "same ranking"; before the tie fix a rescued store reported unhealthy
    /// although its rebuild had verified.
    #[must_use]
    pub fn agrees(&self) -> bool {
        if self.index == self.store {
            return true;
        }
        if self.index.len() != self.store.len()
            || self.index_scores.len() != self.index.len()
            || self.store_scores.len() != self.store.len()
        {
            return false;
        }
        let index_scores: HashMap<&str, f64> = self
            .index
            .iter()
            .map(String::as_str)
            .zip(self.index_scores.iter().copied())
            .collect();
        index_scores.len() == self.store.len()
            && self
                .store
                .iter()
                .zip(self.store_scores.iter())
                .all(|(id, score)| index_scores.get(id.as_str()) == Some(score))
    }
}

/// The operator-facing answer to "may this store be switched to SQLite" (#314).
///
/// Nothing in [`index_status`] opens the index for write or creates anything: a check that changes
/// what it measures cannot be run to find out what state a store is in. Every field is `Option` or
/// empty until it is measured, so "the index is missing" stays distinguishable from "the index is
/// empty".
#[derive(Default)]
pub struct IndexStatus {
    /// Whether an index file exists at all.
    pub index_exists: bool,
    /// Rows in the index, when it could be read.
    pub index_rows: Option<usize>,
    /// Ids in the **effective** store (last write per id wins), when it could be read.
    pub store_rows: Option<usize>,
    /// Sampled store ids the index does not hold — the import lost them.
    pub missing_from_index: Vec<String>,
    /// Index ids the store does not hold — the index invented them.
    pub extra_in_index: Vec<String>,
    /// Vectors the dense side has stored.
    pub vectors_stored: Option<usize>,
    /// Store rows that carry a vector, so a lag can be sized.
    pub vectors_expected: Option<usize>,
    /// The probes, empty when the store could not be read.
    pub probes: Vec<StatusProbe>,
    /// Why the index or store could not be read, when that happened.
    pub error: Option<String>,
}

impl IndexStatus {
    /// Every measured signal passes: the id sets agree, every probe agrees, and the dense side has a
    /// vector for every row that carries one.
    ///
    /// Deliberately strict about the probes — there is no "mostly" here. One disagreeing probe is a
    /// store to investigate before switching, which is the whole point of the command.
    #[must_use]
    pub fn is_healthy(&self) -> bool {
        self.error.is_none()
            && self.index_exists
            && self.missing_from_index.is_empty()
            && self.extra_in_index.is_empty()
            && !self.probes.is_empty()
            && self.probes.iter().all(StatusProbe::agrees)
            && self.vectors_stored == self.vectors_expected
    }
}

/// Measure a store for the rollout decision (#314): the marker, the id sets either way, the vector
/// lag, and [`PARITY_K`]-deep recall parity over recent real queries.
///
/// Read-only throughout — the index is opened with [`crate::sqlite::open_read_only`], and the store
/// is read through a copy-free load. Never calls `prepare`, so no schema is applied and no directory
/// is created. Recency comes from the index's own `created_at`, newest first, so the probes are the
/// rows a session would actually query.
#[must_use]
pub fn index_status(dir: impl AsRef<Path>) -> IndexStatus {
    const STATUS_PROBES: usize = 5;
    let dir = dir.as_ref().to_path_buf();
    let mut out = IndexStatus::default();
    // The flat store is `chunks.jsonl` until the migration is verified, and `chunks.jsonl.bak` after
    // — the verified path RENAMES it (the `.bak` is removed only on a later start). Comparing against
    // the live name alone would therefore report "no store" for exactly the healthy post-rollout case
    // this command exists to confirm.
    let live = crate::migration::jsonl_path(&dir);
    let jsonl = if live.is_file() {
        live
    } else {
        dir.join(crate::migration::JSONL_BAK)
    };
    let Ok(mut store_ids) = crate::migration::jsonl_ids(&jsonl) else {
        out.error = Some(format!(
            "the flat store could not be read at {} — a fresh store has no ids to compare",
            jsonl.display()
        ));
        return out;
    };
    store_ids.sort_unstable();
    out.store_rows = Some(store_ids.len());
    let Some(db) = crate::sqlite::open_read_only(&dir) else {
        out.error = Some(format!(
            "no index at {} — nothing has migrated yet",
            crate::sqlite::index_path(&dir).display()
        ));
        return out;
    };
    out.index_exists = true;
    let rows = match db.rows() {
        Ok(rows) => rows,
        Err(err) => {
            out.error = Some(format!("the index could not be read: {err}"));
            return out;
        }
    };
    let mut index_ids: Vec<String> = rows.iter().map(|(_, r)| r.id.clone()).collect();
    index_ids.sort_unstable();
    out.index_rows = Some(index_ids.len());
    out.vectors_stored = db.dense_len().ok();
    out.vectors_expected = Some(
        rows.iter()
            .filter(|(_, r)| r.vec_dim.is_some_and(|d| d > 0))
            .count(),
    );
    out.missing_from_index = store_ids
        .iter()
        .filter(|id| index_ids.binary_search(id).is_err())
        .cloned()
        .collect();
    out.extra_in_index = index_ids
        .iter()
        .filter(|id| store_ids.binary_search(id).is_err())
        .cloned()
        .collect();
    // The probes: newest store texts. Both sides rank the same query at the same `k`, off a full
    // load of each, so a difference is a difference and not a nomination strategy.
    let mut flat = VectorStore {
        dir: dir.clone(),
        file: jsonl.clone(),
        chunks: Vec::new(),
        stats: CorpusStats::new(),
        db: None,
        by_rowid: HashMap::new(),
        reads_from_index: false,
    };
    flat.load_from_jsonl();
    let mut indexed = VectorStore {
        dir: dir.clone(),
        file: jsonl,
        chunks: Vec::new(),
        stats: CorpusStats::new(),
        db: Some(db.clone()),
        by_rowid: HashMap::new(),
        reads_from_index: true,
    };
    if let Err(err) = indexed.load_from(&db) {
        out.error = Some(format!("the index could not be loaded: {err}"));
        return out;
    }
    let mut recent = rows;
    recent.sort_by_key(|(_, r)| std::cmp::Reverse(r.created_at));
    // Text by id off the flat side, so the probe ranks a real string rather than a re-read.
    let mut text_by_id: HashMap<&str, String> = HashMap::new();
    for chunk in &flat.chunks {
        if let Some(text) = flat.text(chunk) {
            if !text.trim().is_empty() {
                text_by_id.insert(chunk.id.as_str(), text.into_owned());
            }
        }
    }
    for (_, row) in recent {
        if out.probes.len() >= STATUS_PROBES {
            break;
        }
        let Some(text) = text_by_id.get(row.id.as_str()) else {
            continue;
        };
        let query: String = text.chars().take(120).collect();
        let index_bm25 = Bm25Query::new(&query, &indexed.stats, BM25_K1, BM25_B);
        let store_bm25 = Bm25Query::new(&query, &flat.stats, BM25_K1, BM25_B);
        let index_hits = search(&indexed, None, &query, PARITY_K);
        let store_hits = search(&flat, None, &query, PARITY_K);
        let index_scores: Vec<f64> = index_hits
            .iter()
            .map(|h| parity_hit_score(&indexed, &index_bm25, h))
            .collect();
        let store_scores: Vec<f64> = store_hits
            .iter()
            .map(|h| parity_hit_score(&flat, &store_bm25, h))
            .collect();
        out.probes.push(StatusProbe {
            index: index_hits.iter().map(|h| h.id().to_string()).collect(),
            index_scores,
            store: store_hits.iter().map(|h| h.id().to_string()).collect(),
            store_scores,
            query,
        });
    }
    out
}

/// The one notice per removal outcome.
fn report_removal(outcome: crate::migration::RemoveOutcome) {
    use crate::migration::RemoveOutcome;
    match outcome {
        RemoveOutcome::Renamed => jack_provider::diag::emit(
            "jack: the dynmem index is verified; chunks.jsonl renamed to chunks.jsonl.bak \
             (removed on a later start)",
        ),
        RemoveOutcome::DeletedAfterRename => jack_provider::diag::emit(
            "jack: the dynmem index is verified; the superseded chunks.jsonl.bak was removed",
        ),
        RemoveOutcome::Failed(err) => crate::debug::emit(
            crate::debug::sink().as_deref(),
            &format!("[store] jsonl_remove_failed err={err}"),
        ),
    }
}

impl VectorStore {
    /// #861: fill the resident index from the SQLite store. Text is addressed by rowid, so nothing
    /// proportional to the text is retained here either.
    fn load_from(&mut self, db: &crate::sqlite::Database) -> std::io::Result<()> {
        let rows = db.rows()?;
        let mut metas = MetaInterner::new();
        let mut ids = IdIndex::default();
        let mut superseded: usize = 0;
        for (rowid, row) in rows {
            let chunk = Chunk {
                id: row.id,
                text: ChunkText::Rowid(rowid),
                vec: crate::sqlite::decode_vec(&row.vec),
                model: row.model,
                producer: row.producer,
                meta: row
                    .meta
                    .as_deref()
                    .and_then(|m| serde_json::from_str::<Value>(m).ok())
                    .map(|m| metas.intern(m)),
            };
            match ids.claim(&chunk.id, self.chunks.len(), &self.chunks) {
                Some(held) => {
                    superseded += 1;
                    let old_text = self
                        .text(&self.chunks[held])
                        .unwrap_or_default()
                        .into_owned();
                    self.stats.replace_doc(held, &old_text, &row.text);
                    self.chunks[held] = chunk;
                    // Re-point the superseded row's own key: its rowid is the one this row now
                    // carries. A stale entry for the old rowid would resolve to a row whose
                    // locator no longer reads it.
                    self.by_rowid.retain(|_, idx| *idx != held);
                    self.by_rowid.insert(rowid, held);
                }
                None => {
                    self.stats.add_doc(&row.text);
                    self.by_rowid.insert(rowid, self.chunks.len());
                    self.chunks.push(chunk);
                }
            }
        }
        if superseded > 0 {
            crate::debug::emit(
                crate::debug::sink().as_deref(),
                &format!("[store] superseded_rows={superseded}"),
            );
        }
        Ok(())
    }

    /// #861: the JSONL load, unchanged — the body of the old `open_vector_store` past the struct.
    fn load_from_jsonl(&mut self) {
        let file = self.file.clone();
        self.load_from_jsonl_file(&file);
    }

    /// [`load_from_jsonl`](Self::load_from_jsonl) over an explicit `path`.
    ///
    /// The parity probe (#252) reads the flat store one last time at its *new* end, and by then the
    /// block it is holding is being dual-written: a read of `self.file` would see rows appended
    /// after the import and a genuine id-set difference would read as a mismatch. The probe points
    /// this at a frozen copy instead. Locators are byte ranges into `path`, so a probe store must
    /// only ever be searched and dropped, never written through.
    fn load_from_jsonl_file(&mut self, file: &Path) {
        if let Ok(f) = std::fs::File::open(file) {
            let mut reader = std::io::BufReader::new(f);
            // #428: one read handle for the whole pass, so superseding a row with on-disk text is a
            // seek+read on an already-open file rather than a fresh `File::open` per row (the
            // `read_range` form a single-chunk accessor uses). Same shape as a multi-candidate query.
            let mut text_handle = std::fs::File::open(file).ok();
            let mut line = String::new();
            // #574 residual: one interner for the whole load, so rows that repeat the same metadata share
            // one tree instead of parsing ~770 B of it each.
            let mut metas = MetaInterner::new();
            // #706: id → row, so a repeated line supersedes instead of appending a second row.
            let mut ids = IdIndex::default();
            let mut superseded: usize = 0;
            // The byte offset of the line about to be read. A line's contents begin at `line_start`
            // plus however much leading whitespace `trim` removes, which is what makes the recorded
            // range address the text field and not the indentation before it.
            let mut line_start: u64 = 0;
            loop {
                line.clear();
                // A read error ends the load: the contract is fail-open, so whatever parsed so far is
                // kept rather than the store failing to open.
                let read = match std::io::BufRead::read_line(&mut reader, &mut line) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(_) => break,
                };
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    let indent = line.len() - line.trim_start().len();
                    let row_start = line_start + indent as u64;
                    if let Some((chunk, text)) = parse_row(trimmed, row_start, &mut metas) {
                        match ids.claim(&chunk.id, self.chunks.len(), &self.chunks) {
                            // The later line wins. The row keeps its position, so nothing index-aligned
                            // has to be rebuilt; only the statistics move to the surviving text.
                            Some(held) => {
                                superseded += 1;
                                let old_text =
                                    chunk_text_of(self, held, &mut text_handle).unwrap_or_default();
                                self.stats.replace_doc(held, &old_text, &text);
                                self.chunks[held] = chunk;
                            }
                            None => {
                                self.stats.add_doc(&text);
                                self.chunks.push(chunk);
                            }
                        }
                    }
                    // else: skip a corrupt line — never let the store fail to open.
                }
                line_start += read as u64;
            }
            if superseded > 0 {
                crate::debug::emit(
                    crate::debug::sink().as_deref(),
                    &format!("[store] superseded_rows={superseded}"),
                );
            }
        }
        // #227: make legacy (NULL-namespace) rows VISIBLE at open, not inferred later. The rows stay
        // wildcards; nothing is relabelled. The sink is a file or nothing (#225), so this is a no-op
        // unless the operator enabled the debug file.
        let unnamespaced = unnamespaced_rows(self);
        if unnamespaced > 0 {
            crate::debug::emit(
                crate::debug::sink().as_deref(),
                &format!("[store] unnamespaced_rows={unnamespaced}"),
            );
        }
    }
}

/// Parse one trimmed line into a [`Chunk`] whose text is a locator, plus that text as a **borrow of
/// the line buffer** so the caller can feed the corpus statistics without copying it, or `None` for a
/// corrupt row.
///
/// `row_start` is the line's first content byte in the file, so a borrowed text's offset is
/// `row_start + (its position in the line)`.
///
/// The returned text carries the buffer's lifetime, not the chunk's: the caller uses it immediately
/// (one [`CorpusStats::add_doc`] or [`CorpusStats::replace_doc`] call) and then drops it with the
/// buffer. That is what keeps the load off the #574 allocation path — the returned `Cow` borrows in
/// the common case and only the JSON-escaped minority needs an owned copy.
fn parse_row<'a>(
    line: &'a str,
    row_start: u64,
    metas: &mut MetaInterner,
) -> Option<(Chunk, Cow<'a, str>)> {
    let row: Row<'a> = serde_json::from_str(line).ok()?;
    let (text, stats_text) = match row.text {
        // No unescaping happened: the decoded text IS the bytes at this position in the line, so
        // record its range and let the bytes go with the buffer. `u32` is ample for one chunk
        // (a 4 GiB single chunk is not a transcript turn); a longer one falls back to resident text
        // rather than a wrong offset.
        Cow::Borrowed(borrowed) => {
            let offset_in_line = borrowed.as_ptr() as usize - line.as_ptr() as usize;
            // Guard the arithmetic rather than trust it: a borrow that somehow does not point into
            // the line would otherwise record an offset into the wrong part of the file.
            match (
                line.get(offset_in_line..offset_in_line + borrowed.len()),
                u32::try_from(borrowed.len()),
            ) {
                (Some(found), Ok(len)) if found == borrowed => (
                    ChunkText::OnDisk {
                        off: row_start + offset_in_line as u64,
                        len,
                    },
                    Cow::Borrowed(borrowed),
                ),
                _ => (
                    ChunkText::Resident(borrowed.to_string()),
                    Cow::Owned(borrowed.to_string()),
                ),
            }
        }
        // Escaped text is longer on disk than decoded, so no `(offset, len)` describes it. Keep the
        // decoded string: exact, and the only rows it touches are ones containing a character JSON
        // must escape. This is the one arm that copies, and only because the chunk must own bytes
        // the line buffer cannot outlive.
        Cow::Owned(owned) => (
            ChunkText::Resident(owned.clone()),
            Cow::Owned(owned.clone()),
        ),
    };
    let chunk = Chunk {
        id: row.id.into_owned(),
        text,
        vec: row.vec,
        model: row.model.map(str::to_string),
        producer: row.producer.map(str::to_string),
        meta: row.meta.map(|m| metas.intern(m)),
    };
    Some((chunk, stats_text))
}

/// The text the statistics currently hold for the chunk at `index` — used to move a superseded row's
/// contribution across to the surviving text (#706). `None` when the chunk's bytes cannot be read
/// back, in which case the supersede still lands and only the statistics under-count.
///
/// #428: `handle` is a caller-owned read handle for the store file. A load that supersedes many rows
/// shares one handle for the whole pass (see [`load_from_jsonl_file`](VectorStore::load_from_jsonl_file))
/// the same way a multi-candidate query does ([`read_at`]) — the fresh `File::open` in [`read_range`]
/// is the per-row cost, not the read, and a 22k-supersede store paid it 12k times.
fn chunk_text_of(
    store: &VectorStore,
    index: usize,
    handle: &mut Option<std::fs::File>,
) -> Option<String> {
    let chunk = store.chunks.get(index)?;
    if let ChunkText::OnDisk { off, len } = &chunk.text {
        if let Some(file) = handle.as_mut() {
            if let Some(text) = read_at(file, *off, *len) {
                return Some(text);
            }
        }
    }
    store.text(chunk).map(Cow::into_owned)
}

/// Append one chunk to memory and disk (durable + recallable next turn). Dedupes by id.
///
/// Returns the write result so a caller can decide; the in-memory push happens regardless **of an
/// I/O error**, so a read-only store still recalls for the current session. Fail-open callers
/// ignore the error. (A *refused* chunk, below, is not pushed at all.)
///
/// **#227:** a vector whose producing model is unrecorded is refused rather than persisted — an
/// unattributable vector is exactly the silent corruption this store must not accept. A chunk
/// with no vector (the sparse-only path) is unaffected.
///
/// #574: `chunk`'s text is written and then **replaced by the byte range it was written at**, so a
/// chunk written this turn is recalled without re-reading the file and without staying resident.
///
/// # Errors
/// Propagates any I/O error from appending to the JSONL file, and returns
/// [`std::io::ErrorKind::InvalidInput`] for a non-empty [`Chunk::vec`] with no [`Chunk::model`].
pub fn add_chunk(store: &mut VectorStore, mut chunk: Chunk) -> std::io::Result<()> {
    // #475: record WHICH endpoint wrote this vector before the name is canonicalised — the
    // namespace is shared so both embedders serve one recall, but the provenance stays separable.
    // A caller that already set it (a reload, a test) is not overwritten.
    if chunk.producer.is_none() {
        chunk.producer = chunk.model.clone();
    }
    chunk.model = canonical_or_null(chunk.model);
    if !chunk.vec.is_empty() && chunk.model.is_none() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "#227: refusing to persist a vector with no producing model",
        ));
    }
    if store.chunks.iter().any(|c| c.id == chunk.id) {
        return Ok(());
    }
    // The bytes to write. A chunk that came back from the store has no in-hand text (its bytes are
    // already in the file) — re-appending would duplicate the row, so it is a caller error.
    let Some(text) = chunk.text().map(str::to_string) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "#574: refusing to append a chunk whose text is already on disk",
        ));
    };
    // #861: the row goes to whichever backend this store opened. Only the locator differs between
    // them — a `rowid` for sqlite, a byte range for JSONL — so the chunk shape, the statistics and
    // the in-memory push below are identical.
    //
    // #252 adds the third case: an index that is open but not yet READ. Requirement 4 wants the row
    // in both stores then, and the locator must stay the JSONL one because the JSONL is still what
    // recall reads. The index copy is best-effort — the row is already durable in the JSONL, so a
    // failed index write must not fail the turn; the migration's parity gate refuses to switch if
    // the two ever disagree.
    chunk.text = match store.db.as_ref() {
        Some(db) if !store.reads_from_index => {
            let locator = write_row(
                store,
                &chunk.id,
                &text,
                &chunk.vec,
                chunk.model.as_deref(),
                chunk.producer.as_deref(),
                chunk.meta.as_deref(),
            )?;
            if let Err(err) = db.insert_chunk(
                &chunk.id,
                &text,
                &chunk.vec,
                chunk.model.as_deref(),
                chunk.producer.as_deref(),
                chunk.meta.as_deref(),
            ) {
                crate::debug::emit(
                    crate::debug::sink().as_deref(),
                    &format!("[store] dual_write_failed id={} err={err}", chunk.id),
                );
            }
            locator
        }
        Some(db) => {
            let rowid = db.insert_chunk(
                &chunk.id,
                &text,
                &chunk.vec,
                chunk.model.as_deref(),
                chunk.producer.as_deref(),
                chunk.meta.as_deref(),
            )?;
            ChunkText::Rowid(rowid)
        }
        None => write_row(
            store,
            &chunk.id,
            &text,
            &chunk.vec,
            chunk.model.as_deref(),
            chunk.producer.as_deref(),
            chunk.meta.as_deref(),
        )?,
    };
    store.stats.add_doc(&text);
    if let Some(rowid) = chunk.rowid_of() {
        store.by_rowid.insert(rowid, store.chunks.len());
    }
    store.chunks.push(chunk);
    Ok(())
}

/// Give the chunk `id` a vector — the **write path a backfill uses** to supersede a row that was
/// stored sparse-only (#706).
///
/// A vector-less row (every `DynmemStore::record` writes one: the sparse-only path) can be embedded
/// later, off the turn's critical path, but the row is already in the file. Rewriting the file in
/// place would mean a whole-store copy per row; instead this **appends a superseding line** and the
/// loader's last-wins dedupe ([`open_vector_store`]) collapses the two at the next open — the same
/// row position, the surviving line's vector, the text's statistics untouched.
///
/// `model` is the model that produced `vec`, as the embedder reported it; it is canonicalised like
/// [`add_chunk`]'s, and the name as supplied is kept as [`Chunk::producer`] (#475 provenance). Moving
/// a row to a new namespace is the point here and is **not** the silent relabel #227 forbids: the
/// vector was re-produced by that model, so the namespace describes it truthfully. A row that already
/// carries a vector is re-pointed, not duplicated — a re-embed supersedes the old vector.
///
/// Returns `Ok(false)` when there is no row with that id **and the backend cannot create one**: a
/// backfill runs off the turn path against a store that may have moved on, so a missing row in the
/// JSONL is a no-op rather than a failure. On a store that reads from the index a row the index has
/// lost is **re-inserted** instead (#289) — the index is the store there, so "absent from the index"
/// is not "absent", and the vector has already been paid for by an embed round trip. The in-memory
/// index is updated in the same call, so the new vector is recallable immediately, not only at the
/// next open.
///
/// # Errors
/// Propagates any I/O error from appending to the JSONL file; returns
/// [`std::io::ErrorKind::InvalidInput`] for an empty `vec`, a blank `model` (an unattributable
/// vector, #227), or — on a backend that must repeat the text — a row whose text cannot be read
/// back, because there is nothing to re-emit for it and a row without its text would corrupt the
/// store.
pub fn set_vector(
    store: &mut VectorStore,
    id: &str,
    vec: &[f32],
    model: &str,
) -> std::io::Result<bool> {
    if vec.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "#706: refusing to set an empty vector",
        ));
    }
    let Some(namespace) = canonical_or_null(Some(model.to_string())) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "#227: refusing to persist a vector with no producing model",
        ));
    };
    let Some(index) = store.chunks.iter().position(|c| c.id == id) else {
        // #289: a store that reads from the index has no flat file to fall back on — the index *is*
        // the row storage, and its `text` may legitimately be empty. So an id it lacks is a row to
        // create rather than a row that is gone, and the vector (already paid for by an embed round
        // trip) must not be dropped. On the JSONL the text lives in a line that is gone and nothing
        // can be rebuilt from a vector alone, so `Ok(false)` stands there.
        let Some(db) = store.db.clone().filter(|_| store.reads_from_index) else {
            return Ok(false);
        };
        // The text is read BACK rather than assumed empty: an id another process had written since
        // this store was loaded is recovered with its real text, and only an id absent everywhere
        // stays blank. Dense recall on a paid-for vector beats no recall at all.
        let rowid = reinsert_indexed(&db, id, "", vec, &namespace, model, None)?;
        let text = db.text(rowid)?.unwrap_or_default();
        store.stats.add_doc(&text);
        store.by_rowid.insert(rowid, store.chunks.len());
        store.chunks.push(Chunk {
            id: id.to_string(),
            text: ChunkText::Rowid(rowid),
            vec: vec.to_vec(),
            model: Some(namespace),
            producer: Some(model.to_string()),
            meta: None,
        });
        return Ok(true);
    };
    // The text is already on disk and the superseding line must repeat it verbatim, or the next open
    // would rank the row on different words than the ones it was written with.
    let meta = store.chunks[index].meta.clone();
    let text = store.text(&store.chunks[index]).map(Cow::into_owned);
    // #289: the store still holds the row but the index lost it behind its back, so there is no text
    // to read back. That is the same hole as an absent id and takes the same repair — but in place,
    // because this store already has the row at `index`, and with its `meta` intact.
    let Some(text) = text else {
        let Some(db) = store.db.clone().filter(|_| store.reads_from_index) else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "#706: refusing to supersede a row whose text cannot be read back",
            ));
        };
        let rowid = reinsert_indexed(&db, id, "", vec, &namespace, model, meta.as_deref())?;
        if let Some(old) = store.chunks[index].rowid_of() {
            store.by_rowid.remove(&old);
        }
        store.by_rowid.insert(rowid, index);
        let chunk = &mut store.chunks[index];
        chunk.text = ChunkText::Rowid(rowid);
        chunk.vec = vec.to_vec();
        chunk.model = Some(namespace);
        chunk.producer = Some(model.to_string());
        return Ok(true);
    };
    // #861: sqlite rewrites the vector in place (one UPDATE) where JSONL must append a superseding
    // line for the loader to collapse. The in-memory update below is the same either way, so a new
    // vector is recallable immediately on both.
    //
    // #252: the same dual-write rule as [`add_chunk`] — while the index is open but not yet read, the
    // superseding line goes to the JSONL (which recall is still reading, so its locator is the one
    // kept) AND the vector is rewritten in the index. Best-effort on the index half for the same
    // reason: the JSONL row is already durable.
    let text_locator = match store.db.as_ref() {
        Some(db) if !store.reads_from_index => {
            let locator = write_row(
                store,
                id,
                &text,
                vec,
                Some(&namespace),
                Some(model),
                meta.as_deref(),
            )?;
            if let Err(err) = db.set_vector(id, vec, &namespace, model) {
                crate::debug::emit(
                    crate::debug::sink().as_deref(),
                    &format!("[store] dual_write_failed id={id} err={err}"),
                );
            }
            locator
        }
        // The text read fine, so the row is normally there. It can still vanish between that read
        // and this write, and `set_vector` then answers `false` over a row that no longer exists —
        // where the vector would be applied to memory and lost again at the next open. The text is
        // in hand, so it goes back exactly as it was.
        Some(db) => {
            if db.set_vector(id, vec, &namespace, model)? {
                ChunkText::Rowid(store.chunks[index].rowid_of().unwrap_or(0))
            } else {
                let rowid = db.insert_chunk(
                    id,
                    &text,
                    vec,
                    Some(&namespace),
                    Some(model),
                    meta.as_deref(),
                )?;
                // The resident locator pointed at the row that is gone, so it moves with the new one.
                if let Some(old) = store.chunks[index].rowid_of() {
                    store.by_rowid.remove(&old);
                }
                store.by_rowid.insert(rowid, index);
                ChunkText::Rowid(rowid)
            }
        }
        None => write_row(
            store,
            id,
            &text,
            vec,
            Some(&namespace),
            Some(model),
            meta.as_deref(),
        )?,
    };
    // Update the resident row in place: same position (insertion order is what every index-aligned
    // structure depends on) and the same statistics — the text did not change, so only the vector,
    // its namespace and its provenance move.
    let chunk = &mut store.chunks[index];
    chunk.text = text_locator;
    chunk.vec = vec.to_vec();
    chunk.model = Some(namespace);
    chunk.producer = Some(model.to_string());
    Ok(true)
}

/// Put a row the index has lost back, carrying `vec` (#289) — returning the rowid the index gave it.
///
/// The index is the row storage on that backend, so an id it no longer holds has to be **created**
/// for the backfill's vector to have anywhere to land. The row goes in vector-carrying, so the
/// `vec0` entry is placed in the same transaction as the row and the vector is never half-written
/// (`Database::insert` maintains both); the caller reads the text back afterwards and, when the id
/// turns out to have been written by somebody else in the meantime, `insert_chunk`'s idempotence
/// means this lands on that row instead of duplicating it.
fn reinsert_indexed(
    db: &crate::sqlite::Database,
    id: &str,
    text: &str,
    vec: &[f32],
    namespace: &str,
    model: &str,
    meta: Option<&Value>,
) -> std::io::Result<u64> {
    let rowid = db.insert_chunk(id, text, vec, Some(namespace), Some(model), meta)?;
    // `insert_chunk` is a no-op when the id is already back, so the vector is applied again on top;
    // that is one UPDATE to an existing row, not a second row.
    let _ = db.set_vector(id, vec, namespace, model)?;
    Ok(rowid)
}

/// The namespace a write records: the **canonical** space id (#475), with a blank name collapsed to
/// `NULL` — one on-disk representation, so a blank row and a pre-#227 row read as the same wildcard.
///
/// #475: canonicalising at write also covers rows written before this change, because
/// `in_namespace` canonicalises the QUERY side too.
fn canonical_or_null(model: Option<String>) -> Option<String> {
    let model = model.map(|m| crate::embed::canonical_namespace(&m));
    model.filter(|m| !m.is_empty())
}

/// Serialise one `chunks.jsonl` line and append it, returning the [`ChunkText`] locator for the text
/// as it landed on disk. Shared by [`add_chunk`] and [`set_vector`], so the two writers cannot
/// disagree about the row shape or about where the text is.
fn write_row(
    store: &VectorStore,
    id: &str,
    text: &str,
    vec: &[f32],
    model: Option<&str>,
    producer: Option<&str>,
    meta: Option<&Value>,
) -> std::io::Result<ChunkText> {
    let line = serde_json::to_string(&RowOut {
        id,
        text,
        vec,
        model,
        producer,
        meta,
    })
    .unwrap_or_default();
    let mut f = jack_config::open_private_append(&store.file)?;
    // The append position is the file's length BEFORE this write — the base for the text's absolute
    // offset. Read before the bytes go out, because after them it is the end of the row.
    let base = f.metadata()?.len();
    f.write_all(line.as_bytes())?;
    f.write_all(b"\n")?;
    // Locate the text inside the line that was just written, so the writer and the reader cannot
    // disagree about where a text starts. `serde_json` escapes the field for a text containing a
    // quote/backslash/control char; then the bytes in the line are not the bytes of the string and
    // the row is addressed the resident way — exactly how the next open will read it back.
    Ok(match located_text_range(&line, text) {
        Some((offset_in_line, len)) => ChunkText::OnDisk {
            off: base + offset_in_line as u64,
            len,
        },
        None => ChunkText::Resident(text.to_string()),
    })
}

/// Where `text`'s contents begin inside the one-line JSON `row` that carries it, and how many bytes
/// they occupy — or `None` when the written field does not contain the text verbatim (JSON escaped
/// it, e.g. a quote, a backslash or a control character).
///
/// The search is anchored on the `"text":"` key so a text that also occurs in `meta` cannot be
/// mistaken for the field, and it verifies the exact byte run against `text`.
fn located_text_range(row: &str, text: &str) -> Option<(usize, u32)> {
    let key = "\"text\":\"";
    let start = row.find(key)? + key.len();
    let end = start.checked_add(text.len())?;
    let len = u32::try_from(text.len()).ok()?;
    (row.get(start..end)? == text).then_some((start, len))
}

/// Number of chunks in the store.
#[must_use]
pub fn size(store: &VectorStore) -> usize {
    store.chunks.len()
}

/// Hybrid top-`k` search: `cosine(query.vec, chunk.vec)` UNION `BM25(query_text, chunk.text)`,
/// fused by RRF. Returns the top hits, best first, each with its text fetched from disk. An empty
/// store → empty.
///
/// The two signals are the same on both backends; only their *source* differs. The flat store scans
/// every candidate and streams its text to score it (#574). The sqlite store asks its own indexes
/// instead — FTS5 for the sparse half, a `vec0` KNN for the dense one — and touches the text of the
/// `k` hits alone (`index_rank`). Ranking, scoping and the namespace rule are shared code either
/// way, so the backends agree on the result (`the_index_ranks_like_the_flat_store`) while the index
/// does the work a scan used to.
///
/// When `query` is `None` (the embedding could not be produced — config absent, endpoint
/// unreachable, any failure), search **degrades to the sparse token-overlap ranking alone** rather
/// than returning nothing: the embedding tier fails open, it never fails the turn.
///
/// When `query` is `Some`, only chunks produced by **that** model are dense-scored (#227): a
/// vector from another model never contributes a rank. A chunk with **no namespace** is a wildcard
/// — eligible under every model — but its vector is never scored; it ranks on its text alone.
#[must_use]
pub fn search<'a>(
    store: &'a VectorStore,
    query: Option<QueryVector<'_>>,
    query_text: &str,
    k: usize,
) -> Vec<SearchHit<'a>> {
    // The store-wide default is exactly the scoped search with an always-true predicate, so the two
    // paths share one implementation.
    search_scoped(store, query, query_text, k, |_| true)
}

/// Scoped hybrid top-`k` search: like [`search`], but only chunks for which `eligible` returns
/// `true` are ranked and returned — the candidate pool a session-scoped recall draws from.
///
/// **Corpus statistics stay store-wide** (issue #220, the read-scoping half of ledger #228 row 21):
/// the BM25 statistics — `df`, `n`, `avgdl`, hence IDF and length normalisation — are kept over the
/// WHOLE store, and only the *candidate* set is narrowed before ranking. A session-filtered corpus
/// must never compute degenerate/zero IDF; the filter is for *ranking*, not for the statistics.
/// The model namespace (#227) narrows the same candidate set, for the same reason: a foreign
/// model's vector must never be scored, but it stays part of the corpus's own statistics.
///
/// #574: a candidate's BM25 term frequencies are recomputed from its **on-disk text**, read for the
/// duration of this call and then dropped. The alternative — retaining the per-document frequency
/// maps — is a resident structure proportional to the corpus text, i.e. the very block this issue is
/// about. The cost is one read + one tokenization per candidate per query, served from the page
/// cache; the *result* is bit-identical to the old whole-store index
/// (`the_streaming_scorer_reproduces_the_in_memory_index_exactly`).
#[must_use]
pub fn search_scoped<'a>(
    store: &'a VectorStore,
    query: Option<QueryVector<'_>>,
    query_text: &str,
    k: usize,
    eligible: impl Fn(&Chunk) -> bool,
) -> Vec<SearchHit<'a>> {
    let chunks = &store.chunks;
    if chunks.is_empty() || k == 0 {
        return Vec::new();
    }
    // Candidate pool: only eligible chunks are rankable — and only they can ever be returned.
    // The model namespace (#227) is part of eligibility: a vector attributed to another model is
    // not a candidate at all. A NULL namespace is a wildcard — a candidate under every model.
    let candidates: Vec<usize> = (0..chunks.len())
        .filter(|&i| eligible(&chunks[i]) && in_namespace(&chunks[i], query))
        .collect();
    if candidates.is_empty() {
        return Vec::new();
    }
    // The sparse signal, over the store-wide statistics (#220, #574). A candidate whose text cannot
    // be read back scores 0.0 rather than vanishing: it must still be *rankable*, just not on a
    // signal we could not compute — the same fail-open posture the rest of this store takes.
    //
    // One file handle serves the whole query: the candidate set is bounded by the store, and an
    // `open`-per-candidate would pay a syscall for a read the page cache already serves. The handle
    // is dropped with this call, so nothing is pinned afterwards.
    let mut handle = std::fs::File::open(&store.file).ok();
    let read = |handle: &mut Option<std::fs::File>, chunk: &Chunk| -> Option<String> {
        match &chunk.text {
            ChunkText::Pending(text) | ChunkText::Resident(text) => Some(text.clone()),
            ChunkText::OnDisk { off, len } => read_at(handle.as_mut()?, *off, *len),
            // #861: the sqlite locator. One indexed lookup per hit — the text of every returned hit
            // is fetched exactly as the JSONL path fetches its range (#574).
            ChunkText::Rowid(rowid) => store.db.as_ref()?.text(*rowid).ok().flatten(),
        }
    };
    // #861: with an index, each candidate source is ONE query against it instead of a scan plus a
    // text stream per candidate. Ranking itself does not change — the same RRF over the same two
    // signals, under the same eligibility and namespace rules — so only the *sources* differ, and
    // the result of a fused ranking is the same ranking. `None` means the index nominated nothing
    // (no `vec0` table at this width, or no FTS match) and the scan below answers exactly as it did
    // before this backend existed.
    // #252: the index nominates candidates only once reads have actually been SWITCHED to it. While
    // the migration runs the resident index is the JSONL one and the scan below is the answer, so a
    // `by_rowid` map filled from a half-built index must not start deciding rankings early.
    // #314: ONE scorer on both backends. Built here, outside either arm, so the index arm and the
    // scan arm cannot drift apart. FTS answers in its own `bm25` — a built-in `k1 = 1.2` and an IDF
    // clamped at `1e-6` — so a short keyword-heavy chunk outranked a dense one here and not on the
    // store, and switching backends changed which memories came back. FTS still NOMINATES (its
    // blocking is what makes a hit it never named read as `missing`), but the ORDER is now this
    // scorer's, so the two backends return the same top-k.
    let bm25 = Bm25Query::new(query_text, &store.stats, BM25_K1, BM25_B);
    let ranked: Vec<usize> = match store
        .db
        .as_ref()
        .filter(|_| store.reads_from_index)
        .and_then(|db| index_rank(store, db, query, query_text, k, &eligible, &bm25))
    {
        Some(ranked) => ranked,
        None => {
            let sparse: Vec<f64> = candidates
                .iter()
                .map(|&i| match read(&mut handle, &chunks[i]) {
                    Some(text) => bm25.score(&text, store.stats.len.get(i).copied().unwrap_or(0)),
                    None => 0.0,
                })
                .collect();
            let order = match query {
                Some(q) => {
                    // Only a vector whose namespace is the query's model may be compared. A wildcard
                    // (NULL-namespace) row is rankable, but its vector is unattributable: score it as
                    // the worst possible so it can only ever rank on its text.
                    let dense: Vec<f64> = candidates
                        .iter()
                        .map(|&i| {
                            if dense_comparable(&chunks[i], q) {
                                cosine(q.vec, &chunks[i].vec)
                            } else {
                                f64::NEG_INFINITY
                            }
                        })
                        .collect();
                    rrf_fuse_scores(&dense, &sparse, RRF_K0)
                }
                // The degradation path: no embedding ⇒ rank by the sparse (token-overlap) signal.
                // A best-first *index order* over the candidates — `order_desc`, NOT `ranks_desc`,
                // which returns the inverse (rank-per-index) and would scramble the result (#240).
                None => order_desc(&sparse),
            };
            order
                .into_iter()
                .filter_map(|j| candidates.get(j).copied())
                .collect()
        }
    };
    ranked
        .into_iter()
        .take(k)
        .map(|i| {
            let chunk = &chunks[i];
            // Fetch the text for this returned hit alone (#574). An unreadable range yields an empty
            // hit text rather than a dropped hit: a recall that arrived and lost its text is
            // visible, one silently dropped is not.
            let text = match read(&mut handle, chunk) {
                Some(text) => Cow::Owned(text),
                None => Cow::Borrowed(""),
            };
            SearchHit { chunk, text }
        })
        .collect()
}

/// #861: the ranked chunk indices for one query, taken from the index rather than by scanning.
///
/// The two signals are the index's own **sources** — FTS5 nominates the sparse candidates and a
/// `vec0` KNN the dense ones — but the sparse ORDER is the caller's scorer (`bm25`, #314), not
/// FTS5's, exactly as the scan arm ranks. Both answer in rowids and are resolved through
/// [`VectorStore::by_rowid`], then narrowed by exactly the rules the scan already applied
/// (`eligible`, the caller's scope, and the #227 namespace rule), so the fusion sees the pool the
/// scan would have seen without touching a row neither signal nominated.
///
/// `None` when the index nominated nothing at all: the caller then falls back to the scan, which is
/// how a query whose terms match no FTS token — or a store with no `vec0` table at this width — still
/// answers instead of returning empty.
#[must_use]
fn index_rank(
    store: &VectorStore,
    db: &crate::sqlite::Database,
    query: Option<QueryVector<'_>>,
    query_text: &str,
    k: usize,
    eligible: &impl Fn(&Chunk) -> bool,
    bm25: &Bm25Query,
) -> Option<Vec<usize>> {
    let chunks = &store.chunks;
    let pool = k.saturating_mul(INDEX_POOL_FACTOR).max(INDEX_POOL_MIN);
    let resolve = |hits: Vec<(u64, f64)>| -> Vec<usize> {
        hits.into_iter()
            .filter_map(|(rowid, _)| store.by_rowid.get(&rowid).copied())
            .collect()
    };
    // The sparse half: FTS **nominates**, `bm25` **orders** that window (#314). FTS's own `bm25`
    // is a different scorer — a built-in `k1` and an IDF clamped at `1e-6` — so its order put a
    // short keyword-heavy chunk above a dense one here while the store put it below, and switching
    // backends changed which memories came back. Nomination stays with FTS because its blocking is
    // what makes a hit it never named read as `missing`. `in_namespace` is applied here rather
    // than in SQL because it admits the NULL-namespace wildcard, which the dense KNN excludes.
    let nominated: Vec<usize> = resolve(db.fts(query_text, pool).unwrap_or_default())
        .into_iter()
        .filter(|&i| eligible(&chunks[i]) && in_namespace(&chunks[i], query))
        .collect();
    // One handle for the whole scoring pass, as the scan path takes (#574).
    let mut handle = std::fs::File::open(&store.file).ok();
    let sparse: Vec<usize> = if nominated.is_empty() {
        Vec::new()
    } else {
        let scored: Vec<(usize, f64)> = nominated
            .into_iter()
            .map(|i| {
                let text = match &chunks[i].text {
                    ChunkText::Pending(text) | ChunkText::Resident(text) => Some(text.clone()),
                    ChunkText::OnDisk { off, len } => {
                        handle.as_mut().and_then(|h| read_at(h, *off, *len))
                    }
                    // #861: the sqlite locator, one indexed lookup each.
                    ChunkText::Rowid(rowid) => db.text(*rowid).ok().flatten(),
                };
                // Unreadable text scores 0.0 rather than dropping: it stays rankable, as the scan
                // does, so the pool a fusion sees is the same set either way.
                let score = text
                    .map(|text| bm25.score(&text, store.stats.len.get(i).copied().unwrap_or(0)))
                    .unwrap_or(0.0);
                (i, score)
            })
            .collect();
        order_desc(&scored.iter().map(|(_, score)| *score).collect::<Vec<_>>())
            .into_iter()
            .filter_map(|j| scored.get(j).map(|(i, _)| *i))
            .collect()
    };
    // The dense half, restricted in SQL to the query's own space and re-checked here, because only
    // a same-space, same-width, non-empty vector may be compared (#227).
    let dense: Vec<(usize, f64)> = match query {
        Some(q) => {
            let space = crate::embed::canonical_namespace(q.model);
            db.knn(q.vec, Some(&space), pool)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|(rowid, distance)| store.by_rowid.get(&rowid).map(|&i| (i, distance)))
                .filter(|(i, _)| eligible(&chunks[*i]) && dense_comparable(&chunks[*i], q))
                .collect()
        }
        None => Vec::new(),
    };
    if sparse.is_empty() && dense.is_empty() {
        return None;
    }
    // One aligned index space for the fusion — the union, dense first. A row the dense signal
    // nominated but FTS did not ranks last on the sparse side; the mirror case scores
    // `NEG_INFINITY` dense, which is what an uncomparable vector already scores.
    let mut rows: Vec<usize> = Vec::with_capacity(sparse.len() + dense.len());
    for &i in dense.iter().map(|(i, _)| i).chain(sparse.iter()) {
        if !rows.contains(&i) {
            rows.push(i);
        }
    }
    let sparse_rank: HashMap<usize, f64> = sparse
        .iter()
        .enumerate()
        .map(|(rank, &i)| (i, rank as f64))
        .collect();
    let dense_score: HashMap<usize, f64> = dense.iter().copied().collect();
    let worst_sparse = sparse.len() as f64;
    // Higher is better on both sides, as `rrf_fuse_scores` requires: the sparse rank is negated so
    // rank 0 is the best, and `vec0`'s distance is flipped back into a similarity.
    let sparse_scores: Vec<f64> = rows
        .iter()
        .map(|i| sparse_rank.get(i).map_or(-worst_sparse, |r| -r))
        .collect();
    let dense_scores: Vec<f64> = rows
        .iter()
        .map(|i| dense_score.get(i).map_or(f64::NEG_INFINITY, |d| 1.0 - d))
        .collect();
    let order = match query {
        Some(_) => rrf_fuse_scores(&dense_scores, &sparse_scores, RRF_K0),
        // The degradation path: no embedding ⇒ the sparse signal alone, best first — `order_desc`
        // over the scores, not `ranks_desc` (#240).
        None => order_desc(&sparse_scores),
    };
    Some(
        order
            .into_iter()
            .filter_map(|j| rows.get(j).copied())
            .collect(),
    )
}

/// A chunk's namespace — the model that produced its vector. `None` (or a blank string) means
/// **no namespace**: a row written before #227 existed, or written with no embedder.
#[must_use]
fn namespace_of(chunk: &Chunk) -> Option<&str> {
    chunk.model.as_deref().filter(|model| !model.is_empty())
}

/// Rows whose namespace is missing — pre-#227 rows and rows written without an embedder. They are
/// **wildcards** in every model's query (see `in_namespace`) and are never backfilled to the
/// configured model; this count makes their presence reportable rather than inferred (#227).
#[must_use]
pub fn unnamespaced_rows(store: &VectorStore) -> usize {
    store
        .chunks
        .iter()
        .filter(|chunk| namespace_of(chunk).is_none())
        .count()
}

/// Whether a chunk's recorded namespace and a query's model name name the **same embedding
/// space** (#475).
///
/// Compared through [`crate::embed::canonical_namespace`] on BOTH sides, never as raw strings: the
/// fleet host serves `Alibaba-NLP/gte-Qwen2-1.5B-instruct` and this laptop `gte-Qwen2-1.5B-instruct`,
/// and they are one measured-interchangeable space (cosine 0.999+). A raw comparison split recall
/// in two, so a remote-written vector was invisible to a locally embedded query. Canonicalising
/// both sides also keeps rows written BEFORE this change matching.
fn same_space(chunk_model: &str, query_model: &str) -> bool {
    crate::embed::canonical_namespace(chunk_model) == crate::embed::canonical_namespace(query_model)
}

/// Whether `chunk` may enter a candidate pool for `query` (#227).
///
/// A dense query is namespaced to the model that produced its vector: a chunk produced by a
/// **different** model is excluded outright, never merely down-weighted — cosine across models is
/// noise, so it must never contribute a rank. A row with **no** namespace is a **wildcard**: it is
/// eligible under every model (adopt-as-wildcard), because the alternative — hiding it — makes the
/// first run after this ships read as "recall broke", the same silent-corruption class reversed.
fn in_namespace(chunk: &Chunk, query: Option<QueryVector<'_>>) -> bool {
    match query {
        // No dense comparison is performed, so every eligible chunk may rank on its text.
        None => true,
        Some(q) => match namespace_of(chunk) {
            // A named namespace must name the query's own space (#475: canonical comparison).
            Some(model) => same_space(model, q.model),
            // A NULL namespace is a wildcard, never a gap.
            None => true,
        },
    }
}

/// Whether `chunk`'s vector may be cosine-scored for `query`: only a vector whose recorded
/// namespace **is** the query's model. A wildcard (NULL-namespace) row is recallable on its text,
/// but its unattributable vector is never compared with any model's — that comparison is the
/// corruption #227 exists to prevent.
#[must_use]
fn dense_comparable(chunk: &Chunk, query: QueryVector<'_>) -> bool {
    // #227 namespaces by model; the dimension is the second half of the same rule. A vector of a
    // different length is from a different embedding space even under the same model name (a
    // backend or GGUF swapped behind an unchanged `JACK_EMBED_MODEL`), so it is excluded rather
    // than prefix-scored.
    //
    // #475: the namespace comparison is canonical, like `in_namespace`. Two spellings of one
    // measured-interchangeable space (the fleet host's HF id, the laptop's bare name) must score.
    namespace_of(chunk).is_some_and(|model| same_space(model, query.model))
        && !chunk.vec.is_empty()
        && chunk.vec.len() == query.vec.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("jack-dynmem-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    /// The fixture embedder these unit tests write through (#227).
    const TEST_MODEL: &str = "test-embed-model";

    /// The **flat** store, stated rather than inherited.
    ///
    /// #252 made Sqlite the default, and on the sqlite backend reads keep answering from the JSONL
    /// until a migration verifies — which is what most of these cases are about, but only once: a
    /// test that opened twice would get the index the second time and start measuring a different
    /// code path. Stating `Jsonl` here keeps every one of them on the store it was written for, and
    /// the migration has its own cases below.
    fn open_flat(dir: impl AsRef<Path>) -> VectorStore {
        open_vector_store_with(dir, crate::sqlite::Backend::Jsonl)
    }

    fn mk(id: &str, text: &str, vec: Vec<f32>) -> Chunk {
        // A vector is written with its producing model, exactly as `add_chunk` requires.
        let model = if vec.is_empty() {
            None
        } else {
            Some(TEST_MODEL.to_string())
        };
        // #574: a chunk is built pending — `add_chunk` replaces the text with the range it wrote.
        Chunk::new(id, text, vec, model, None, None)
    }

    /// One `chunks.jsonl` line, written the way the store writes it — the test-side equivalent of
    /// what `serde_json::to_string(&Chunk)` used to produce, for the fixtures that seed a file by
    /// hand. Kept in this module so a change to the on-disk shape breaks here, not in five tests.
    fn row_json(id: &str, text: &str, vec: &[f32]) -> String {
        let model = if vec.is_empty() {
            None
        } else {
            Some(TEST_MODEL)
        };
        serde_json::to_string(&RowOut {
            id,
            text,
            vec,
            model,
            producer: None,
            meta: None,
        })
        .unwrap()
    }

    #[test]
    fn open_create_append_and_dedupe_by_id() {
        let d = tmpdir("open");
        let mut s = open_flat(&d);
        assert_eq!(size(&s), 0);
        add_chunk(&mut s, mk("a", "hello world", vec![1.0, 0.0])).unwrap();
        add_chunk(&mut s, mk("a", "hello world", vec![1.0, 0.0])).unwrap(); // dedupe
        add_chunk(&mut s, mk("b", "second", vec![0.0, 1.0])).unwrap();
        assert_eq!(size(&s), 2);
        // Reopen: the two chunks persisted.
        let s2 = open_flat(&d);
        assert_eq!(size(&s2), 2);
        assert_eq!(s2.chunks[0].id, "a");
    }

    #[test]
    fn a_corrupt_line_is_skipped_not_thrown() {
        let d = tmpdir("corrupt");
        std::fs::create_dir_all(&d).unwrap();
        let good = row_json("ok", "fine", &[1.0]);
        std::fs::write(d.join("chunks.jsonl"), format!("not json\n{good}\n{{}}\n")).unwrap();
        let s = open_flat(&d);
        assert_eq!(size(&s), 1);
        assert_eq!(s.chunks[0].id, "ok");
    }

    /// #574: the loader streams lines instead of holding the file as one `String`, and the end of
    /// the file is the edge that breaks a naive line loop — `read_line` returns the unterminated
    /// last line and then `Ok(0)`. A store whose final append landed without a trailing newline
    /// must still load in full.
    #[test]
    fn a_final_line_without_a_trailing_newline_is_loaded() {
        let d = tmpdir("no-final-newline");
        std::fs::create_dir_all(&d).unwrap();
        let a = row_json("a", "first", &[1.0]);
        let b = row_json("b", "last", &[0.0, 1.0]);
        // No "\n" after `b`: the last record is unterminated.
        std::fs::write(d.join("chunks.jsonl"), format!("{a}\n{b}")).unwrap();
        let s = open_flat(&d);
        assert_eq!(
            size(&s),
            2,
            "the unterminated final line must not be dropped"
        );
        assert_eq!(s.chunks[1].id, "b");
    }

    #[test]
    fn search_with_a_query_vector_fuses_dense_and_sparse() {
        let d = tmpdir("search");
        let mut s = open_flat(&d);
        // doc "tabs" is the lexical match; doc "alpha" is the dense match.
        add_chunk(&mut s, mk("alpha", "nothing relevant here", vec![1.0, 0.0])).unwrap();
        add_chunk(&mut s, mk("tabs", "the convention is tabs", vec![0.0, 1.0])).unwrap();
        add_chunk(&mut s, mk("noise", "unrelated filler", vec![0.0, 0.0])).unwrap();
        let q = [1.0f32, 0.0];
        let hits = search(
            &s,
            Some(QueryVector {
                vec: &q,
                model: TEST_MODEL,
            }),
            "convention tabs",
            3,
        );
        assert_eq!(hits.len(), 3);
        // both a dense-strong and a sparse-strong chunk outrank the noise chunk.
        assert_eq!(hits[2].id(), "noise", "weak-on-both must be last");
    }

    #[test]
    fn search_with_no_embedding_degrades_to_token_overlap() {
        let d = tmpdir("degrade");
        let mut s = open_flat(&d);
        add_chunk(&mut s, mk("alpha", "nothing relevant here", vec![1.0, 0.0])).unwrap();
        add_chunk(&mut s, mk("tabs", "the convention is tabs", vec![0.0, 1.0])).unwrap();
        // query_vec = None is the fail-open path: rank by BM25 (token overlap) alone.
        let hits = search(&s, None, "convention tabs", 2);
        assert_eq!(hits.len(), 2);
        assert_eq!(
            hits[0].id(),
            "tabs",
            "the lexically matching chunk wins on the sparse signal"
        );
    }

    /// #861: a sqlite-backed store must rank through the INDEX, and produce the ranking the flat
    /// store produces — the two candidate sources (FTS5, `vec0`) may only change where the signals
    /// come from, never the fusion, the scoping or the namespace rule.
    #[test]
    fn the_index_ranks_like_the_flat_store() {
        let build = |d: &Path, sqlite: bool| -> VectorStore {
            let mut s = if sqlite {
                open_vector_store_with(d, crate::sqlite::Backend::Sqlite)
            } else {
                open_flat(d)
            };
            assert_eq!(s.db.is_some(), sqlite, "the backend under test");
            add_chunk(&mut s, mk("alpha", "nothing relevant here", vec![1.0, 0.0])).unwrap();
            add_chunk(&mut s, mk("tabs", "the convention is tabs", vec![0.0, 1.0])).unwrap();
            add_chunk(&mut s, mk("noise", "unrelated filler", vec![0.0, 0.0])).unwrap();
            s
        };
        let q = [1.0f32, 0.0];
        let query = Some(QueryVector {
            vec: &q,
            model: TEST_MODEL,
        });
        let ids = |s: &VectorStore| -> Vec<String> {
            search(s, query, "convention tabs", 3)
                .iter()
                .map(|h| h.id().to_string())
                .collect()
        };
        let flat = build(&tmpdir("idx-vs-flat"), false);
        let indexed = build(&tmpdir("idx-vs-idx"), true);
        assert_eq!(
            ids(&indexed),
            ids(&flat),
            "the index must reproduce the flat ranking, hits and order both"
        );
        // The hit TEXT must survive the rowid locator — a hit whose text came back empty would
        // still match on ids alone.
        let hits = search(&indexed, query, "convention tabs", 3);
        assert!(
            hits.iter().all(|h| !h.text.is_empty()),
            "every indexed hit must carry its text"
        );
    }

    /// #861: the index path is still scoped. A session filter must narrow the pool the index
    /// nominates, not merely the rows after it.
    #[test]
    fn indexed_search_respects_the_scope() {
        let d = tmpdir("idx-scope");
        let mut s = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        add_chunk(&mut s, mk("mine", "tabs tabs convention", vec![])).unwrap();
        add_chunk(&mut s, mk("theirs", "tabs tabs convention", vec![])).unwrap();
        // `mk` carries no session meta; scope by id, which is all the predicate sees.
        let hits: Vec<String> = search_scoped(&s, None, "convention", 5, |c| c.id == "mine")
            .iter()
            .map(|h| h.id().to_string())
            .collect();
        assert_eq!(hits, vec!["mine".to_string()]);
    }

    /// #861: a query whose terms match no token must still be answered from the index by its dense
    /// signal, rather than collapsing to empty because FTS nominated nothing.
    #[test]
    fn indexed_search_answers_a_query_fts_cannot_match() {
        let d = tmpdir("idx-nomatch");
        let mut s = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        add_chunk(
            &mut s,
            mk("a", "completely different words", vec![1.0, 0.0]),
        )
        .unwrap();
        add_chunk(&mut s, mk("b", "other text entirely", vec![0.0, 1.0])).unwrap();
        let q = [1.0f32, 0.0];
        let hits = search(
            &s,
            Some(QueryVector {
                vec: &q,
                model: TEST_MODEL,
            }),
            "zzz-no-such-token",
            2,
        );
        assert_eq!(hits.len(), 2, "the dense signal alone must still answer");
        assert_eq!(hits[0].id(), "a", "nearest vector first");
    }

    /// #240: the no-embedding (degraded) path must return chunks **best-first**, not scrambled.
    /// At `n >= 3` the rank-per-index inverse diverges from the best-first order, so a store whose
    /// insertion order is not score-sorted exposes the old bug (`ranks_desc` used as indices).
    #[test]
    fn no_embedding_search_orders_chunks_best_first() {
        let d = tmpdir("degrade-order");
        let mut s = open_flat(&d);
        // Deliberately un-sorted: the weakest chunk is added first, the strongest second.
        add_chunk(&mut s, mk("noise", "weather forecast", vec![])).unwrap();
        add_chunk(&mut s, mk("heavy", "tabs tabs tabs x", vec![])).unwrap();
        add_chunk(&mut s, mk("light", "tabs x x x", vec![])).unwrap();
        let hits = search(&s, None, "tabs", 3);
        let ids: Vec<&str> = hits.iter().map(|c| c.id()).collect();
        assert_eq!(
            ids,
            vec!["heavy", "light", "noise"],
            "the degraded recall path must rank best-first, not by rank-as-index (#240)"
        );
    }

    #[test]
    fn search_on_an_empty_store_is_empty() {
        let d = tmpdir("empty");
        let s = open_flat(&d);
        assert!(search(&s, None, "x", 5).is_empty());
    }

    /// #574 residual: equal metadata is stored **once**, not once per row. This is the whole point of
    /// the interner — a production store repeats two session ids across 1.2M rows, and before this
    /// each row paid ~770 B for its own `serde_json` tree (measured 909 MiB of retained heap).
    #[test]
    fn equal_meta_is_shared_between_rows() {
        let d = tmpdir("meta-shared");
        let mut s = open_flat(&d);
        let mut a = mk("a", "first", vec![1.0]);
        let mut b = mk("b", "second", vec![2.0]);
        a.meta = Some(Arc::new(json!({ "sessionId": "one", "role": "user" })));
        b.meta = Some(Arc::new(json!({ "sessionId": "one", "role": "user" })));
        add_chunk(&mut s, a).unwrap();
        add_chunk(&mut s, b).unwrap();
        // Reopen: the load path is where the interning happens, not the write path.
        let s2 = open_flat(&d);
        assert_eq!(s2.chunks.len(), 2);
        let a = s2.chunks[0].meta.as_ref().expect("a keeps its meta");
        let b = s2.chunks[1].meta.as_ref().expect("b keeps its meta");
        assert!(
            Arc::ptr_eq(a, b),
            "rows with equal meta must share one tree, not parse one each"
        );
        // The sharing must not lose or merge a value: distinct meta stays distinct.
        let mut c = mk("c", "third", vec![3.0]);
        c.meta = Some(Arc::new(json!({ "sessionId": "two" })));
        let mut s3 = open_flat(&d);
        add_chunk(&mut s3, c).unwrap();
        let s4 = open_flat(&d);
        let c = s4.chunks[2].meta.as_ref().expect("c keeps its meta");
        assert!(!Arc::ptr_eq(a, c), "distinct meta must not be aliased");
        assert_eq!(c.get("sessionId").and_then(|v| v.as_str()), Some("two"));
    }

    #[test]
    fn meta_round_trips() {
        let d = tmpdir("meta");
        let mut s = open_flat(&d);
        let mut c = mk("m", "x", vec![1.0]);
        c.meta = Some(Arc::new(json!({ "turn": 3 })));
        add_chunk(&mut s, c).unwrap();
        let s2 = open_flat(&d);
        assert_eq!(s2.chunks[0].meta, Some(Arc::new(json!({ "turn": 3 }))));
    }

    fn mk_session(id: &str, text: &str, session: &str) -> Chunk {
        Chunk::new(
            id,
            text,
            Vec::new(),
            None,
            None,
            Some(json!({ "sessionId": session })),
        )
    }

    fn session_of(c: &Chunk) -> Option<&str> {
        c.meta
            .as_ref()
            .and_then(|m| m.get("sessionId"))
            .and_then(|v| v.as_str())
    }

    /// #227: a NULL namespace is a wildcard (a candidate under every model) but its vector is
    /// never dense-scored; a foreign namespace is not a candidate at all.
    #[test]
    fn a_null_namespace_is_a_wildcard_and_its_vector_is_never_scored() {
        let qv = [1.0f32, 0.0];
        let q = QueryVector {
            vec: &qv,
            model: TEST_MODEL,
        };

        let own = mk("own", "x", vec![1.0, 0.0]);
        assert!(in_namespace(&own, Some(q)));
        assert!(dense_comparable(&own, q));

        let mut wildcard = mk("wild", "x", vec![1.0, 0.0]);
        wildcard.model = None;
        assert!(
            in_namespace(&wildcard, Some(q)),
            "a NULL namespace is a wildcard, never a gap"
        );
        assert!(
            !dense_comparable(&wildcard, q),
            "an unattributable vector is never scored"
        );

        let foreign = Chunk {
            model: Some("another-model".into()),
            ..mk("foreign", "x", vec![1.0, 0.0])
        };
        assert!(
            !in_namespace(&foreign, Some(q)),
            "a foreign namespace is not a candidate"
        );
        assert!(!dense_comparable(&foreign, q));
    }

    /// #227's rule is *same embedding space*, not merely same model name: a vector of another
    /// length under the SAME model (a backend or GGUF swapped behind an unchanged
    /// `JACK_EMBED_MODEL`, which is what a Metal tier does) is still incomparable.
    #[test]
    fn a_same_model_vector_of_another_dimension_is_not_dense_comparable() {
        let qv = [1.0f32, 0.0];
        let q = QueryVector {
            vec: &qv,
            model: TEST_MODEL,
        };

        let same_dim = mk("same", "x", vec![0.0, 1.0]);
        assert!(dense_comparable(&same_dim, q));

        let other_dim = mk("other", "x", vec![1.0, 0.0, 0.0]);
        assert!(
            !dense_comparable(&other_dim, q),
            "a 3-dim vector under the same model must not be prefix-scored"
        );
    }

    /// #475: the two spellings of ONE measured-interchangeable gte space must not split recall.
    ///
    /// The fleet host writes through `Alibaba-NLP/gte-Qwen2-1.5B-instruct`; this laptop embeds the query
    /// through `gte-Qwen2-1.5B-instruct`. Raw string comparison put those in two namespaces, so a
    /// remote-written vector was invisible to a local query — the store returned nothing and read
    /// as "no memory" rather than "wrong space". Canonicalising both sides fixes it, and the
    /// negative control pins that a genuinely different embedder is still excluded.
    #[test]
    fn a_remote_written_vector_is_found_by_a_locally_embedded_query() {
        let d = tmpdir("canonical-ns");
        let mut s = open_flat(&d);

        // Written on the fleet host (the HuggingFace id the vLLM endpoint serves).
        let mut remote = mk("remote", "the convention is tabs", vec![1.0, 0.0]);
        remote.model = Some("Alibaba-NLP/gte-Qwen2-1.5B-instruct".into());
        add_chunk(&mut s, remote).unwrap();
        // Written on this laptop, spelled the other way and with a quantisation tag.
        let mut local = mk("local", "also about tabs", vec![1.0, 0.0]);
        local.model = Some("gte-Qwen2-1.5B-instruct-Q8_0".into());
        add_chunk(&mut s, local).unwrap();
        // A genuinely different embedding space: it must stay a foreign namespace.
        let mut other = mk("other", "the convention is tabs", vec![1.0, 0.0]);
        other.model = Some("bge-small-en-v1.5".into());
        add_chunk(&mut s, other).unwrap();

        // The store records ONE canonical namespace for both gte spellings (#475 provenance).
        assert_eq!(
            s.chunks[0].model.as_deref(),
            Some("gte-Qwen2-1.5B-instruct"),
            "the remote row is stored under the canonical namespace"
        );
        assert_eq!(
            s.chunks[1].model.as_deref(),
            Some("gte-Qwen2-1.5B-instruct"),
            "so is the local quantised row"
        );
        assert_eq!(
            s.chunks[2].model.as_deref(),
            Some("bge-small-en-v1.5"),
            "an unlisted model keeps its own namespace"
        );

        // The query is embedded locally (bare name): it must find the remote-written vector.
        let qv = [1.0f32, 0.0];
        let hits = search(
            &s,
            Some(QueryVector {
                vec: &qv,
                model: "gte-Qwen2-1.5B-instruct",
            }),
            "convention tabs",
            5,
        );
        let ids: Vec<&str> = hits.iter().map(|c| c.id()).collect();
        assert!(
            ids.contains(&"remote"),
            "a remote-written vector must be found by a local query: {ids:?}"
        );
        assert!(
            ids.contains(&"local"),
            "the local row is in the same space: {ids:?}"
        );
        assert!(
            !ids.contains(&"other"),
            "a genuinely different embedder must stay excluded: {ids:?}"
        );

        // And the reverse direction: a query embedded through the HF-id spelling.
        let reverse = search(
            &s,
            Some(QueryVector {
                vec: &qv,
                model: "Alibaba-NLP/gte-Qwen2-1.5B-instruct",
            }),
            "convention tabs",
            5,
        );
        let reverse_ids: Vec<&str> = reverse.iter().map(|c| c.id()).collect();
        assert!(
            reverse_ids.contains(&"local"),
            "a remote-spelled query must find the local vector: {reverse_ids:?}"
        );
        assert!(!reverse_ids.contains(&"other"), "{reverse_ids:?}");
    }

    /// #475: canonicalisation must not merge namespaces that only LOOK alike — the mapping is the
    /// measured-interchangeability list, not a prefix match on the gte family.
    #[test]
    fn a_different_gte_size_is_not_merged_with_the_canonical_space() {
        let d = tmpdir("canonical-negative");
        let mut s = open_flat(&d);
        let mut big = mk("big", "the convention is tabs", vec![1.0, 0.0]);
        big.model = Some("Alibaba-NLP/gte-Qwen2-7B-instruct".into());
        add_chunk(&mut s, big).unwrap();

        let qv = [1.0f32, 0.0];
        let hits = search(
            &s,
            Some(QueryVector {
                vec: &qv,
                model: "gte-Qwen2-1.5B-instruct",
            }),
            "convention tabs",
            5,
        );
        assert!(
            hits.is_empty(),
            "a 7B vector is a different space and must not be scored: {hits:?}"
        );
    }

    /// #227: a blank model is stored as NULL, and `unnamespaced_rows` counts both.
    #[test]
    fn a_blank_namespace_is_stored_as_null_and_counted() {
        let d = tmpdir("blank-ns");
        let mut s = open_flat(&d);
        let mut blank = mk("blank", "text with a blank namespace", vec![]);
        blank.model = Some(String::new());
        add_chunk(&mut s, blank).unwrap();
        assert!(s.chunks[0].model.is_none());
        assert_eq!(unnamespaced_rows(&s), 1);
    }

    /// #220 slice 4: a scoped search NEVER returns an ineligible candidate, even a lexically
    /// stronger one — the candidate pool is the filter's.
    #[test]
    fn scoped_search_never_returns_an_ineligible_candidate() {
        let d = tmpdir("scope-exclude");
        let mut s = open_flat(&d);
        add_chunk(&mut s, mk_session("a1", "the convention is tabs", "A")).unwrap();
        add_chunk(&mut s, mk_session("b1", "the convention is tabs too", "B")).unwrap();
        // eligible = session A only: the matching B chunk must never surface.
        let hits = search_scoped(&s, None, "convention tabs", 5, |c| {
            session_of(c) == Some("A")
        });
        assert_eq!(
            hits.len(),
            1,
            "only the A chunk may be a candidate: {hits:?}"
        );
        assert_eq!(hits[0].id(), "a1");
    }

    /// #220 slice 4: BM25 statistics stay STORE-WIDE. Two eligible (session A) chunks have their
    /// ranking flipped by out-of-scope (session B) chunks via the global `avgdl`; a subset-local
    /// index (the bug) would hide those docs and rank A1 first. This is the discriminator that
    /// fails if the index is built over the filtered candidates instead of the whole store.
    #[test]
    fn scoped_search_keeps_bm25_stats_store_wide() {
        let d = tmpdir("scope-stats");
        let long_a2 = format!("apple apple {}", "w ".repeat(18).trim()); // tf(apple)=2, len=20
        let mut s = open_flat(&d);
        add_chunk(&mut s, mk_session("A1", "apple x", "A")).unwrap(); // tf(apple)=1, len=2
        add_chunk(&mut s, mk_session("A2", &long_a2, "A")).unwrap();
        // Many long out-of-scope (session B) chunks, none containing "apple": they move the
        // store-wide avgdl — which the candidate filter must NOT hide.
        for i in 0..10 {
            let id = format!("B{i}");
            let filler = "f ".repeat(300);
            add_chunk(&mut s, mk_session(&id, filler.trim(), "B")).unwrap();
        }
        let scoped = search_scoped(&s, None, "apple", 2, |c| session_of(c) == Some("A"));
        assert_eq!(scoped.len(), 2);
        assert_eq!(
            scoped[0].id(),
            "A2",
            "with store-wide stats A2 (long, high tf) outranks A1: {scoped:?}"
        );

        // Control: statistics over ONLY the eligible docs rank A1 first — so A2-first above proves
        // the stats are store-wide, not subset-local.
        let mut only = open_flat(tmpdir("scope-stats-only"));
        add_chunk(&mut only, mk_session("A1", "apple x", "A")).unwrap();
        add_chunk(&mut only, mk_session("A2", &long_a2, "A")).unwrap();
        let local = search_scoped(&only, None, "apple", 2, |_| true);
        assert_eq!(
            local[0].id(),
            "A1",
            "the subset-local ranking would put A1 first: {local:?}"
        );
    }

    /// #706: the id index must find a duplicate by the id itself, not by the hash alone — a hash
    /// collision between two different ids is filed separately and can never hide a duplicate, and
    /// never reports a different id as one.
    #[test]
    fn the_id_index_returns_the_row_already_holding_an_id() {
        let chunks = vec![
            mk("taken", "x", vec![]),
            mk("other", "y", vec![]),
            mk("collider", "z", vec![]),
            mk("collider", "z again", vec![]),
        ];
        let mut ids = IdIndex::default();
        assert_eq!(ids.claim("taken", 0, &chunks), None);
        assert_eq!(ids.claim("other", 1, &chunks), None);
        assert_eq!(
            ids.claim("taken", 2, &chunks),
            Some(0),
            "a repeated id must resolve to the row already holding it"
        );

        // Force the colliding case: two different ids share a bucket. The second is filed in
        // `collisions` rather than reported as a duplicate of the first.
        let shared = IdIndex::hash_of("taken");
        ids.slots.insert(shared, 0);
        // Pretend "collider" hashed into the bucket "taken" already occupies.
        ids.slots.insert(IdIndex::hash_of("collider"), 0);
        assert_eq!(
            ids.claim("collider", 2, &chunks),
            None,
            "a different id in an occupied bucket is a collision, not a duplicate"
        );
        assert_eq!(
            ids.claim("collider", 3, &chunks),
            Some(2),
            "the collided id is found through the collision list on a later repeat"
        );
    }

    /// #706 + #574: a vector-less row (what `DynmemStore::record` writes) can be given a vector
    /// later, and the superseding line must **collapse to the same single row** at the next open —
    /// not become a second row, not move the row's position, and not disturb the text or the corpus
    /// statistics.
    #[test]
    fn a_backfilled_vector_supersedes_the_row_without_duplicating_it() {
        let d = tmpdir("set-vector");
        let mut s = open_flat(&d);
        add_chunk(&mut s, mk("a", "the convention is tabs", vec![])).unwrap();
        add_chunk(&mut s, mk("b", "unrelated filler about weather", vec![])).unwrap();
        add_chunk(&mut s, mk("c", "another note", vec![])).unwrap();
        assert_eq!(unnamespaced_rows(&s), 3, "all three start sparse-only");

        let v = [0.0f32, 1.0];
        assert!(set_vector(&mut s, "a", &v, TEST_MODEL).unwrap());
        // Recallable immediately, not only at the next open.
        assert_eq!(s.chunks[0].model.as_deref(), Some(TEST_MODEL));
        assert_eq!(s.chunks[0].vec, v);
        assert_eq!(s.chunks[0].producer.as_deref(), Some(TEST_MODEL));
        assert_eq!(size(&s), 3, "a supersede is not an append");

        // The next open must collapse the two lines for "a" into one row, in place.
        let s2 = open_flat(&d);
        assert_eq!(size(&s2), 3, "the superseded line must not become a row");
        let order: Vec<&str> = s2.chunks.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(order, vec!["a", "b", "c"], "row order is preserved");
        assert_eq!(s2.chunks[0].vec, v, "the surviving line carries the vector");
        assert_eq!(s2.chunks[0].model.as_deref(), Some(TEST_MODEL));
        assert_eq!(
            s2.text(&s2.chunks[0]).as_deref(),
            Some("the convention is tabs"),
            "the superseded row keeps its text"
        );
        assert_eq!(unnamespaced_rows(&s2), 2, "only 'a' gained a namespace");

        // …and the statistics count the surviving text once, exactly as a fresh corpus would.
        let fresh = open_flat(tmpdir("set-vector-fresh"));
        let _ = fresh;
        let mut reference = CorpusStats::new();
        for text in [
            "the convention is tabs",
            "unrelated filler about weather",
            "another note",
        ] {
            reference.add_doc(text);
        }
        assert_eq!(s2.stats().n, reference.n, "one document, not two");
        assert_eq!(s2.stats().df, reference.df);
        assert_eq!(s2.stats().len, reference.len);
        assert_eq!(s2.stats().total_len, reference.total_len);
        assert_eq!(s2.stats().avgdl(), reference.avgdl());

        // The backfilled row is now dense-scored: it can win a query on its vector alone.
        let q = [0.0f32, 1.0];
        let hits = search(
            &s2,
            Some(QueryVector {
                vec: &q,
                model: TEST_MODEL,
            }),
            "nothing lexical matches",
            3,
        );
        assert_eq!(
            hits.first().map(SearchHit::id),
            Some("a"),
            "the superseded vector must rank: {hits:?}"
        );
    }

    /// #706: a later line for the same id wins even when both lines carry different text — the shape
    /// a store can hold after an interrupted or hand-edited write. The row keeps its position and the
    /// statistics follow the surviving text rather than counting both.
    #[test]
    fn the_last_line_for_an_id_wins_on_open() {
        let d = tmpdir("last-wins");
        std::fs::create_dir_all(&d).unwrap();
        let older = row_json("dup", "the deploy port is 8080", &[1.0, 0.0]);
        let newer = row_json("dup", "the convention is tabs", &[0.0, 1.0]);
        let neighbour = row_json("n", "unrelated filler about weather", &[]);
        std::fs::write(
            d.join("chunks.jsonl"),
            format!("{older}\n{neighbour}\n{newer}\n"),
        )
        .unwrap();

        let s = open_flat(&d);
        assert_eq!(
            size(&s),
            2,
            "the duplicate must collapse to one row: {:?}",
            s.chunks
        );
        assert_eq!(s.chunks[0].id, "dup");
        assert_eq!(
            s.text(&s.chunks[0]).as_deref(),
            Some("the convention is tabs"),
            "the later line is the authoritative one"
        );
        assert_eq!(s.chunks[0].vec, vec![0.0, 1.0]);

        let mut reference = CorpusStats::new();
        for text in ["the convention is tabs", "unrelated filler about weather"] {
            reference.add_doc(text);
        }
        assert_eq!(
            s.stats().n,
            reference.n,
            "the superseded text is not a document"
        );
        assert_eq!(s.stats().df, reference.df, "{:?}", s.stats().df);

        // The superseded text's own terms must no longer be in the corpus at all.
        assert!(
            !s.stats().df.contains_key("8080"),
            "a superseded line's terms must not survive: {:?}",
            s.stats().df
        );
    }

    /// #428: superseding an **on-disk** row must share one read handle for the whole load, not open
    /// the store file again per superseded row. The assertion counts `read_range` calls (the
    /// per-open form) rather than wall time, so it is deterministic: before the fix each superseded
    /// row's `chunk_text_of` went through `VectorStore::text` -> `read_range`, one `File::open`
    /// apiece; after it the load's own handle does every read.
    ///
    /// The text here is plain ASCII, so it is stored as a locator (`ChunkText::OnDisk`), which is
    /// the branch the cost lives on.
    #[test]
    fn a_jsonl_load_does_not_reopen_the_file_per_superseded_row() {
        let d = tmpdir("supersede-shared-handle");
        std::fs::create_dir_all(&d).unwrap();
        // Three ids, each with an on-disk (plain) text, then a second line per id that supersedes it.
        let plain = "the deploy port is 8080 and the convention is tabs";
        let mut lines = String::new();
        for id in ["a", "b", "c"] {
            lines.push_str(&row_json(id, plain, &[]));
            lines.push('\n');
        }
        for (i, id) in ["a", "b", "c"].iter().enumerate() {
            lines.push_str(&row_json(id, plain, &[i as f32 + 1.0, 0.0]));
            lines.push('\n');
        }
        std::fs::write(d.join("chunks.jsonl"), lines).unwrap();

        read_probe::reset();
        let s = open_flat(&d);
        assert_eq!(
            size(&s),
            3,
            "three ids collapse to three rows: {:?}",
            s.chunks
        );
        assert_eq!(
            read_probe::count(),
            0,
            "a supersede must not pay a fresh File::open per row"
        );
        // The supersede still landed: the surviving text is the locator's, read through the handle.
        assert_eq!(s.text(&s.chunks[0]).as_deref(), Some(plain));
    }

    /// #706: a backfill runs off the turn path against a store that may have moved on, so a row that
    /// is gone is a no-op; an unattributable or empty vector is refused (#227) rather than written.
    #[test]
    fn set_vector_is_a_no_op_for_a_missing_row_and_refuses_a_bad_vector() {
        let d = tmpdir("set-vector-refuse");
        let mut s = open_flat(&d);
        add_chunk(&mut s, mk("a", "the convention is tabs", vec![])).unwrap();
        assert!(
            !set_vector(&mut s, "absent", &[1.0], TEST_MODEL).unwrap(),
            "a missing row is a no-op, not a failure"
        );
        assert_eq!(size(&s), 1);
        assert!(set_vector(&mut s, "a", &[], TEST_MODEL).is_err());
        assert!(set_vector(&mut s, "a", &[1.0], "").is_err());
        assert_eq!(s.chunks[0].model, None, "a refused write must not relabel");
    }

    /// An index-reading store whose row storage is `d`, with `chunks` preloaded by the caller — the
    /// shape the sqlite arm of `set_vector` takes, without a migration to get there.
    fn open_indexed(d: &Path, chunks: Vec<Chunk>) -> VectorStore {
        let db = match crate::sqlite::open(d) {
            crate::sqlite::Open::Ok(db) => db,
            crate::sqlite::Open::FellBack(err) => panic!("index unusable: {err}"),
        };
        let mut store = VectorStore {
            dir: d.to_path_buf(),
            file: d.join("chunks.jsonl"),
            chunks,
            stats: CorpusStats::new(),
            db: Some(db),
            by_rowid: HashMap::new(),
            reads_from_index: true,
        };
        let indexed: Vec<(u64, String)> = store
            .chunks
            .iter()
            .filter_map(|c| Some((c.rowid_of()?, store.text(c)?.into_owned())))
            .collect();
        for (i, (rowid, text)) in indexed.into_iter().enumerate() {
            store.by_rowid.insert(rowid, i);
            store.stats.add_doc(&text);
        }
        store
    }

    /// #289: on the index there is no flat line to be missing from, so an id it does not hold is a
    /// row to **create**, not a row that is gone — the vector was already paid for by an embed round
    /// trip and dropping it is the one thing the drain must not do.
    #[test]
    fn set_vector_inserts_a_row_the_index_lacks() {
        let d = tmpdir("set-vector-insert");
        std::fs::create_dir_all(&d).unwrap();
        let mut s = open_indexed(&d, Vec::new());
        assert_eq!(size(&s), 0);

        assert!(
            set_vector(&mut s, "backfilled", &[1.0, 0.0], TEST_MODEL).unwrap(),
            "the row is created rather than reported gone"
        );
        assert_eq!(
            size(&s),
            1,
            "and it is resident, so the same turn recalls it"
        );
        assert_eq!(s.chunks[0].id, "backfilled");
        assert_eq!(s.chunks[0].vec, vec![1.0, 0.0]);
        let db = s.db.clone().unwrap();
        assert_eq!(
            db.len().unwrap(),
            1,
            "the row is durable, not only resident"
        );
        // Placed in the dense index, which is the whole point of keeping the vector.
        assert_eq!(
            db.dense_len().unwrap(),
            1,
            "and it is rankable, not just stored"
        );

        // A second pass over the same id supersedes in place, exactly as on a present row.
        assert!(set_vector(&mut s, "backfilled", &[0.0, 1.0], TEST_MODEL).unwrap());
        assert_eq!(db.len().unwrap(), 1, "a repeat is not a second row");
    }

    /// #289's sibling hole: the store still holds the row but the index lost it behind its back. The
    /// `UPDATE` matched nothing and answered `true` anyway, so the vector went into memory and was
    /// lost again at the next open.
    #[test]
    fn set_vector_reinserts_a_row_the_index_lost_behind_the_store() {
        let d = tmpdir("set-vector-reinsert");
        std::fs::create_dir_all(&d).unwrap();
        let mut seed = open_indexed(&d, Vec::new());
        add_chunk(&mut seed, mk("a", "the convention is tabs", vec![])).unwrap();
        let db = seed.db.clone().unwrap();
        // The index loses the row; this store does not re-read, so it still holds it — and its
        // locator now reads back nothing, which is the state that used to error the write.
        assert!(db.delete("a").unwrap());
        assert_eq!(db.len().unwrap(), 0);
        let mut s = open_indexed(&d, seed.chunks);
        assert!(s.text(&s.chunks[0]).is_none(), "its text is unreachable");

        assert!(set_vector(&mut s, "a", &[1.0, 0.0], TEST_MODEL).unwrap());
        assert_eq!(db.len().unwrap(), 1, "the row is back in the index");
        assert_eq!(size(&s), 1, "and still exactly once in memory");
        let (_, row) = db.rows().unwrap().into_iter().next().unwrap();
        assert_eq!(row.vec, crate::sqlite::encode_vec(&[1.0, 0.0]));
        assert_eq!(db.dense_len().unwrap(), 1, "with its dense entry");
        // The text went with the hosting a deleted row, so the re-created one is blank — sparse
        // recall on it is lost, which is honest, and the dense half still ranks the row.
        let locator = s.chunks[0].rowid_of().unwrap();
        assert_eq!(
            s.by_rowid.get(&locator),
            Some(&0),
            "the locator is the new row"
        );
        assert_eq!(s.text(&s.chunks[0]).as_deref(), Some(""));
    }

    // ---------------------------------------------------------------- #289: the index never lags

    /// Build an index holding `ids` as SPARSE rows, write a verified marker over it, and return the
    /// directory — the state right before a backfill, which is where #289's lag is created.
    fn verified_sparse(name: &str, ids: &[&str]) -> PathBuf {
        let d = tmpdir(name);
        std::fs::create_dir_all(&d).unwrap();
        let mut file = String::new();
        for id in ids {
            file.push_str(&row_json(id, &format!("text of {id}"), &[]));
            file.push('\n');
        }
        std::fs::write(crate::migration::jsonl_path(&d), file).unwrap();
        match crate::sqlite::open(&d) {
            crate::sqlite::Open::Ok(db) => {
                for (i, id) in ids.iter().enumerate() {
                    db.insert_chunk(id, &format!("text of {i}"), &[], None, None, None)
                        .unwrap();
                }
            }
            crate::sqlite::Open::FellBack(err) => panic!("index unusable: {err}"),
        }
        let mut marker = crate::migration::State::running(ids.len());
        marker.state = "complete".to_string();
        marker.verified = true;
        // #428: a verified marker records the identity of the store it verified, and the open now
        // checks the flat store still answers to it — so the fixture must record a marker that really
        // describes its own jsonl, the way the parity gate's marker does.
        marker.count = ids.len();
        marker.index_sha = Some(crate::migration::ids_sha(
            ids.iter().map(|id| (*id).to_string()),
        ));
        crate::migration::write(&d, &marker).unwrap();
        d
    }

    /// Drop one row's `vec0` entry behind the store's back, with an already-committed vector in
    /// `chunks` — exactly the half-write a kill between the two transactions leaves.
    fn unindex_vec0(d: &Path, id: &str) {
        let db = match crate::sqlite::open(d) {
            crate::sqlite::Open::Ok(db) => db,
            crate::sqlite::Open::FellBack(err) => panic!("index unusable: {err}"),
        };
        let conn = rusqlite::Connection::open(db.path()).unwrap();
        // `vec_dim` is nullable, and `insert_chunk` here leaves it unset, so the blob's own length is
        // the width — the same fallback the production restore makes.
        let (rowid, dim, bytes): (i64, Option<i64>, Vec<u8>) = conn
            .query_row(
                "SELECT rowid, vec_dim, vec FROM chunks WHERE id = ?1",
                rusqlite::params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(bytes.len() % 4, 0, "a vector blob is f32-wide");
        let width = match dim {
            Some(dim) if dim > 0 => dim as usize,
            _ => bytes.len() / 4,
        };
        conn.execute(
            &format!(
                "DELETE FROM {} WHERE rowid = ?1",
                crate::sqlite::vec_table(width)
            ),
            rusqlite::params![rowid],
        )
        .unwrap();
    }

    fn indexed_vectors(s: &VectorStore) -> usize {
        s.chunks.iter().filter(|c| !c.vec.is_empty()).count()
    }

    /// #289's first half: a store that started SPARSE and was then backfilled must end with the
    /// dense index exactly as long as the store. Before the upsert the backfill's vector reached the
    /// row and never the `vec0` table, so a run of them left vitals FAILing on a lag nothing had
    /// caught up.
    #[test]
    fn a_sparse_row_backfilled_leaves_the_dense_index_level_with_the_store() {
        let d = verified_sparse("backfill-level", &["a", "b"]);
        let mut s = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        assert!(s.reads_from_index, "the marker is the read switch");
        let db = s.db.clone().unwrap();
        assert_eq!(db.dense_len().unwrap(), 0, "both rows start sparse");

        assert!(set_vector(&mut s, "a", &[1.0, 0.0], TEST_MODEL).unwrap());
        assert!(set_vector(&mut s, "b", &[0.0, 1.0], TEST_MODEL).unwrap());

        assert_eq!(indexed_vectors(&s), 2);
        assert_eq!(
            db.dense_len().unwrap(),
            indexed_vectors(&s),
            "every vector the store holds is in the index, so vitals can only pass"
        );
        assert_eq!(
            db.knn(&[1.0, 0.0], Some(TEST_MODEL), 5).unwrap().len(),
            2,
            "and both are rankable"
        );
    }

    /// #289's second half, and the one the upsert cannot cover: the process died BETWEEN a row's two
    /// writes, so the vector is durable and the `vec0` entry is not. The next start has to notice and
    /// insert only the missing entry — without a reindex, and without a second copy of any row.
    #[test]
    fn a_mid_write_kill_is_caught_up_on_the_next_start() {
        let d = verified_sparse("catch-up-start", &["kept", "torn"]);
        // Through `set_vector`, not `insert_chunk`: `verified_sparse` has already created both rows,
        // and `insert` returns early on an id it finds, so a second `insert_chunk` would never set
        // the vector. Both rows start empty, so both inserts here take the INSERT branch of the
        // index and the store ends level; the kill below then takes `torn`'s entry back out.
        {
            let mut s = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
            assert!(s.reads_from_index, "the marker is the read switch");
            assert!(set_vector(&mut s, "kept", &[1.0, 0.0], TEST_MODEL).unwrap());
            assert!(set_vector(&mut s, "torn", &[0.0, 1.0], TEST_MODEL).unwrap());
            unindex_vec0(&d, "torn");
        }
        // The kill: `torn`'s vector committed, its `vec0` entry did not.
        unindex_vec0(&d, "torn");
        let before = match crate::sqlite::open(&d) {
            crate::sqlite::Open::Ok(db) => (db.len().unwrap(), db.dense_len().unwrap()),
            crate::sqlite::Open::FellBack(err) => panic!("index unusable: {err}"),
        };
        assert_eq!(before, (2, 1), "one vector durable, one unrankable");

        let s = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        assert!(s.reads_from_index);
        // The repair runs off the open, so the assertion waits on it rather than on the clock: a
        // catch-up that never finished must fail here, not pass by luck.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let db = s.db.clone().unwrap();
        while db.dense_len().unwrap() < 2 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            db.dense_len().unwrap(),
            indexed_vectors(&s),
            "the torn entry was caught up on its own"
        );
        assert_eq!(db.len().unwrap(), 2, "by insertion, not a second row");
        assert_eq!(
            db.knn(&[0.0, 1.0], Some(TEST_MODEL), 5).unwrap().len(),
            2,
            "and the row ranks again"
        );
        // And the repair left its record: `vitals` is a different process and can only know the lag
        // was answered from here, so a finished catch-up must not be faintly visible as anything
        // else — a `done` record reads as unrecorded, i.e. "the counts decide". Waited for on its
        // own deadline because the record is written AFTER the last INSERT commits, so a read taken
        // the instant `dense_len` is level can still be looking at `running`.
        let mut done = String::new();
        while std::time::Instant::now() < deadline {
            done = std::fs::read_to_string(catch_up_path(&d)).unwrap_or_default();
            if done.contains(r#""state":"done""#) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(done.contains(r#""state":"done""#), "{done}");
        assert!(done.contains(r#""restored":1"#), "{done}");
        assert_eq!(catch_up_verdict(&d), CatchUpVerdict::Unrecorded);
    }

    /// The record is what turns a short index from a FAIL into a WARN, so each state has to read
    /// back as the arm `vitals` acts on — and a `running` record left by a process that died must
    /// not go on claiming the repair forever.
    #[test]
    fn a_catch_up_record_reads_as_running_failed_or_stale() {
        let d = tmpdir("catch-up-verdict");
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(
            catch_up_verdict(&d),
            CatchUpVerdict::Unrecorded,
            "no record means nothing has reached the lag"
        );

        record_catch_up(&d, "running", 4, 1, None);
        assert_eq!(
            catch_up_verdict(&d),
            CatchUpVerdict::CatchingUp {
                behind: 4,
                restored: 1
            },
            "an attempt in hand is what the WARN reports, with its progress"
        );

        record_catch_up(&d, "failed", 4, 0, Some("disk full"));
        assert_eq!(
            catch_up_verdict(&d),
            CatchUpVerdict::Failed {
                reason: "disk full".to_string()
            },
            "a failure keeps its reason, so the FAIL can say why"
        );

        // A `running` record written long enough ago belongs to a process that is gone: the repair it
        // describes is not coming, and calling that "catching up" would WARN indefinitely.
        record_catch_up(&d, "running", 4, 0, None);
        let stale = catch_up_path(&d);
        std::fs::write(
            &stale,
            format!(
                r#"{{"state":"running","behind":4,"restored":0,"at":{}}}"#,
                catch_up_now().saturating_sub(CATCH_UP_STALE_SECS + 1)
            ),
        )
        .unwrap();
        assert!(
            matches!(catch_up_verdict(&d), CatchUpVerdict::Failed { .. }),
            "a stale running record is a failure, not a repair in progress"
        );

        // A torn or garbled record is the same as none: the counts still decide, and it never panics.
        std::fs::write(&stale, "not json").unwrap();
        assert_eq!(catch_up_verdict(&d), CatchUpVerdict::Unrecorded);
    }

    // ---------------------------------------------------------------- #252: the silent migration

    /// Seed a flat store with `ids` rows, returning the directory. Held through the hold file by
    /// [`hold`] so a test drives the migrator's phases instead of racing its clock.
    fn seeded(name: &str, ids: &[&str]) -> PathBuf {
        let d = tmpdir(name);
        std::fs::create_dir_all(&d).unwrap();
        let mut file = String::new();
        for id in ids {
            file.push_str(&row_json(id, &format!("text of {id}"), &[1.0, 0.0]));
            file.push('\n');
        }
        std::fs::write(crate::migration::jsonl_path(&d), file).unwrap();
        d
    }

    /// Put the deterministic pause in place: a migrator that reaches the lock waits here.
    fn hold(dir: &Path) {
        std::fs::write(crate::migration::hold_path(dir), b"").unwrap();
    }

    /// Release it, and wait for the held migrator to be done.
    ///
    /// #592: "done" means the rebuild lock is FREE, not merely that a terminal marker is on disk.
    /// The migrator writes its terminal marker from inside its critical section and drops the lock
    /// only when it returns, so a caller that takes the lock next (the drift test does) could win
    /// the marker-wait and lose the lock. Poll the lock as well, so the release is waited for too.
    fn release_and_wait(dir: &Path) {
        let _ = std::fs::remove_file(crate::migration::hold_path(dir));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            if crate::migration::read(dir).is_some_and(|s| !s.is_running())
                && crate::migration::try_lock(dir).is_some()
            {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the migration never reached a terminal state");
    }

    /// #592: the seed migrator writes its terminal marker while it still holds the rebuild lock, so
    /// "the marker is terminal" must not be enough for [`release_and_wait`] to return. The holder
    /// here takes the lock on its own thread, writes the marker, keeps the lock ~100 ms and only
    /// then releases it. Taking the lock INSIDE the thread keeps `Lock` off the move: it is only
    /// `Send` on Unix.
    #[test]
    fn release_and_wait_waits_for_the_rebuild_lock_not_only_the_marker() {
        let d = tmpdir("release-wait-lock");
        std::fs::create_dir_all(&d).unwrap();
        let for_thread = d.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let releaser = std::thread::spawn(move || {
            let held = crate::migration::try_lock(&for_thread)
                .expect("the holder thread takes the rebuild lock");
            tx.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(100));
            drop(held);
        });
        rx.recv().unwrap();
        crate::migration::write(&d, &crate::migration::State::ended("complete", None, 0, 0)).ok();
        release_and_wait(&d);
        assert!(
            crate::migration::try_lock(&d).is_some(),
            "release_and_wait returned while the migrator still held the rebuild lock"
        );
        releaser.join().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    fn index_rows(dir: &Path) -> usize {
        match crate::sqlite::open(dir) {
            crate::sqlite::Open::Ok(db) => db.len().unwrap(),
            crate::sqlite::Open::FellBack(err) => panic!("index unusable: {err}"),
        }
    }

    fn lines(dir: &Path) -> usize {
        std::fs::read_to_string(crate::migration::jsonl_path(dir))
            .map(|t| t.lines().filter(|l| !l.trim().is_empty()).count())
            .unwrap_or(0)
    }

    /// Requirement 2, the whole point: on the first start the store is handed back with the turn
    /// free to run — the import is behind it, on a thread nobody joins — and recall answers from the
    /// JSONL until a LATER open sees the marker verified. Only then does it switch.
    #[test]
    fn the_first_start_does_not_block_and_recall_reads_jsonl_until_the_switch() {
        let d = seeded("first-start", &["a", "b"]);
        hold(&d);
        let s = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        assert!(
            !s.reads_from_index,
            "an unverified index must not be the read store yet"
        );
        // The turn runs: recall answers, out of the JSONL that was loaded.
        let hits = search(&s, None, "text of a", 2);
        assert_eq!(hits.len(), 2, "recall must answer while the import runs");
        assert_eq!(hits[0].id(), "a");
        // The import is still parked on the hold, i.e. it really is off this path.
        assert_eq!(
            index_rows(&d),
            0,
            "nothing is imported while the hold is up"
        );

        release_and_wait(&d);
        let after = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        assert!(
            after.reads_from_index,
            "a verified marker is the switch: reads must come from the index now"
        );
        assert_eq!(search(&after, None, "text of b", 2)[0].id(), "b");
    }

    /// Requirement 2's other half: a session that cannot take the lock stays on the JSONL and asks
    /// again next start — it never waits. And with the lock free, two sessions race it and the store
    /// is still imported exactly once (never two migrators at once, never a doubled row).
    #[test]
    fn only_one_session_migrates_and_the_other_stays_on_jsonl() {
        let d = seeded("one-migrator", &["a", "b", "c"]);
        let held = crate::migration::try_lock(&d).expect("the test takes the lock");
        let loser = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        assert!(!loser.reads_from_index);
        assert_eq!(index_rows(&d), 0, "it must not interleave with the holder");
        drop(held);

        // Now free: two concurrent starts, both spawning a migrator.
        hold(&d);
        let one = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        let two = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        release_and_wait(&d);
        // `release_and_wait` only observes the marker; a second migrator arriving later would be
        // idempotent, so the assertion that matters is the absence of a DOUBLE import.
        assert_eq!(index_rows(&d), 3, "three source rows, three index rows");
        assert_eq!(lines(&d), 3, "and the source is untouched");
        assert!(crate::migration::is_verified(&d));
        drop((one, two));
    }

    /// Requirement 3's resumability: a migrator killed part-way leaves its committed rows, and the
    /// next run picks up exactly the ones that are missing rather than starting over.
    #[test]
    fn a_killed_migration_resumes_from_where_it_stopped() {
        let d = seeded("resume", &["a", "b", "c", "d"]);
        // The crash: a first half was committed by a process that then died — marker `running`, no
        // terminal state.
        let partial = d.join("partial.jsonl");
        let all = crate::migration::jsonl_path(&d);
        let mut text = std::fs::read_to_string(&all).unwrap();
        let keep: usize = text.lines().take(2).map(|l| l.len() + 1).sum();
        text.truncate(keep);
        std::fs::write(&partial, text).unwrap();
        match crate::sqlite::open(&d) {
            crate::sqlite::Open::Ok(db) => {
                let (imported, _) = crate::sqlite::migrate_from_jsonl(&db, &partial).unwrap();
                assert_eq!(imported, 2);
            }
            crate::sqlite::Open::FellBack(err) => panic!("index unusable: {err}"),
        }
        crate::migration::write(&d, &crate::migration::State::running(4)).unwrap();
        assert_eq!(index_rows(&d), 2);
        assert!(
            !crate::migration::is_verified(&d),
            "a running marker is not a switch"
        );

        // The resume.
        hold(&d);
        let s = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        assert!(!s.reads_from_index);
        release_and_wait(&d);

        assert_eq!(index_rows(&d), 4, "all four, none doubled");
        let state = crate::migration::read(&d).expect("a terminal marker");
        assert!(state.is_verified(), "{state:?}");
        assert_eq!(
            state.imported, 2,
            "only the two missing rows were imported — it resumed, it did not restart"
        );
    }

    /// #314, the live failure: a real store's index carried a `chunks_vec_6144` table left by an
    /// older build, and every 1536-float insert was then refused with "Expected 6144 dimensions but
    /// received 1536" — the migration died at 13786/15245 with the store itself perfectly fine.
    ///
    /// The stale table must not survive the migration: it matches no row's width, nothing can ever
    /// rank in it, and while it exists the dense side is unwritable. The run must also finish, so the
    /// index count equals the store count and the marker verifies.
    #[test]
    fn a_stale_wider_vec_table_does_not_stop_the_migration() {
        // The issue's own store shape: every row is 1536-dim, and an empty `chunks_vec_6144` sits in
        // the index from an older build.
        let d = tmpdir("stale-width");
        std::fs::create_dir_all(&d).unwrap();
        let vec = [0.25_f32; 1536];
        let mut file = String::new();
        for id in ["a", "b", "c"] {
            file.push_str(&row_json(id, &format!("text of {id}"), &vec));
            file.push('\n');
        }
        std::fs::write(crate::migration::jsonl_path(&d), file).unwrap();
        // The width a 1536-float vector really is, and the table name the bug derived from its BYTE
        // length — 6144. `vec_width` gets the first right; the stale table carries the second.
        let width = crate::sqlite::vec_width(&crate::sqlite::encode_vec(&vec));
        assert_eq!(width, 1536, "1536 floats are a 1536-dim vector");
        let stale = width * 4;
        assert_eq!(stale, 6144, "the bug named the table from the byte count");
        match crate::sqlite::open(&d) {
            crate::sqlite::Open::Ok(db) => db.create_vec_table(stale).unwrap(),
            crate::sqlite::Open::FellBack(err) => panic!("index unusable: {err}"),
        }
        // The migration, from its own start, so the prune runs where it really runs.
        hold(&d);
        let _s = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        release_and_wait(&d);

        let state = crate::migration::read(&d).expect("a terminal marker");
        assert!(
            state.is_verified(),
            "the run must verify, not fail on a dimension mismatch: {state:?}"
        );
        assert_eq!(
            index_rows(&d),
            lines(&d),
            "the index must hold every row in the store"
        );
        let conn = rusqlite::Connection::open(crate::sqlite::index_path(&d)).unwrap();
        assert!(
            !crate::sqlite::vec_table_exists(&conn, stale),
            "the stale table must be dropped, not left for the next insert to pick"
        );
        assert!(
            crate::sqlite::vec_table_exists(&conn, 1536),
            "the real width table must exist — that is where the vectors belong"
        );
    }

    /// Requirement 3's gate, called directly: an id the index does not have, or one it has
    /// spuriously, is a mismatch; agreement is not.
    #[test]
    fn the_parity_gate_refuses_a_different_id_set() {
        let d = seeded("parity", &["a", "b"]);
        let jsonl = crate::migration::jsonl_path(&d);
        let db = match crate::sqlite::open(&d) {
            crate::sqlite::Open::Ok(db) => db,
            crate::sqlite::Open::FellBack(err) => panic!("index unusable: {err}"),
        };
        crate::sqlite::migrate_from_jsonl(&db, &jsonl).unwrap();
        assert_eq!(
            verify_parity(&d, &db, &jsonl).unwrap(),
            2,
            "agreement passes"
        );

        // The index gains a row the store does not have.
        db.insert_chunk("ghost", "not in the store", &[], None, None, None)
            .unwrap();
        let err = verify_parity(&d, &db, &jsonl).unwrap_err();
        assert!(err.contains("parity mismatch"), "{err}");
        assert!(
            err.contains("1 extra"),
            "the direction must be named: {err}"
        );
    }

    /// The gate against a store that has REWRITTEN chunks — the live failure (#271): 29763 lines
    /// over 13545 ids. The index holds one row per id, so a line-count id set always read as
    /// "0 missing, 0 extra" only by luck and otherwise failed the migration every start. The
    /// effective id set is last-wins, exactly the loader's rule, so this passes.
    ///
    /// Every row repeats the token `chunk` so the probe's recall half is comparable at all: the
    /// index nominates through FTS and the flat side through a full scan, so a store whose texts
    /// share nothing makes the index nominate only its exact match while the scan still returns
    /// everything up to `k`.
    #[test]
    fn a_store_with_rewritten_ids_passes_parity() {
        let d = tmpdir("parity-rewritten");
        std::fs::create_dir_all(&d).unwrap();
        let jsonl = crate::migration::jsonl_path(&d);
        // `a` is written twice (a supersede) and `b` once: two ids, three lines.
        let mut text = String::new();
        for line in [
            row_json("a", "chunk first", &[1.0, 0.0]),
            row_json("b", "chunk only", &[0.0, 1.0]),
            row_json("a", "chunk rewritten", &[1.0, 0.0]),
        ] {
            text.push_str(&line);
            text.push('\n');
        }
        std::fs::write(&jsonl, text).unwrap();
        assert_eq!(lines(&d), 3);

        let db = match crate::sqlite::open(&d) {
            crate::sqlite::Open::Ok(db) => db,
            crate::sqlite::Open::FellBack(err) => panic!("index unusable: {err}"),
        };
        crate::sqlite::migrate_from_jsonl(&db, &jsonl).unwrap();
        assert_eq!(db.len().unwrap(), 2, "one row per id, not one per line");
        assert_eq!(
            verify_parity(&d, &db, &jsonl).unwrap(),
            2,
            "the rewritten store is the id set the index holds"
        );
    }

    /// `dynmem migrate --status`'s measurement (#314): a healthy store reads healthy, and each way
    /// the store can be wrong is named rather than folded into one "not ready".
    ///
    /// The read-only half is the point — this must be runnable against a live store, so it opens the
    /// index without `prepare` and creates nothing. A store with no index gets the error, not a
    /// freshly created one.
    #[test]
    fn the_status_check_names_each_way_a_store_is_unready() {
        let d = seeded("status", &["a", "b", "c"]);
        let jsonl = crate::migration::jsonl_path(&d);

        // No index yet: a fact, and nothing is created by looking.
        let none = index_status(&d);
        assert!(!none.index_exists);
        assert!(!none.is_healthy());
        assert!(none.error.unwrap().contains("no index"));
        assert!(
            !crate::sqlite::index_path(&d).exists(),
            "the status check must not create an index"
        );

        let db = match crate::sqlite::open(&d) {
            crate::sqlite::Open::Ok(db) => db,
            crate::sqlite::Open::FellBack(err) => panic!("index unusable: {err}"),
        };
        crate::sqlite::migrate_from_jsonl(&db, &jsonl).unwrap();
        let ok = index_status(&d);
        assert!(ok.error.is_none(), "{:?}", ok.error);
        assert_eq!((ok.index_rows, ok.store_rows), (Some(3), Some(3)));
        assert!(ok.missing_from_index.is_empty() && ok.extra_in_index.is_empty());
        assert_eq!(
            ok.vectors_stored, ok.vectors_expected,
            "the dense lag reads 0"
        );
        assert_eq!(
            ok.probes.len(),
            3,
            "every row is sampled on a store this small"
        );
        assert!(
            ok.probes.iter().all(StatusProbe::agrees),
            "identical stores agree"
        );
        assert!(ok.is_healthy());

        // An id the index invents, then one it lost: each is reported on its own side.
        db.insert_chunk("ghost", "not in the store", &[], None, None, None)
            .unwrap();
        let extra = index_status(&d);
        assert_eq!(extra.extra_in_index, vec!["ghost".to_string()]);
        assert!(extra.missing_from_index.is_empty());
        assert!(!extra.is_healthy());

        let extra_db = match crate::sqlite::open(&d) {
            crate::sqlite::Open::Ok(db) => db,
            crate::sqlite::Open::FellBack(err) => panic!("index unusable: {err}"),
        };
        extra_db.delete("a").unwrap();
        let missing = index_status(&d);
        assert_eq!(missing.missing_from_index, vec!["a".to_string()]);
        assert!(!missing.is_healthy());
    }

    /// After a verified rollout the flat store is `chunks.jsonl.bak`, not `chunks.jsonl` — the live
    /// path renames it. Comparing against the live name alone would make every healthy post-rollout
    /// store read "no store", which is exactly the state the check is asked to confirm.
    #[test]
    fn the_status_check_reads_the_retired_flat_store() {
        let d = seeded("status-bak", &["a", "b"]);
        let live = crate::migration::jsonl_path(&d);
        let db = match crate::sqlite::open(&d) {
            crate::sqlite::Open::Ok(db) => db,
            crate::sqlite::Open::FellBack(err) => panic!("index unusable: {err}"),
        };
        crate::sqlite::migrate_from_jsonl(&db, &live).unwrap();
        std::fs::rename(&live, d.join(crate::migration::JSONL_BAK)).unwrap();

        let status = index_status(&d);
        assert!(status.error.is_none(), "{:?}", status.error);
        assert_eq!(status.store_rows, Some(2), "the .bak is the store now");
        assert!(status.is_healthy());
    }

    /// The classification the gate turns on. Both mismatch shapes race a concurrent dual-write and
    /// must retry; a read-side failure must not, since retrying a broken index only costs three
    /// attempts before the same refusal.
    ///
    /// The recall half used to prefix `recall parity mismatch`, which the old
    /// `starts_with("parity mismatch")` test did not match: a live store that lost the recall race
    /// on its first shot failed the migration outright.
    #[test]
    fn both_parity_mismatch_shapes_retry_and_read_failures_do_not() {
        for racing in [
            "parity mismatch: the index holds 1 id(s), the store 2 — 1 missing, 0 extra",
            "parity mismatch: recall missing \"chunk\" from the index for \"chunk\": index [], store [\"a\"]",
            "parity misrank for \"chunk\": index [\"a\", \"b\"], store [\"b\", \"a\"]",
        ] {
            assert!(parity_retryable(racing), "must retry: {racing}");
        }
        for immediate in [
            "the index could not be read for verification: disk I/O error",
            "chunks.jsonl is unreadable: no such file",
            "the probe copy failed: No space left on device",
        ] {
            assert!(!parity_retryable(immediate), "must not retry: {immediate}");
        }
    }

    /// #314: the probe compared the index's FTS5 `bm25` against the JSONL scan's [`Bm25Query`] — two
    /// different scorers — and called the difference a misrank on a real store.
    ///
    /// FTS5's `bm25` is not Jack's: it applies its built-in `k1 = 1.2` (the parity SQL passes no
    /// `k1`) and clamps its IDF at `1e-6`, while the scan uses `BM25_K1 = 1.5` and
    /// `ln(1 + (n - nt + 0.5)/(nt + 0.5))`, positive for every term. When a term the whole corpus
    /// carries ("the" in a transcript store) scores `1e-6` on one side and `0.17` on the other, a
    /// short keyword-ish doc outranks a dense one and the top-5 reorders. Neither corpus nor ids are
    /// at fault: the two sides simply never used one scorer.
    ///
    /// The corpus below is deliberately small and the top-5 is a genuine cut (10 docs), so the swap
    /// at the top is a real disagreement rather than the whole set fitting under `k`.
    #[test]
    fn the_parity_probe_scores_both_sides_with_one_bm25() {
        let d = tmpdir("parity-bm25-scorer");
        std::fs::create_dir_all(&d).unwrap();
        let jsonl = crate::migration::jsonl_path(&d);
        let docs: Vec<(&str, &str)> = vec![
            ("a", "the the alpha y z w x y"),
            ("b", "the alpha x y x"),
            ("c", "the z x"),
            ("e", "the the"),
            ("f", "alpha y"),
            ("g", "the"),
            ("h", "qq rr"),
            ("i", "ss tt uu"),
            ("j", "vv"),
            ("k", "ww xx"),
        ];
        let text: String = docs
            .iter()
            .map(|(id, body)| format!("{}\n", row_json(id, body, &[1.0, 0.0])))
            .collect();
        std::fs::write(&jsonl, &text).unwrap();
        let db = match crate::sqlite::open(&d) {
            crate::sqlite::Open::Ok(db) => db,
            crate::sqlite::Open::FellBack(err) => panic!("index unusable: {err}"),
        };
        crate::sqlite::migrate_from_jsonl(&db, &jsonl).unwrap();

        // First, show the disagreement is REAL: FTS5's own `bm25` order differs from the store's on
        // this corpus. Taken straight from `db.fts`, not from `search` — since the fix, `search`
        // no longer returns FTS5's order, so asserting `search(indexed) != search(flat)` would now
        // prove nothing. The store is loaded from the index so `by_rowid` resolves the rowids.
        let mut fts_store = open_indexed(&d, Vec::new());
        fts_store.load_from(&db).unwrap();
        let fts_order: Vec<String> = db
            .fts("the alpha", PARITY_WINDOW)
            .unwrap()
            .into_iter()
            .filter_map(|(rowid, _)| fts_store.by_rowid.get(&rowid).copied())
            .map(|i| fts_store.chunks[i].id.clone())
            .take(5)
            .collect();
        let store_order: Vec<String> = {
            let flat = open_flat(&d);
            search(&flat, None, "the alpha", 5)
                .iter()
                .map(|h| h.id().to_string())
                .collect()
        };
        assert_ne!(
            fts_order, store_order,
            "FTS5's own scorer must disagree with Jack's here, or the test proves nothing"
        );

        // Now the point: the LIVE index recall must give the store's order, because both sides run
        // the store's own BM25 (#314). Not a gate-only variant — this is the path a session uses.
        let index_order: Vec<String> = search(&fts_store, None, "the alpha", 5)
            .iter()
            .map(|h| h.id().to_string())
            .collect();
        assert_eq!(
            index_order, store_order,
            "live index recall must rank exactly as the store does"
        );
        assert_eq!(verify_parity(&d, &db, &jsonl).unwrap(), docs.len());
    }

    /// #314's live shape: rows are appended and dual-written WHILE the migration is inside the gate,
    /// and the gate must still verify. The store's newest rows belong to a session writing through
    /// the migration, so the probe's frozen copy and its index can disagree about a row that is
    /// legitimately in both. The retry absorbs it, and the marker must say so rather than fail.
    #[test]
    fn a_row_appended_mid_gate_does_not_fail_the_migration() {
        let d = tmpdir("parity-mid-gate");
        std::fs::create_dir_all(&d).unwrap();
        let jsonl = crate::migration::jsonl_path(&d);
        let mut text = String::new();
        for (id, vec) in [("a", [1.0, 0.0]), ("b", [0.0, 1.0])] {
            text.push_str(&row_json(id, "chunk", &vec));
            text.push('\n');
        }
        std::fs::write(&jsonl, &text).unwrap();
        let db = match crate::sqlite::open(&d) {
            crate::sqlite::Open::Ok(db) => db,
            crate::sqlite::Open::FellBack(err) => panic!("index unusable: {err}"),
        };
        crate::sqlite::migrate_from_jsonl(&db, &jsonl).unwrap();
        assert_eq!(verify_parity(&d, &db, &jsonl).unwrap(), 2);

        // A session appends a newer row and dual-writes it — the store first, the index second, as
        // the live path does. Seen at this instant the id sets differ by exactly one.
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&jsonl)
            .unwrap();
        f.write_all(format!("{}\n", row_json("c", "chunk newest", &[1.0, 0.0])).as_bytes())
            .unwrap();
        let _ = verify_parity(&d, &db, &jsonl).unwrap_err();
        db.insert_chunk("c", "chunk newest", &[1.0, 0.0], None, None, None)
            .unwrap();
        // Both stores hold all three: the row was in flight, not lost.
        assert_eq!(
            verify_parity(&d, &db, &jsonl).unwrap(),
            3,
            "a row written throughout belongs in both stores and verifies"
        );
    }

    /// The gate's outcome branch must record the size of the index it refused. `ended` leaves
    /// `count` at 0, so a failed run used to read `count=0` next to `imported=1534` and looked like
    /// an import that landed nothing — while the actual disagreement was elsewhere.
    #[test]
    fn a_failed_marker_reports_the_index_size_beside_the_import() {
        let d = tmpdir("parity-failed-count");
        std::fs::create_dir_all(&d).unwrap();
        let jsonl = crate::migration::jsonl_path(&d);
        let mut text = String::new();
        for id in ["a", "b"] {
            text.push_str(&row_json(id, "chunk", &[1.0, 0.0]));
            text.push('\n');
        }
        std::fs::write(&jsonl, text).unwrap();
        let db = match crate::sqlite::open(&d) {
            crate::sqlite::Open::Ok(db) => db,
            crate::sqlite::Open::FellBack(err) => panic!("index unusable: {err}"),
        };
        crate::sqlite::migrate_from_jsonl(&db, &jsonl).unwrap();
        // Force the gate to refuse: the index gains a row the store does not have.
        db.insert_chunk("ghost", "x", &[], None, None, None)
            .unwrap();
        let mut ended = crate::migration::State::ended(
            "failed",
            Some(verify_parity(&d, &db, &jsonl).unwrap_err()),
            2,
            2,
        );
        ended.count = db.len().unwrap();
        assert_eq!(ended.count, 3, "the marker must name the index's real size");
        assert!(!ended.is_verified());
    }

    /// The whole run end to end over a store that has rewritten a chunk — the live shape (#271:
    /// 29763 lines, 13545 ids). `total` must be the effective id count, the gate must pass, and the
    /// marker must carry the import rather than fail the start forever.
    #[test]
    fn a_rewritten_store_migrates_and_verifies() {
        let d = tmpdir("rewritten-e2e");
        std::fs::create_dir_all(&d).unwrap();
        let jsonl = crate::migration::jsonl_path(&d);
        let mut text = String::new();
        for line in [
            row_json("a", "chunk first", &[1.0, 0.0]),
            row_json("b", "chunk only", &[0.0, 1.0]),
            row_json("a", "chunk rewritten", &[1.0, 0.0]),
        ] {
            text.push_str(&line);
            text.push('\n');
        }
        std::fs::write(&jsonl, text).unwrap();

        hold(&d);
        let _s = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        release_and_wait(&d);

        let state = crate::migration::read(&d).expect("a terminal marker");
        assert!(state.is_verified(), "{state:?}");
        assert_eq!(state.total, 2, "the two ids, not the three lines");
        assert_eq!(state.imported, 2, "and both landed");
        assert_eq!(index_rows(&d), 2, "one row per id");
        // Last-wins, exactly as the loader would serve it: the later line's text, not the first's.
        match crate::sqlite::open(&d) {
            crate::sqlite::Open::Ok(db) => {
                let row = db.rows().unwrap().into_iter().find(|(_, r)| r.id == "a");
                assert_eq!(
                    row.map(|(_, r)| r.text),
                    Some("chunk rewritten".to_string())
                );
            }
            crate::sqlite::Open::FellBack(err) => panic!("index unusable: {err}"),
        }
    }

    /// Requirement 4, first half: the version that migrated never deletes — and the next one does,
    /// but only from a VERIFIED marker.
    #[test]
    fn the_migrating_version_never_deletes_and_the_next_one_needs_verified() {
        let d = seeded("delete-rule", &["a"]);
        hold(&d);
        let _s = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        release_and_wait(&d);
        let jsonl = crate::migration::jsonl_path(&d);
        assert!(jsonl.is_file());

        // Same version: still there, even though it is verified.
        maybe_remove_flat_store(&d);
        assert!(jsonl.is_file(), "the migrating version never deletes");

        // A later version, but the marker is not verified: not yet.
        let mut state = crate::migration::read(&d).unwrap();
        state.migrated_by = "0.0.0-a-later-build".to_string();
        state.verified = false;
        crate::migration::write(&d, &state).unwrap();
        maybe_remove_flat_store(&d);
        assert!(jsonl.is_file(), "an unverified marker deletes nothing");

        // A later version and verified: renamed, and only the `.bak` now.
        state.verified = true;
        crate::migration::write(&d, &state).unwrap();
        maybe_remove_flat_store(&d);
        assert!(!jsonl.is_file());
        assert!(
            d.join(crate::migration::JSONL_BAK).is_file(),
            "kept to roll back"
        );
    }

    /// Requirement 4, second half: a verified marker describes the index its run wrote. A rebuild that
    /// changed the rows leaves the marker standing, and the flat store must survive under it.
    #[test]
    fn a_stale_marker_does_not_delete_the_flat_store() {
        let d = seeded("stale-marker", &["a", "b"]);
        hold(&d);
        let _s = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        release_and_wait(&d);
        let mut state = crate::migration::read(&d).unwrap();
        assert!(state.is_verified());
        state.migrated_by = "0.0.0-a-later-build".to_string();
        crate::migration::write(&d, &state).unwrap();

        // Someone rebuilt the index and it no longer matches the marker.
        match crate::sqlite::open(&d) {
            crate::sqlite::Open::Ok(db) => {
                db.insert_chunk("extra", "added after the marker", &[], None, None, None)
                    .unwrap();
            }
            crate::sqlite::Open::FellBack(err) => panic!("index unusable: {err}"),
        }
        maybe_remove_flat_store(&d);
        assert!(
            crate::migration::jsonl_path(&d).is_file(),
            "the marker no longer describes this index, so the source must be kept"
        );
    }

    /// Wait for a verified marker on `dir`, up to a deadline. The repair runs off the open, so a
    /// test waits on the outcome rather than on the clock.
    fn wait_verified(dir: &Path) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            if crate::migration::is_verified(dir) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        crate::migration::is_verified(dir)
    }

    /// #428: the verified marker is a claim about the index its run wrote, not a licence to trust it
    /// for ever. A `chunks.jsonl` that has grown since the marker was written must NOT leave the
    /// stale index serving reads: the jsonl-only row would be invisible, and because reads come from
    /// the index, new writes would stop landing in the jsonl at all.
    ///
    /// The happy side is asserted first, so the check is not vacuous: a marker that still describes
    /// the store keeps the index trusted.
    #[test]
    fn a_verified_marker_over_a_drifted_flat_store_does_not_serve_the_index() {
        let d = seeded("drift-on-open", &["a", "b"]);
        hold(&d);
        let _ = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        release_and_wait(&d);
        assert!(crate::migration::is_verified(&d), "the migration verified");
        assert_eq!(index_rows(&d), 2, "two source ids, two index rows");

        // Happy side, before any drift: the marker describes the store, so the index is trusted.
        let clean = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        assert!(
            clean.reads_from_index,
            "a marker that still describes chunks.jsonl must keep the index trusted"
        );
        drop(clean);

        // The drift: the flat store grows a row the index does not have.
        let jsonl = crate::migration::jsonl_path(&d);
        let mut text = std::fs::read_to_string(&jsonl).unwrap();
        text.push_str(&row_json("c", "text of c", &[1.0, 0.0]));
        text.push('\n');
        std::fs::write(&jsonl, text).unwrap();

        // Hold the repair so the demotion is observable before the rebuild lands.
        hold(&d);
        let s = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        assert!(
            !s.reads_from_index,
            "#428: a jsonl the index has fallen behind must not be served from the index"
        );
        assert!(
            !crate::migration::is_verified(&d),
            "the marker is demoted, not left claiming a stale index"
        );
        let state = crate::migration::read(&d).unwrap();
        assert!(
            state
                .reason
                .as_deref()
                .is_some_and(|r| r.starts_with(DRIFT_REASON_PREFIX)),
            "the demotion carries the drift reason: {:?}",
            state.reason
        );
        // Recall answers the row only the jsonl has — the observable failure the bug produced.
        let hits = search(&s, None, "text of c", 3);
        assert!(
            hits.iter().any(|h| h.id() == "c"),
            "the jsonl-only row must be served: {:?}",
            hits.iter().map(|h| h.id().to_string()).collect::<Vec<_>>()
        );
        // The index is still open, so dual-writes stay armed while reads are on the jsonl.
        assert!(s.db.is_some(), "the index stays open for dual-writes");

        // Release the rebuild: the full reindex drops the stale index and re-verifies.
        let _ = std::fs::remove_file(crate::migration::hold_path(&d));
        assert!(wait_verified(&d), "the rebuild must re-verify the marker");
        assert_eq!(
            index_rows(&d),
            3,
            "the rebuilt index holds every id the flat store has"
        );
        assert_eq!(crate::migration::read(&d).unwrap().count, 3);
    }

    /// #428's other half: the drift check is not just a count check. The store's `count` can still
    /// agree while the id set it names has changed — the sha half has to catch it, or a swapped id
    /// reads as no drift and the index goes on serving.
    #[test]
    fn a_drifted_id_set_with_the_same_count_is_caught_by_the_sha() {
        let d = seeded("drift-same-count", &["a", "b"]);
        hold(&d);
        let _ = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        release_and_wait(&d);
        assert!(crate::migration::is_verified(&d));

        // Same count, different ids: `b` is replaced by `z`.
        let jsonl = crate::migration::jsonl_path(&d);
        let text = format!(
            "{}\n{}\n",
            row_json("a", "text of a", &[1.0, 0.0]),
            row_json("z", "text of z", &[1.0, 0.0])
        );
        std::fs::write(&jsonl, text).unwrap();

        hold(&d);
        let s = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        assert!(
            !s.reads_from_index,
            "the sha half must catch a changed id set at the same count"
        );
        assert!(!crate::migration::is_verified(&d), "the marker is demoted");
        assert!(
            search(&s, None, "text of z", 3)
                .iter()
                .any(|h| h.id() == "z"),
            "the jsonl's own row is what recall serves"
        );
        let _ = std::fs::remove_file(crate::migration::hold_path(&d));
        assert!(wait_verified(&d), "the rebuild re-verifies");
    }

    /// #631: the backend is a per-PROCESS choice (`JACK_DYNMEM_STORE`) while the store directory is
    /// shared, so a JSONL session and a SQLITE session can be writing one directory at the same
    /// time. The JSONL session appended only to `chunks.jsonl` — its store held no index handle — so
    /// its rows never reached the index the SQLITE session reads from, and the next start demoted
    /// the verified marker over the drift. Every write has to land in BOTH stores.
    #[test]
    fn two_backends_on_one_store_dir_must_not_diverge() {
        let d = seeded("two-backends", &["a", "b"]);
        hold(&d);
        let _ = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        release_and_wait(&d);
        assert!(crate::migration::is_verified(&d), "the seed migrated");

        let mut jsonl = open_vector_store_with(&d, crate::sqlite::Backend::Jsonl);
        let mut sqlite = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        assert!(
            sqlite.reads_from_index,
            "the verified index is the sqlite session's read store"
        );
        assert!(
            !jsonl.reads_from_index,
            "a jsonl session serves its reads from the flat store"
        );
        add_chunk(
            &mut jsonl,
            mk("c", "text of c from the jsonl session", vec![1.0, 0.0]),
        )
        .unwrap();
        add_chunk(
            &mut sqlite,
            mk("d", "text of d from the sqlite session", vec![1.0, 0.0]),
        )
        .unwrap();

        let ids = crate::migration::jsonl_ids(crate::migration::jsonl_path(&d)).unwrap();
        assert!(
            ids.iter().any(|id| *id == "c"),
            "the jsonl session's own row is in the flat store: {ids:?}"
        );
        assert!(
            !ids.iter().any(|id| *id == "d"),
            "and the sqlite session's write stays index-only — the flat store is retired under a \
             verified marker (#252): {ids:?}"
        );
        assert_eq!(
            index_rows(&d),
            4,
            "#631: the jsonl session's row must reach the index as well"
        );
        // Both stores hold every row either session wrote — except `d`, which is index-only by the
        // #252 design asserted above — so a rebuild over `chunks.jsonl` has nothing to re-merge and
        // nothing is left behind in one store alone.
        assert_eq!(
            crate::migration::jsonl_ids(crate::migration::jsonl_path(&d))
                .unwrap()
                .len(),
            3,
            "the flat store holds the three rows written through the jsonl session"
        );
        drop(jsonl);
        drop(sqlite);
    }

    /// #631's control: a jsonl session does not START an index. Only a verified marker — an index a
    /// sibling process has already proved — is worth keeping in step, so an unverified store keeps
    /// no index handle and the single-store behaviour is unchanged.
    #[test]
    fn a_jsonl_session_on_an_unverified_store_keeps_no_index_handle() {
        let d = seeded("jsonl-unverified", &["a", "b"]);
        let s = open_vector_store_with(&d, crate::sqlite::Backend::Jsonl);
        assert!(!crate::migration::is_verified(&d), "nothing migrated here");
        assert!(
            s.db.is_none(),
            "a jsonl session must not start an index of its own"
        );
    }

    /// #534: a drift rebuild must not wipe a memory the index alone holds. Under a verified marker
    /// `add_chunk` writes only into the index, so every chunk written since the switch has no line
    /// in `chunks.jsonl`; a rebuild that imports the jsonl alone deletes it with no backup. The row
    /// `c` is index-only and must still be there — with its text — after a drift on the flat store
    /// forces the full rebuild.
    #[test]
    fn a_drift_rebuild_keeps_an_index_only_row() {
        let d = seeded("drift-index-only", &["a", "b"]);
        hold(&d);
        let _ = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        release_and_wait(&d);
        assert!(crate::migration::is_verified(&d), "the seed migrated");

        // A verified index is the read store, so this write lands in the index alone.
        let mut verified = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        assert!(
            verified.reads_from_index,
            "the verified index is the read store"
        );
        add_chunk(
            &mut verified,
            mk("c", "text of c only in the index", vec![1.0, 0.0]),
        )
        .unwrap();
        assert_eq!(index_rows(&d), 3, "the index-only row is in the index");
        assert_eq!(lines(&d), 2, "and not in the flat store");

        // The drift: the flat store grows a row the index does not have.
        let jsonl = crate::migration::jsonl_path(&d);
        let mut text = std::fs::read_to_string(&jsonl).unwrap();
        text.push_str(&row_json("d", "text of d", &[1.0, 0.0]));
        text.push('\n');
        std::fs::write(&jsonl, text).unwrap();

        let _ = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        assert!(
            wait_verified(&d),
            "the drift rebuild re-verifies the marker"
        );
        assert_eq!(
            index_rows(&d),
            4,
            "#534: the index-only row must survive the rebuild (jsonl-only `d` joined it)"
        );
        let after = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        let hits = search(&after, None, "text of c only in the index", 4);
        assert!(
            hits.iter().any(|h| h.id() == "c"),
            "#534: the index-only memory is still recallable: {:?}",
            hits.iter().map(|h| h.id().to_string()).collect::<Vec<_>>()
        );
    }

    /// #534, security's gap 1: the invariant is "nothing is wiped without a backup". A backup that
    /// FAILS must refuse the rebuild exactly as a rescue failure does — the old path emitted a diag
    /// line and fell through to `reindex_from_jsonl`, i.e. it wiped the store without the copy it
    /// had just failed to make.
    #[test]
    fn a_drift_rebuild_refuses_to_wipe_when_the_backup_cannot_be_taken() {
        let d = seeded("drift-no-backup", &["a", "b"]);
        hold(&d);
        let _ = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        release_and_wait(&d);
        assert!(crate::migration::is_verified(&d), "the seed migrated");

        // An index-only row, so a rebuild that went ahead would really lose something.
        let mut verified = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        assert!(
            verified.reads_from_index,
            "the verified index is the read store"
        );
        add_chunk(
            &mut verified,
            mk("c", "text of c only in the index", vec![1.0, 0.0]),
        )
        .unwrap();
        assert_eq!(index_rows(&d), 3, "the index-only row is in the index");

        // The drift: the flat store grows a row the index does not have.
        let jsonl = crate::migration::jsonl_path(&d);
        let mut text = std::fs::read_to_string(&jsonl).unwrap();
        text.push_str(&row_json("d", "text of d", &[1.0, 0.0]));
        text.push('\n');
        std::fs::write(&jsonl, text).unwrap();

        // Make the backup fail while the index stays fully writable, so the wipe WOULD succeed —
        // that is the whole point. `VACUUM INTO` refuses to overwrite an existing target, so a
        // directory at the exact name `backup_index` picks turns it into an `Err`. The name carries
        // the second and the pid, so block a small window of seconds to be sure of hitting it.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let pid = std::process::id();
        for sec in now.saturating_sub(1)..=now + 4 {
            std::fs::create_dir_all(d.join(format!("index.sqlite.drift-{sec}-{pid}"))).unwrap();
        }

        let _ = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut reason = None;
        while std::time::Instant::now() < deadline {
            if let Some(state) = crate::migration::read(&d) {
                if let Some(r) = state.reason.as_deref() {
                    if r.contains("could not be backed up") {
                        reason = Some(r.to_string());
                        break;
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            reason.is_some(),
            "#534 gap 1: a failed backup must REFUSE the rebuild, not wipe without one — the marker \
             carried {:?}",
            crate::migration::read(&d).and_then(|s| s.reason)
        );
        assert!(
            !crate::migration::is_verified(&d),
            "a refused rebuild must never mark the index verified"
        );
        assert_eq!(
            index_rows(&d),
            3,
            "#534 gap 1: the index is untouched — nothing was wiped without a backup"
        );
    }

    /// #534, security's gap 2: `jack dynmem reindex` called [`crate::sqlite::reindex_from_jsonl`]
    /// directly, so the operator's own repair path had neither the index-only rescue nor a backup —
    /// it deleted the newest rows with no copy anywhere. It now goes through [`reindex_safely`],
    /// the same gate the drift rebuild uses. The old direct call is run first to show the loss it
    /// produced, then the safe path on an identical store to show the row surviving.
    #[test]
    fn the_cli_reindex_path_keeps_index_only_rows_and_takes_a_backup() {
        // The loss the raw call produces, kept as the RED half of this test.
        let raw = seeded("reindex-raw", &["a", "b"]);
        hold(&raw);
        let _ = open_vector_store_with(&raw, crate::sqlite::Backend::Sqlite);
        release_and_wait(&raw);
        assert!(crate::migration::is_verified(&raw), "the seed migrated");
        let mut verified_raw = open_vector_store_with(&raw, crate::sqlite::Backend::Sqlite);
        assert!(
            verified_raw.reads_from_index,
            "the verified index is the read store"
        );
        add_chunk(
            &mut verified_raw,
            mk("c", "text of c only in the index", vec![1.0, 0.0]),
        )
        .unwrap();
        let _ = crate::sqlite::reindex_from_jsonl(&raw, crate::migration::jsonl_path(&raw))
            .expect("the raw reindex runs");
        assert_eq!(
            index_rows(&raw),
            2,
            "#534 gap 2: the RAW call drops the index-only row — this is the loss the CLI used to do"
        );
        assert_eq!(
            lines(&raw),
            2,
            "and the raw call rescues nothing into chunks.jsonl"
        );

        // The safe path, on an identical store: the row survives and a backup exists.
        let d = seeded("reindex-safe", &["a", "b"]);
        hold(&d);
        let _ = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        release_and_wait(&d);
        assert!(crate::migration::is_verified(&d), "the seed migrated");
        let mut verified = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        assert!(
            verified.reads_from_index,
            "the verified index is the read store"
        );
        add_chunk(
            &mut verified,
            mk("c", "text of c only in the index", vec![1.0, 0.0]),
        )
        .unwrap();
        assert_eq!(index_rows(&d), 3, "the index-only row is in the index");
        assert_eq!(lines(&d), 2, "and not in the flat store");

        let jsonl = crate::migration::jsonl_path(&d);
        reindex_safely(&d, &jsonl).expect("the safe reindex runs");

        assert_eq!(
            lines(&d),
            3,
            "#534 gap 2: the index-only row was merged back into chunks.jsonl before the wipe"
        );
        assert_eq!(
            index_rows(&d),
            3,
            "#534 gap 2: and it is still in the rebuilt index"
        );
        let after = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        let hits = search(&after, None, "text of c only in the index", 4);
        assert!(
            hits.iter().any(|h| h.id() == "c"),
            "#534 gap 2: the index-only memory is still recallable: {:?}",
            hits.iter().map(|h| h.id().to_string()).collect::<Vec<_>>()
        );
        let backups: Vec<String> = std::fs::read_dir(&d)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("index.sqlite.drift-"))
            .collect();
        assert!(
            !backups.is_empty(),
            "#534 gap 2: the CLI path must back the index up before it wipes it (found {backups:?})"
        );
    }

    /// #531, security's gap 3: [`StatusProbe::agrees`] still compared id SEQUENCES, so a swap
    /// between two hits the ranker scored EXACTLY EQUAL read as a disagreement. The parity gate was
    /// fixed for this (#531); the probe was not, so a rescued store could verify as healthy and
    /// still be reported unhealthy by `dynmem status`.
    #[test]
    fn a_status_probe_treats_a_tie_swap_as_agreement() {
        let tie = StatusProbe {
            query: "q".to_string(),
            index: vec!["a".to_string(), "b".to_string()],
            index_scores: vec![1.5, 1.5],
            store: vec!["b".to_string(), "a".to_string()],
            store_scores: vec![1.5, 1.5],
        };
        assert!(
            tie.agrees(),
            "#531 gap 3: a swap between two exactly-equal scores is not a disagreement"
        );
    }

    /// The tie fix must not widen the probe: a real scorer difference or a different id set is
    /// still a disagreement.
    #[test]
    fn a_status_probe_still_rejects_a_real_disagreement() {
        let misrank = StatusProbe {
            query: "q".to_string(),
            index: vec!["a".to_string(), "b".to_string()],
            index_scores: vec![2.0, 1.0],
            store: vec!["b".to_string(), "a".to_string()],
            store_scores: vec![2.0, 1.0],
        };
        assert!(
            !misrank.agrees(),
            "#531 gap 3: an unequal score on a shared id is still a misrank"
        );
        let missing = StatusProbe {
            query: "q".to_string(),
            index: vec!["a".to_string(), "c".to_string()],
            index_scores: vec![1.0, 1.0],
            store: vec!["a".to_string(), "b".to_string()],
            store_scores: vec![1.0, 1.0],
        };
        assert!(
            !missing.agrees(),
            "#531 gap 3: a different id set is still a disagreement, tie or not"
        );
    }

    /// #535: on a drifted store only the session that owns the rebuild may touch the marker. A
    /// session that loses the rebuild lock must keep reading the JSONL, leave the marker to its
    /// owner, and never serve an index that is being rewritten underneath it.
    #[test]
    fn a_drifted_open_that_loses_the_rebuild_lock_leaves_the_marker_alone() {
        let d = seeded("drift-lock-loser", &["a", "b"]);
        hold(&d);
        let _ = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        release_and_wait(&d);
        assert!(crate::migration::is_verified(&d), "the seed migrated");

        // The drift: the flat store grows a row the index does not have.
        let jsonl = crate::migration::jsonl_path(&d);
        let mut text = std::fs::read_to_string(&jsonl).unwrap();
        text.push_str(&row_json("c", "text of c", &[1.0, 0.0]));
        text.push('\n');
        std::fs::write(&jsonl, text).unwrap();

        // Another session already owns the rebuild.
        let held = crate::migration::try_lock(&d).expect("the test takes the rebuild lock");
        let loser = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        assert!(
            !loser.reads_from_index,
            "#535: a drifted store must not be served from the index"
        );
        assert!(
            crate::migration::is_verified(&d),
            "#535: the loser must not demote the owner's verified marker"
        );
        drop(held);

        // With the lock free the next open rebuilds and re-verifies.
        let s = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        assert!(!s.reads_from_index);
        assert!(wait_verified(&d), "the rebuild re-verifies");
        assert_eq!(index_rows(&d), 3, "one rebuild over all three rows");
    }

    /// Requirement 4's dual-write, i.e. the downgrade story: while the index is open but not yet
    /// read, a new chunk lands in BOTH stores, so dropping the switch loses nothing.
    #[test]
    fn a_chunk_written_during_the_migration_is_in_both_stores() {
        let d = seeded("dual-write", &["a"]);
        hold(&d);
        let mut s = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        assert!(!s.reads_from_index);
        add_chunk(&mut s, mk("b", "written mid-migration", vec![0.0, 1.0])).unwrap();
        set_vector(&mut s, "a", &[1.0, 0.0], TEST_MODEL)
            .ok()
            .filter(|found| *found)
            .expect("a is present");

        assert_eq!(
            lines(&d),
            3,
            "the seed, the new row and the supersede line are all in the JSONL"
        );
        assert_eq!(
            index_rows(&d),
            1,
            "the index has the new row too — the supersede rewrote `a`'s vector in place"
        );
        release_and_wait(&d);
        assert_eq!(index_rows(&d), 2, "and the import finished over both");

        // The downgrade: the JSONL alone recovers the store, with the mid-migration write present.
        let mut flat = VectorStore {
            dir: d.clone(),
            file: crate::migration::jsonl_path(&d),
            chunks: Vec::new(),
            stats: CorpusStats::new(),
            db: None,
            by_rowid: HashMap::new(),
            reads_from_index: false,
        };
        flat.load_from_jsonl();
        assert_eq!(size(&flat), 2);
        assert_eq!(
            flat.text(&flat.chunks[1]).as_deref(),
            Some("written mid-migration")
        );
    }

    /// #289, the invariant every writer owes: **the index stays level with the store**.
    ///
    /// The idle backfill, the transcript backfill and the late embed all write through `set_vector`,
    /// so whichever one runs, the count of `vec0` entries must equal the count of vector-carrying
    /// rows. The hole is a row the STORE holds and the INDEX does not: the indexed arm treated that
    /// as a row that was gone (`Ok(false)`, nothing written) or, once the text read failed, refused
    /// it outright. Either way an embed round trip the writer had already paid for was discarded and
    /// the dense side stayed short, which is the lag `vitals` then failed and blamed on the operator.
    ///
    /// The rows are re-embedded through the one API the three writers share; a writer that bypassed
    /// it would show up here as a short index. **RED on base** at the delete case: the row torn out
    /// of the index behind the store's back made the text read fail, which base answered with `Err`
    /// and stranded the slot.
    ///
    /// The re-created row comes back dense-only with empty text, and the case asserts that rather
    /// than a recovered text: the words lived in the index row that was deleted, so only re-recording
    /// the row restores the BM25 half. Base lost the vector too, which is the worse half.
    #[test]
    fn every_writer_leaves_the_dense_index_level_with_the_store() {
        let d = seeded("289-parity", &["a", "b", "c"]);
        hold(&d);
        let _s = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        release_and_wait(&d);
        let mut s = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        assert!(s.reads_from_index, "a verified marker is the read switch");
        let db = s.db.clone().expect("the index is open");
        assert_eq!(db.dense_len().unwrap(), 3, "the fixture starts level");

        // A late embed's row, added sparse behind the store's back and then re-embedded through the
        // writer: the index has the row but no vector for it, and both sides must end up carrying
        // one — the write is the writer's, not a memory-only update that the next open forgets.
        db.insert_chunk("d", "a later row", &[], None, None, None)
            .unwrap();
        assert!(set_vector(&mut s, "d", &[0.0, 0.0], TEST_MODEL).unwrap());
        assert_eq!(
            db.dense_len().unwrap(),
            4,
            "the vector the writer was handed reached the dense index"
        );

        // The defect itself: the index loses a row the store still holds (a rebuild shrank, an
        // older process tore it). The text can no longer be read back, so base gives up here; the
        // writer must instead CREATE the row, text and all, and keep the store level.
        let victim = s
            .chunks
            .iter()
            .position(|c| c.id == "b")
            .expect("the store still holds b");
        let lost_rowid = s.chunks[victim].rowid_of().expect("b is indexed");
        assert!(db.delete("b").unwrap());
        assert_eq!(db.dense_len().unwrap(), 3, "b was torn out of the index");
        assert!(
            !s.chunks[victim].vec.is_empty(),
            "the store still believes b carries a vector — that is the drift"
        );
        assert!(
            set_vector(&mut s, "b", &[0.0, 1.0], TEST_MODEL).unwrap(),
            "a row the index lacks is one to create, not one that is gone"
        );
        assert_eq!(
            db.dense_len().unwrap(),
            4,
            "so b is back in the dense index instead of being dropped"
        );
        // The resident locator moved to the row that now exists; the torn rowid must not still
        // resolve, or the store would rank b through a dangling lookup.
        assert_ne!(
            s.chunks[victim].rowid_of(),
            Some(lost_rowid),
            "the locator follows the re-created row"
        );

        // Both counts are level, and they survive a reopen: the level is on disk, not in memory.
        let stored = || s.chunks.iter().filter(|c| !c.vec.is_empty()).count();
        assert_eq!(stored(), 4);
        assert_eq!(db.dense_len().unwrap(), stored(), "index == with_vectors");
        let reopened = open_vector_store_with(&d, crate::sqlite::Backend::Sqlite);
        assert!(reopened.reads_from_index);
        assert_eq!(
            reopened.chunks.iter().filter(|c| !c.vec.is_empty()).count(),
            4,
            "and the reopen sees the same level the writer left"
        );
        let rd = reopened.db.clone().unwrap();
        assert_eq!(rd.dense_len().unwrap(), 4, "on both sides");
        // By id, not by `victim`: the re-created `b` took a new row and sorts last on the reopen.
        let back = reopened
            .chunks
            .iter()
            .find(|c| c.id == "b")
            .expect("the reopened store holds b");
        assert_eq!(
            rd.text(back.rowid_of().unwrap()).unwrap().as_deref(),
            Some(""),
            "the row the index lost comes back with its vector but NO text: the words lived in the \
             row that was deleted, and a vector alone cannot rebuild them. Base lost both — it \
             errored and stranded the slot — so a dense-only row is still the better trade, and the \
             BM25 half is restored by re-recording the row"
        );
    }
}
