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
    bm25_scores, build_index, ranks_desc, rrf_fuse_scores, BM25_B, BM25_K1, RRF_K0,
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
    let chunks = &store.chunks;
    if chunks.is_empty() {
        return Vec::new();
    }
    let texts: Vec<String> = chunks.iter().map(|c| c.text.clone()).collect();
    let sparse = bm25_scores(query_text, &build_index(&texts), BM25_K1, BM25_B);
    let order = match query_vec {
        Some(qv) => {
            let dense: Vec<f64> = chunks.iter().map(|c| cosine(qv, &c.vec)).collect();
            rrf_fuse_scores(&dense, &sparse, RRF_K0)
        }
        // The degradation path: no embedding ⇒ rank by the sparse (token-overlap) signal.
        None => ranks_desc(&sparse),
    };
    order
        .into_iter()
        .take(k)
        .filter_map(|i| chunks.get(i))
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
}
