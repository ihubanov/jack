//! The dynmem fold's **live wiring** (#220, slice 2) — the request-side recall source.
//!
//! Slice 1 (`jack-dynmem::virtualize`) is the pure policy: split the history, keep a bounded tail,
//! reuse a stable prefix, and resolve the cue so a fold cannot destroy its own cue. This module is
//! the seam that feeds it in the running process: a [`RecallDeps`] implementation over the
//! **on-disk transcript store** the storage half already ships (`jack_dynmem::vector`), and the
//! constructor [`store_recall`] the CLI uses to arm an [`crate::Agent`].
//!
//! # Fail-open, by construction
//!
//! The fold only replaces the evicted `older` history when recall returns a non-empty attachment
//! (invariant 3). An empty store, an absent store directory, or an empty cue therefore leaves the
//! request **byte-identical to today** — the fold simply does not engage. This mirrors
//! [`jack_dynmem::recall_for_request`]'s contract; nothing here errors.
//!
//! # The embedding tier
//!
//! [`StoreRecall`] uses the **sparse (token-overlap)** ranking only — `embed_one` returns `None`,
//! which [`jack_dynmem::vector::search`] documents as its degradation path. The dense tier needs an
//! async `/v1/embeddings` round-trip, which the synchronous [`RecallDeps`] seam does not carry; a
//! later slice wires it. Sparse-only recall is *a* working recall, not a stub.

use std::path::Path;

use jack_dynmem::{
    open_vector_store, search, RecallDeps, RecallSource, RecalledItem, VectorStore,
};

/// A [`RecallDeps`] backed by the on-disk transcript store, using the sparse ranking path.
#[derive(Debug, Clone)]
pub struct StoreRecall {
    store: VectorStore,
}

impl StoreRecall {
    /// Open (or create) the transcript store at `dir` and recall from it. A missing directory or a
    /// corrupt line yields an empty / partial store rather than an error (the store's own contract).
    #[must_use]
    pub fn open(dir: impl AsRef<Path>) -> Self {
        Self {
            store: open_vector_store(dir),
        }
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
        search(&self.store, None, query_text, k)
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

/// Arm the fold with a recall source rooted at the session's config home.
///
/// The store directory (`<config_home>/dynmem`) is **provisional** here: the write seam that fills
/// it is a later slice (#221 thread tier / #225 file sink). Until it is populated, recall is empty
/// and the fold stays off — which is the correct fail-open behaviour, not a missing wire.
#[must_use]
pub fn store_recall(config_home: impl AsRef<Path>) -> Box<dyn RecallDeps + Send + Sync> {
    Box::new(StoreRecall::open(config_home.as_ref().join("dynmem")))
}
