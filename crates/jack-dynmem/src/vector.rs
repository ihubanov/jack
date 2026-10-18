//! The on-disk vector store for the conversation transcript (`vectorStore.ts`, ported).
//!
//! Deliberately a plain, bundleable store — chunks persist as JSONL (`{id,text,vec,meta}` per
//! line) and load into memory; brute-force cosine is milliseconds at transcript scale. It is
//! **embedding-agnostic**: callers pass the query vector in, so it needs no network and is fully
//! unit-testable with fixture vectors. **Fail-open**: a corrupt line is skipped, never thrown.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::embed::cosine;
use crate::hybrid::{
    bm25_scores, build_index, order_desc, rrf_fuse_scores, BM25_B, BM25_K1, RRF_K0,
};

/// One stored transcript chunk.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Chunk {
    /// Stable id (dedupe key).
    pub id: String,
    /// The chunk text (also the sparse signal).
    pub text: String,
    /// The embedding.
    pub vec: Vec<f32>,
    /// Optional caller metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

/// An open store: its directory, its JSONL file, and the chunks loaded into memory.
#[derive(Debug, Clone)]
pub struct VectorStore {
    /// The store directory.
    pub dir: PathBuf,
    /// The JSONL chunk file.
    pub file: PathBuf,
    /// Loaded chunks, in insertion order.
    pub chunks: Vec<Chunk>,
}

/// Open (or create) the store at `dir`, loading any persisted chunks. A corrupt line is skipped,
/// never thrown.
#[must_use]
pub fn open_vector_store(dir: impl AsRef<Path>) -> VectorStore {
    let dir = dir.as_ref().to_path_buf();
    let file = dir.join("chunks.jsonl");
    let _ = std::fs::create_dir_all(&dir);
    let mut chunks = Vec::new();
    if let Ok(contents) = std::fs::read_to_string(&file) {
        for line in contents.split('\n') {
            let s = line.trim();
            if s.is_empty() {
                continue;
            }
            if let Ok(c) = serde_json::from_str::<Chunk>(s) {
                chunks.push(c);
            }
            // else: skip a corrupt line — never let the store fail to open.
        }
    }
    VectorStore { dir, file, chunks }
}

/// Append one chunk to memory and disk (durable + recallable next turn). Dedupes by id.
///
/// Returns the write result so a caller can decide; the in-memory push happens regardless, so a
/// read-only store still recalls for the current session. Fail-open callers ignore the error.
///
/// # Errors
/// Propagates any I/O error from appending to the JSONL file.
pub fn add_chunk(store: &mut VectorStore, chunk: Chunk) -> std::io::Result<()> {
    if store.chunks.iter().any(|c| c.id == chunk.id) {
        return Ok(());
    }
    let line = serde_json::to_string(&chunk).unwrap_or_default();
    store.chunks.push(chunk);
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&store.file)?;
    f.write_all(line.as_bytes())?;
    f.write_all(b"\n")?;
    Ok(())
}

/// Number of chunks in the store.
#[must_use]
pub fn size(store: &VectorStore) -> usize {
    store.chunks.len()
}

/// Hybrid top-`k` search: `cosine(query_vec, chunk.vec)` UNION `BM25(query_text, chunk.text)`,
/// fused by RRF. Returns the top chunks, best first. An empty store → empty.
///
/// When `query_vec` is `None` (the embedding could not be produced — config absent, endpoint
/// unreachable, any failure), search **degrades to the sparse token-overlap ranking alone** rather
/// than returning nothing: the embedding tier fails open, it never fails the turn.
#[must_use]
pub fn search<'a>(
    store: &'a VectorStore,
    query_vec: Option<&[f32]>,
    query_text: &str,
    k: usize,
) -> Vec<&'a Chunk> {
    // The store-wide default is exactly the scoped search with an always-true predicate, so the two
    // paths share one implementation.
    search_scoped(store, query_vec, query_text, k, |_| true)
}

