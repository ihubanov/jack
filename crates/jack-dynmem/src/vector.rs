//! The on-disk vector store for the conversation transcript (`vectorStore.ts`, ported).
//!
//! Deliberately a plain, bundleable store — chunks persist as JSONL (`{id,text,vec,model,meta}`
//! per line) and load into memory; brute-force cosine is milliseconds at transcript scale. It is
//! **embedding-agnostic**: callers pass the query vector in, so it needs no network and is fully
//! unit-testable with fixture vectors. **Fail-open**: a corrupt line is skipped, never thrown.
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
    /// The **model that produced `vec`** — the vector's namespace (#227).
    ///
    /// Recorded with the vector because a vector cannot be compared with one from another model,
    /// and config alone cannot say which model wrote an existing line. `None` means the chunk
    /// carries no vector (the sparse-only production path) or the line predates this field; such a
    /// chunk is never dense-scored, it only ever ranks on its text. Absent on old lines, so the
    /// store still opens fail-open.
    ///
    /// #475: this is the **canonical** space id, not the name the endpoint happened to serve. The
    /// Jetson's `Alibaba-NLP/gte-Qwen2-1.5B-instruct` and this laptop's `gte-Qwen2-1.5B-instruct`
    /// are one measured-interchangeable space, so they must share one namespace or recall splits.
    /// Which endpoint actually wrote the row is [`Chunk::producer`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The **producing endpoint's own name** for the model, as the embedder reported it (#475).
    ///
    /// Provenance, deliberately separate from [`Chunk::model`]: the namespace is shared so both
    /// embedders serve one recall, but an operator still needs to know which one wrote a given
    /// vector (the Jetson vs the local GPU/CPU tier). Recorded by [`add_chunk`] from the value the
    /// caller supplied, before it is canonicalised. `None` on rows written before this field and on
    /// sparse-only rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub producer: Option<String>,
    /// Optional caller metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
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
///
/// #574: the file is read **line by line** through a `BufReader`, never with `fs::read_to_string`.
/// The whole-file form allocated the entire store as one contiguous `String` before any chunk was
/// parsed — so a 3 GB chunk file demanded a single 3 GB mapping, on top of the parsed `Vec<Chunk>`
/// that duplicates the same text. That is the shape a long session's growth takes: one enormous
/// anonymous mapping that no amount of dropping the *producer* (a stopped sub-agent) can free,
/// because it is held by the loading process itself.
#[must_use]
pub fn open_vector_store(dir: impl AsRef<Path>) -> VectorStore {
    let dir = dir.as_ref().to_path_buf();
    let file = dir.join("chunks.jsonl");
    let _ = std::fs::create_dir_all(&dir);
    let mut chunks = Vec::new();
    if let Ok(f) = std::fs::File::open(&file) {
        let mut reader = std::io::BufReader::new(f);
        let mut line = String::new();
        loop {
            line.clear();
            // A read error ends the load: the contract is fail-open, so whatever parsed so far is
            // kept rather than the store failing to open.
            match std::io::BufRead::read_line(&mut reader, &mut line) {
                Ok(0) => break,
                Ok(_) => {
                    let s = line.trim();
                    if s.is_empty() {
                        continue;
                    }
                    if let Ok(c) = serde_json::from_str::<Chunk>(s) {
                        chunks.push(c);
                    }
                    // else: skip a corrupt line — never let the store fail to open.
                }
                Err(_) => break,
            }
        }
    }
    let store = VectorStore { dir, file, chunks };
    // #227: make legacy (NULL-namespace) rows VISIBLE at open, not inferred later. The rows stay
    // wildcards; nothing is relabelled. The sink is a file or nothing (#225), so this is a no-op
    // unless the operator enabled the debug file.
    let unnamespaced = unnamespaced_rows(&store);
    if unnamespaced > 0 {
        crate::debug::emit(
            crate::debug::sink().as_deref(),
            &format!("[store] unnamespaced_rows={unnamespaced}"),
        );
    }
    store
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
    // #475: the recorded namespace is the CANONICAL one, so the two interchangeable spellings of
    // the same gte space (the Jetson's `Alibaba-NLP/gte-Qwen2-1.5B-instruct` and this laptop's
    // `gte-Qwen2-1.5B-instruct`) never write into two namespaces. `in_namespace` canonicalises the
    // QUERY side too, so rows written before this change still match.
    if let Some(model) = chunk.model.take() {
        chunk.model = Some(crate::embed::canonical_namespace(&model));
    }
    // A blank model is "no namespace", not a model named "": one on-disk representation, so a
    // blank row and a pre-#227 row are the same wildcard on read.
    if chunk.model.as_deref() == Some("") {
        chunk.model = None;
    }
    if !chunk.vec.is_empty() && chunk.model.is_none() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "#227: refusing to persist a vector with no producing model",
        ));
    }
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

