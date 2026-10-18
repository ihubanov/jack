//! The dynmem fold's **live wiring** — the request-side recall source (slice 2) and the
//! store-**write** seam (slice 3, #235).
//!
//! Slice 1 (`jack-dynmem::virtualize`) is the pure policy: split the history, keep a bounded tail,
//! reuse a stable prefix, and resolve the cue so a fold cannot destroy its own cue. Slice 2 wired
//! the request-side **recall source**: a [`RecallDeps`] over the on-disk transcript store the
//! storage half already ships (`jack_dynmem::vector`). This slice adds the **writer** that populates
//! that store ([#235]): the fold was wired but nothing filled the store, so recall was empty
//! end-to-end and the fold never engaged.
//!
//! # One store, shared
//!
//! A session must recall what it just wrote. The fold recalls the *older* history a session evicted,
//! so a reader that saw the file only at startup would recall nothing and the fold would stay off.
//! [`DynmemStore`] is therefore a single handle over one [`VectorStore`], shared (behind a lock)
//! between the writer ([`DynmemStore::record`]) and the reader ([`DynmemStore::recall_deps`]);
//! [`crate::Agent::with_dynmem_store`] arms both at once.
//!
//! # Fail-open, by construction
//!
//! The fold only replaces the evicted `older` history when recall returns a non-empty attachment
//! (invariant 3). An empty store, an absent store directory, or an empty cue therefore leaves the
//! request **byte-identical to today** — the fold simply does not engage. The write seam is
//! likewise fail-open: a write error is swallowed and never fails the turn. This mirrors
//! [`jack_dynmem::recall_for_request`]'s contract; nothing here errors.
//!
//! # The embedding tier
//!
//! [`StoreRecall`] uses the **sparse (token-overlap)** ranking only — `embed_one` returns `None`,
//! which [`jack_dynmem::vector::search`] documents as its degradation path. The dense tier needs an
//! async `/v1/embeddings` round-trip, which the synchronous [`RecallDeps`] seam does not carry; a
//! later slice wires it. Sparse-only recall is *a* working recall, not a stub.
//!
//! [#235]: https://example.invalid/jack/-/issues/235

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use jack_dynmem::{
    add_chunk, chunk_candidate, open_vector_store, search, Chunk, RecallDeps, RecallSource,
    RecalledItem, VectorStore,
};

/// A [`RecallDeps`] backed by the on-disk transcript store, using the sparse ranking path.
#[derive(Debug, Clone)]
pub struct StoreRecall {
    store: Arc<Mutex<VectorStore>>,
}

impl StoreRecall {
    /// Open (or create) the transcript store at `dir` and recall from it. A missing directory or a
    /// corrupt line yields an empty / partial store rather than an error (the store's own contract).
    #[must_use]
    pub fn open(dir: impl AsRef<Path>) -> Self {
        Self::from_shared(Arc::new(Mutex::new(open_vector_store(dir))))
    }

    /// Recall over a store **shared with the write seam** (slice 3): a chunk written this session is
    /// recallable in the same process, without reopening the file.
    #[must_use]
    pub fn from_shared(store: Arc<Mutex<VectorStore>>) -> Self {
        Self { store }
    }
}

impl RecallDeps for StoreRecall {
    fn embed_one(&self, _text: &str) -> Option<Vec<f32>> {
        // No dense tier on this synchronous seam: search degrades to token-overlap (see module doc).
        None
    }

    fn search_transcript(
        &self,
        _query_vec: Option<&[f32]>,
        query_text: &str,
        k: usize,
    ) -> Vec<RecalledItem> {
        let store = self.store.lock().expect("dynmem store poisoned");
        search(&store, None, query_text, k)
            .into_iter()
            .map(|chunk| RecalledItem {
                id: chunk.id.clone(),
                text: chunk.text.clone(),
                source: RecallSource::Transcript,
            })
            .collect()
    }

    fn recall_decisions(&self, _cues: &str, _k: usize) -> Vec<RecalledItem> {
        // The first-class decisions tier (`sage://decisions`) does not exist yet; an empty tier
        // simply contributes nothing to the merged recall.
        Vec::new()
    }
}

/// The dynmem store **handle** (#220 slice 3, #235) — the write seam and the recall source over one
/// shared on-disk store.
///
/// A running session must recall what it just wrote (see the module doc), so the reader and writer
/// share one [`VectorStore`] behind a lock. Arm an [`crate::Agent`] with
/// [`crate::Agent::with_dynmem_store`] to wire both.
///
/// Store writes are **main-thread only** (invariant 1): the caller ([`crate::Agent`]) refuses a
/// sub-agent by construction, so a child that shares the session id never writes the user's store.
#[derive(Debug, Clone)]
pub struct DynmemStore {
    store: Arc<Mutex<VectorStore>>,
    dir: PathBuf,
}

impl DynmemStore {
    /// Open (or create) the store under `<config_home>/dynmem` — the same directory
    /// [`store_recall`] reads.
    #[must_use]
    pub fn open(config_home: impl AsRef<Path>) -> Self {
        let dir = config_home.as_ref().join("dynmem");
        Self {
            store: Arc::new(Mutex::new(open_vector_store(&dir))),
            dir,
        }
    }

    /// A recall source over **this** store (shares the writer's in-memory chunks).
    #[must_use]
    pub fn recall_deps(&self) -> Box<dyn RecallDeps + Send + Sync> {
        Box::new(StoreRecall::from_shared(Arc::clone(&self.store)))
    }

    /// The store directory (`<config_home>/dynmem`).
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Persist one transcript chunk, tagged with its `session` (ledger #228 row 21).
    ///
    /// Only text clearing [`jack_dynmem::MIN_CHUNK_CHARS`] is recorded ([`chunk_candidate`]);
    /// dedupe is the store's own, by chunk id. **Fail-open**: a write error is swallowed, never
    /// failing the turn.
    pub fn record(&self, session: &str, id: &str, text: &str) {
        let Some((id, text)) = chunk_candidate(id, text) else {
            return;
        };
        let chunk = Chunk {
            id: id.to_string(),
            text: text.to_string(),
            vec: Vec::new(),
            meta: Some(serde_json::json!({ "sessionId": session })),
        };
        let mut store = self.store.lock().expect("dynmem store poisoned");
        let _ = add_chunk(&mut store, chunk);
    }

    /// Number of chunks currently in the store (diagnostics / tests).
    #[must_use]
    pub fn size(&self) -> usize {
        self.store
            .lock()
            .expect("dynmem store poisoned")
            .chunks
            .len()
    }
}

/// Arm the fold with a recall source rooted at the session's config home.
///
/// A convenience over [`DynmemStore`] for a recall-only caller. The **write** side needs the shared
/// handle — [`DynmemStore::open`] + [`crate::Agent::with_dynmem_store`].
#[must_use]
pub fn store_recall(config_home: impl AsRef<Path>) -> Box<dyn RecallDeps + Send + Sync> {
    Box::new(StoreRecall::open(config_home.as_ref().join("dynmem")))
}