/// Scoped hybrid top-`k` search: like [`search`], but only chunks for which `eligible` returns
/// `true` are ranked and returned — the candidate pool a session-scoped recall draws from.
///
/// **Corpus statistics stay store-wide** (issue #220, the read-scoping half of ledger #228 row 21):
/// the BM25 index — `df`, `n`, `avgdl`, hence IDF and length normalisation — is built over the
/// WHOLE store, and only the *candidate* set is narrowed before ranking. A session-filtered corpus
/// must never compute degenerate/zero IDF; the filter is for *ranking*, not for the statistics.
#[must_use]
pub fn search_scoped<'a>(
    store: &'a VectorStore,
    query_vec: Option<&[f32]>,
    query_text: &str,
    k: usize,
    eligible: impl Fn(&Chunk) -> bool,
) -> Vec<&'a Chunk> {
    let chunks = &store.chunks;
    if chunks.is_empty() {
        return Vec::new();
    }
    // Corpus statistics over the ENTIRE store (global IDF / avgdl) — never the filtered subset.
    let texts: Vec<String> = chunks.iter().map(|c| c.text.clone()).collect();
    let sparse_all = bm25_scores(query_text, &build_index(&texts), BM25_K1, BM25_B);
    // Candidate pool: only eligible chunks are rankable — and only they can ever be returned.
    let candidates: Vec<usize> = (0..chunks.len())
        .filter(|&i| eligible(&chunks[i]))
        .collect();
    if candidates.is_empty() {
        return Vec::new();
    }
    let sparse: Vec<f64> = candidates.iter().map(|&i| sparse_all[i]).collect();
    let order = match query_vec {
        Some(qv) => {
            let dense: Vec<f64> = candidates
                .iter()
                .map(|&i| cosine(qv, &chunks[i].vec))
                .collect();
            rrf_fuse_scores(&dense, &sparse, RRF_K0)
        }
        // The degradation path: no embedding ⇒ rank by the sparse (token-overlap) signal.
        // A best-first *index order* over the candidates — `order_desc`, NOT `ranks_desc`, which
        // returns the inverse (rank-per-index) and would scramble the result (#240).
        None => order_desc(&sparse),
    };
    order
        .into_iter()
        .take(k)
        .filter_map(|j| candidates.get(j).copied())
        .map(|i| &chunks[i])
        .collect()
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

    fn mk(id: &str, text: &str, vec: Vec<f32>) -> Chunk {
        Chunk {
            id: id.into(),
            text: text.into(),
            vec,
            meta: None,
        }
    }

    #[test]
    fn open_create_append_and_dedupe_by_id() {
        let d = tmpdir("open");
        let mut s = open_vector_store(&d);
        assert_eq!(size(&s), 0);
        add_chunk(&mut s, mk("a", "hello world", vec![1.0, 0.0])).unwrap();
        add_chunk(&mut s, mk("a", "hello world", vec![1.0, 0.0])).unwrap(); // dedupe
        add_chunk(&mut s, mk("b", "second", vec![0.0, 1.0])).unwrap();
        assert_eq!(size(&s), 2);
        // Reopen: the two chunks persisted.
        let s2 = open_vector_store(&d);
        assert_eq!(size(&s2), 2);
        assert_eq!(s2.chunks[0].id, "a");
    }

    #[test]
    fn a_corrupt_line_is_skipped_not_thrown() {
        let d = tmpdir("corrupt");
        std::fs::create_dir_all(&d).unwrap();
        let good = serde_json::to_string(&mk("ok", "fine", vec![1.0])).unwrap();
        std::fs::write(d.join("chunks.jsonl"), format!("not json\n{good}\n{{}}\n")).unwrap();
        let s = open_vector_store(&d);
        assert_eq!(size(&s), 1);
        assert_eq!(s.chunks[0].id, "ok");
    }

    #[test]
    fn search_with_a_query_vector_fuses_dense_and_sparse() {
        let d = tmpdir("search");
        let mut s = open_vector_store(&d);
        // doc "tabs" is the lexical match; doc "alpha" is the dense match.
        add_chunk(&mut s, mk("alpha", "nothing relevant here", vec![1.0, 0.0])).unwrap();
        add_chunk(&mut s, mk("tabs", "the convention is tabs", vec![0.0, 1.0])).unwrap();
        add_chunk(&mut s, mk("noise", "unrelated filler", vec![0.0, 0.0])).unwrap();
        let q = [1.0f32, 0.0];
        let hits = search(&s, Some(&q), "convention tabs", 3);
        assert_eq!(hits.len(), 3);
        // both a dense-strong and a sparse-strong chunk outrank the noise chunk.
        assert_eq!(hits[2].id, "noise", "weak-on-both must be last");
    }

    #[test]
    fn search_with_no_embedding_degrades_to_token_overlap() {
        let d = tmpdir("degrade");
        let mut s = open_vector_store(&d);
        add_chunk(&mut s, mk("alpha", "nothing relevant here", vec![1.0, 0.0])).unwrap();
        add_chunk(&mut s, mk("tabs", "the convention is tabs", vec![0.0, 1.0])).unwrap();
        // query_vec = None is the fail-open path: rank by BM25 (token overlap) alone.
        let hits = search(&s, None, "convention tabs", 2);
        assert_eq!(hits.len(), 2);
        assert_eq!(
            hits[0].id, "tabs",
            "the lexically matching chunk wins on the sparse signal"
        );
    }

    /// #240: the no-embedding (degraded) path must return chunks **best-first**, not scrambled.
    /// At `n >= 3` the rank-per-index inverse diverges from the best-first order, so a store whose
    /// insertion order is not score-sorted exposes the old bug (`ranks_desc` used as indices).
    #[test]
    fn no_embedding_search_orders_chunks_best_first() {
        let d = tmpdir("degrade-order");
        let mut s = open_vector_store(&d);
        // Deliberately un-sorted: the weakest chunk is added first, the strongest second.
        add_chunk(&mut s, mk("noise", "weather forecast", vec![])).unwrap();
        add_chunk(&mut s, mk("heavy", "tabs tabs tabs x", vec![])).unwrap();
        add_chunk(&mut s, mk("light", "tabs x x x", vec![])).unwrap();
        let hits = search(&s, None, "tabs", 3);
        let ids: Vec<&str> = hits.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["heavy", "light", "noise"],
            "the degraded recall path must rank best-first, not by rank-as-index (#240)"
        );
    }

    #[test]
    fn search_on_an_empty_store_is_empty() {
        let d = tmpdir("empty");
        let s = open_vector_store(&d);
        assert!(search(&s, None, "x", 5).is_empty());
    }

    #[test]
    fn meta_round_trips() {
        let d = tmpdir("meta");
        let mut s = open_vector_store(&d);
        let mut c = mk("m", "x", vec![1.0]);
        c.meta = Some(json!({ "turn": 3 }));
        add_chunk(&mut s, c).unwrap();
        let s2 = open_vector_store(&d);
        assert_eq!(s2.chunks[0].meta, Some(json!({ "turn": 3 })));
    }

    fn mk_session(id: &str, text: &str, session: &str) -> Chunk {
        Chunk {
            id: id.into(),
            text: text.into(),
            vec: Vec::new(),
            meta: Some(json!({ "sessionId": session })),
        }
    }

    fn session_of(c: &Chunk) -> Option<&str> {
        c.meta
            .as_ref()
            .and_then(|m| m.get("sessionId"))
            .and_then(|v| v.as_str())
    }

    /// #220 slice 4: a scoped search NEVER returns an ineligible candidate, even a lexically
    /// stronger one — the candidate pool is the filter's.
    #[test]
    fn scoped_search_never_returns_an_ineligible_candidate() {
        let d = tmpdir("scope-exclude");
        let mut s = open_vector_store(&d);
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
        assert_eq!(hits[0].id, "a1");
    }

    /// #220 slice 4: BM25 statistics stay STORE-WIDE. Two eligible (session A) chunks have their
    /// ranking flipped by out-of-scope (session B) chunks via the global `avgdl`; a subset-local
    /// index (the bug) would hide those docs and rank A1 first. This is the discriminator that
    /// fails if the index is built over the filtered candidates instead of the whole store.
    #[test]
    fn scoped_search_keeps_bm25_stats_store_wide() {
        let d = tmpdir("scope-stats");
        let long_a2 = format!("apple apple {}", "w ".repeat(18).trim()); // tf(apple)=2, len=20
        let mut s = open_vector_store(&d);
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
            scoped[0].id, "A2",
            "with store-wide stats A2 (long, high tf) outranks A1: {scoped:?}"
        );

        // Control: statistics over ONLY the eligible docs rank A1 first — so A2-first above proves
        // the stats are store-wide, not subset-local.
        let mut only = open_vector_store(tmpdir("scope-stats-only"));
        add_chunk(&mut only, mk_session("A1", "apple x", "A")).unwrap();
        add_chunk(&mut only, mk_session("A2", &long_a2, "A")).unwrap();
        let local = search_scoped(&only, None, "apple", 2, |_| true);
        assert_eq!(
            local[0].id, "A1",
            "the subset-local ranking would put A1 first: {local:?}"
        );
    }
}