/// Hybrid top-`k` search: `cosine(query.vec, chunk.vec)` UNION `BM25(query_text, chunk.text)`,
/// fused by RRF. Returns the top chunks, best first. An empty store → empty.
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
) -> Vec<&'a Chunk> {
    // The store-wide default is exactly the scoped search with an always-true predicate, so the two
    // paths share one implementation.
    search_scoped(store, query, query_text, k, |_| true)
}

/// Scoped hybrid top-`k` search: like [`search`], but only chunks for which `eligible` returns
/// `true` are ranked and returned — the candidate pool a session-scoped recall draws from.
///
/// **Corpus statistics stay store-wide** (issue #220, the read-scoping half of ledger #228 row 21):
/// the BM25 index — `df`, `n`, `avgdl`, hence IDF and length normalisation — is built over the
/// WHOLE store, and only the *candidate* set is narrowed before ranking. A session-filtered corpus
/// must never compute degenerate/zero IDF; the filter is for *ranking*, not for the statistics.
/// The model namespace (#227) narrows the same candidate set, for the same reason: a foreign
/// model's vector must never be scored, but it stays part of the corpus's own statistics.
#[must_use]
pub fn search_scoped<'a>(
    store: &'a VectorStore,
    query: Option<QueryVector<'_>>,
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
    // The model namespace (#227) is part of eligibility: a vector attributed to another model is
    // not a candidate at all. A NULL namespace is a wildcard — a candidate under every model.
    let candidates: Vec<usize> = (0..chunks.len())
        .filter(|&i| eligible(&chunks[i]) && in_namespace(&chunks[i], query))
        .collect();
    if candidates.is_empty() {
        return Vec::new();
    }
    let sparse: Vec<f64> = candidates.iter().map(|&i| sparse_all[i]).collect();
    let order = match query {
        Some(q) => {
            // Only a vector whose namespace is the query's model may be compared. A wildcard
            // (NULL-namespace) row is rankable, but its vector is unattributable: score it as the
            // worst possible so it can only ever rank on its text.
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
/// Jetson serves `Alibaba-NLP/gte-Qwen2-1.5B-instruct` and this laptop `gte-Qwen2-1.5B-instruct`,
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
    // measured-interchangeable space (the Jetson's HF id, the laptop's bare name) must score.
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

    fn mk(id: &str, text: &str, vec: Vec<f32>) -> Chunk {
        // A vector is written with its producing model, exactly as `add_chunk` requires.
        let model = if vec.is_empty() {
            None
        } else {
            Some(TEST_MODEL.to_string())
        };
        Chunk {
            id: id.into(),
            text: text.into(),
            vec,
            model,
            producer: None,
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

    /// #574: the loader streams lines instead of holding the file as one `String`, and the end of
    /// the file is the edge that breaks a naive line loop — `read_line` returns the unterminated
    /// last line and then `Ok(0)`. A store whose final append landed without a trailing newline
    /// must still load in full.
    #[test]
    fn a_final_line_without_a_trailing_newline_is_loaded() {
        let d = tmpdir("no-final-newline");
        std::fs::create_dir_all(&d).unwrap();
        let a = serde_json::to_string(&mk("a", "first", vec![1.0])).unwrap();
        let b = serde_json::to_string(&mk("b", "last", vec![0.0, 1.0])).unwrap();
        // No "\n" after `b`: the last record is unterminated.
        std::fs::write(d.join("chunks.jsonl"), format!("{a}\n{b}")).unwrap();
        let s = open_vector_store(&d);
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
        let mut s = open_vector_store(&d);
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
            model: None,
            producer: None,
            meta: Some(json!({ "sessionId": session })),
        }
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
    /// The Jetson writes through `Alibaba-NLP/gte-Qwen2-1.5B-instruct`; this laptop embeds the query
    /// through `gte-Qwen2-1.5B-instruct`. Raw string comparison put those in two namespaces, so a
    /// remote-written vector was invisible to a local query — the store returned nothing and read
    /// as "no memory" rather than "wrong space". Canonicalising both sides fixes it, and the
    /// negative control pins that a genuinely different embedder is still excluded.
    #[test]
    fn a_remote_written_vector_is_found_by_a_locally_embedded_query() {
        let d = tmpdir("canonical-ns");
        let mut s = open_vector_store(&d);

        // Written on the Jetson (the HuggingFace id the vLLM endpoint serves).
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
        let ids: Vec<&str> = hits.iter().map(|c| c.id.as_str()).collect();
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
        let reverse_ids: Vec<&str> = reverse.iter().map(|c| c.id.as_str()).collect();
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
        let mut s = open_vector_store(&d);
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
        let mut s = open_vector_store(&d);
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
