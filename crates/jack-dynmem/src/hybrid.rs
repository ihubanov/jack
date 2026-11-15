//! Hybrid recall — pure BM25 + Reciprocal Rank Fusion (`hybridRecall.ts`, ported).
//!
//! The dense ranking alone buries a lexically-close-but-semantically-mis-scored chunk (the residual
//! miss the operator measured: a convention the embedder ranked ~50 that BM25 ranks #1). Fusing the
//! dense ranking with a sparse BM25 ranking of the same candidates surfaces a chunk strong on
//! **either** signal. Pure, stdlib only, no endpoint.

use std::collections::{HashMap, HashSet};

/// BM25 term-frequency saturation (the ported default `k1 = 1.5`).
pub const BM25_K1: f64 = 1.5;
/// BM25 length-normalisation (the ported default `b = 0.75`).
pub const BM25_B: f64 = 0.75;
/// The standard RRF constant (`k0 = 60`); it needs a candidate pool of a dozen+ to help.
pub const RRF_K0: usize = 60;

/// Tokenize: lowercase, then keep runs of `[a-z0-9_]` (the ported `TOKEN` regex). Unicode that
/// lowercases to non-ASCII-alphanumeric is dropped, matching the JS `.match(/[a-z0-9_]+/g)`.
#[must_use]
pub fn tokenize(s: &str) -> Vec<String> {
    let low = s.to_lowercase();
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in low.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            cur.push(c);
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// A BM25 index over the docs' text (the ported `Bm25Index`).
///
/// #574: this form holds a per-document term-frequency map, i.e. memory proportional to the corpus
/// **text**, so it is built only over a corpus whose text is already resident and short-lived. The
/// transcript store keeps its text on disk and ranks through [`CorpusStats`] + [`Bm25Query`]
/// instead; `the_streaming_scorer_reproduces_the_in_memory_index_exactly` holds the two to the same
/// arithmetic.
#[derive(Debug, Clone)]
pub struct Bm25Index {
    /// Per-doc term frequencies.
    pub tf: Vec<HashMap<String, u32>>,
    /// Per-doc token lengths.
    pub len: Vec<usize>,
    /// Document frequency per term.
    pub df: HashMap<String, u32>,
    /// Number of docs.
    pub n: usize,
    /// Average document length.
    pub avgdl: f64,
}

/// Build a [`Bm25Index`] over `docs`.
#[must_use]
pub fn build_index(docs: &[String]) -> Bm25Index {
    let mut tf = Vec::with_capacity(docs.len());
    let mut len = Vec::with_capacity(docs.len());
    let mut df: HashMap<String, u32> = HashMap::new();
    for d in docs {
        let toks = tokenize(d);
        let mut t: HashMap<String, u32> = HashMap::new();
        for w in &toks {
            *t.entry(w.clone()).or_insert(0) += 1;
        }
        for w in t.keys() {
            *df.entry(w.clone()).or_insert(0) += 1;
        }
        tf.push(t);
        len.push(toks.len());
    }
    let n = docs.len();
    let avgdl = if n == 0 {
        0.0
    } else {
        len.iter().sum::<usize>() as f64 / n as f64
    };
    Bm25Index {
        tf,
        len,
        df,
        n,
        avgdl,
    }
}

/// BM25 score of `query` against every indexed doc (higher = better). All-zero when the index is
/// empty (`avgdl == 0`).
#[must_use]
pub fn bm25_scores(query: &str, ix: &Bm25Index, k1: f64, b: f64) -> Vec<f64> {
    let mut scores = vec![0.0f64; ix.n];
    if ix.avgdl == 0.0 {
        return scores;
    }
    let mut seen: HashSet<String> = HashSet::new();
    for term in tokenize(query) {
        if !seen.insert(term.clone()) {
            continue;
        }
        let nt = ix.df.get(&term).copied().unwrap_or(0) as f64;
        if nt == 0.0 {
            continue;
        }
        let idf = (1.0 + (ix.n as f64 - nt + 0.5) / (nt + 0.5)).ln();
        for ((score, tf_i), &len_i) in scores.iter_mut().zip(ix.tf.iter()).zip(ix.len.iter()) {
            let f = tf_i.get(&term).copied().unwrap_or(0) as f64;
            if f == 0.0 {
                continue;
            }
            let li = len_i as f64;
            let denom = f + k1 * (1.0 - b + (b * li) / ix.avgdl);
            *score += (idf * (f * (k1 + 1.0))) / denom;
        }
    }
    scores
}

/// The **store-wide** half of a BM25 index: everything about the whole corpus that a query needs and
/// nothing about any single document's wording.
///
/// #574 — this is the BM25 index that survives when the chunk text does not. [`Bm25Index`] holds a
/// per-document `HashMap` of term frequencies, whose size is proportional to the *text* it indexes
/// (a distinct term costs a `String` plus a hash slot, several times what the same word costs in the
/// text itself), so retaining it after moving text to disk would have re-created the block #574 is
/// about. `CorpusStats` keeps only the three quantities that must be global — document frequency per
/// term, per-document length, and the corpus size — and the per-document term frequencies are
/// recomputed from the on-disk text of the one query being answered (see [`Bm25Query::score`]).
///
/// The statistics stay **store-wide** for the same reason as before (#220): a session-filtered
/// corpus must never compute degenerate IDF, so the filter narrows the *candidates*, never these.
#[derive(Debug, Clone, Default)]
pub struct CorpusStats {
    /// Per-document token length, in document (insertion) order.
    pub len: Vec<usize>,
    /// Document frequency per term — how many documents contain it, over the WHOLE store.
    pub df: HashMap<String, u32>,
    /// Number of documents.
    pub n: usize,
    /// Sum of every document length (`avgdl == total_len / n`).
    pub total_len: usize,
}

impl CorpusStats {
    /// An empty corpus.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Statistics over `docs`, in order — the same numbers [`build_index`] puts in a [`Bm25Index`].
    #[must_use]
    pub fn from_docs(docs: &[String]) -> Self {
        let mut stats = Self::new();
        for doc in docs {
            stats.add_doc(doc);
        }
        stats
    }

    /// Add one document's text to the corpus statistics. The document joins the corpus in order, so
    /// `len` stays index-aligned with the store's chunk list as rows are appended.
    pub fn add_doc(&mut self, text: &str) {
        let toks = tokenize(text);
        let mut seen: HashSet<&str> = HashSet::new();
        for tok in &toks {
            seen.insert(tok.as_str());
        }
        for term in seen {
            *self.df.entry(term.to_string()).or_insert(0) += 1;
        }
        self.len.push(toks.len());
        self.total_len += toks.len();
        self.n += 1;
    }

    /// Average document length over the whole corpus (0.0 for an empty corpus).
    #[must_use]
    pub fn avgdl(&self) -> f64 {
        if self.n == 0 {
            0.0
        } else {
            self.total_len as f64 / self.n as f64
        }
    }
}

/// One query's BM25 terms, resolved against a [`CorpusStats`], ready to score a document **one at a
/// time** from its text — so the corpus never has to be resident to be ranked (#574).
///
/// [`score`](Self::score) performs exactly the arithmetic [`bm25_scores`] performs for the same
/// document, in the same order: same term order, same expression, same `f64` accumulation. The
/// equivalence is not a comment — `the_streaming_scorer_reproduces_the_in_memory_index_exactly`
/// pins it bit-for-bit, because "recall quality unchanged" has to mean the same ranking, not a
/// similar one.
#[derive(Debug, Clone)]
pub struct Bm25Query {
    /// The query's distinct, present-in-corpus terms with their IDF, in query order.
    terms: Vec<(String, f64)>,
    /// `term` → its position in `terms`, so a document is tokenized once.
    position: HashMap<String, usize>,
    /// The corpus average document length.
    avgdl: f64,
    /// BM25 saturation.
    k1: f64,
    /// BM25 length normalisation.
    b: f64,
}

impl Bm25Query {
    /// Resolve `query` against the corpus statistics. Terms the corpus does not contain are dropped
    /// (they can contribute nothing), exactly as [`bm25_scores`] skips a zero document frequency.
    #[must_use]
    pub fn new(query: &str, stats: &CorpusStats, k1: f64, b: f64) -> Self {
        let mut terms: Vec<(String, f64)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for term in tokenize(query) {
            if !seen.insert(term.clone()) {
                continue;
            }
            let nt = stats.df.get(&term).copied().unwrap_or(0) as f64;
            if nt == 0.0 {
                continue;
            }
            let idf = (1.0 + (stats.n as f64 - nt + 0.5) / (nt + 0.5)).ln();
            terms.push((term, idf));
        }
        let position = terms
            .iter()
            .enumerate()
            .map(|(index, (term, _))| (term.clone(), index))
            .collect();
        Self {
            terms,
            position,
            avgdl: stats.avgdl(),
            k1,
            b,
        }
    }

    /// Whether this query can score anything at all (an empty/absent term, or an empty corpus).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    /// BM25 score of this query against one document: `text` is the document's text (read from disk
    /// for this one document and then dropped — #574) and `doc_len` its token count from
    /// [`CorpusStats::len`].
    #[must_use]
    pub fn score(&self, text: &str, doc_len: usize) -> f64 {
        let mut score = 0.0f64;
        if self.avgdl == 0.0 || self.terms.is_empty() {
            return score;
        }
        // One pass over the document's tokens, then the contributions added in QUERY-TERM ORDER —
        // the order `bm25_scores` accumulates in, which is what makes the sums bit-identical.
        let mut counts = vec![0u32; self.terms.len()];
        for tok in tokenize(text) {
            if let Some(&pos) = self.position.get(&tok) {
                counts[pos] += 1;
            }
        }
        for (pos, (_, idf)) in self.terms.iter().enumerate() {
            let f = f64::from(counts[pos]);
            if f == 0.0 {
                continue;
            }
            let li = doc_len as f64;
            let denom = f + self.k1 * (1.0 - self.b + (self.b * li) / self.avgdl);
            score += (idf * (f * (self.k1 + 1.0))) / denom;
        }
        score
    }
}

/// Indices of `scores` in descending order, higher score first. Stable on ties.
#[must_use]
pub fn order_desc(scores: &[f64]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..scores.len()).collect();
    order.sort_by(|&a, &b| {
        scores[b]
            .partial_cmp(&scores[a])
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    order
}

/// Ranks (0 best) for `scores`, higher score first. Stable on ties.
///
/// The **inverse permutation** of [`order_desc`]: `r[i]` is the rank of element `i`. Do not use
/// this where a best-first *index order* is wanted — that is `order_desc`.
#[must_use]
pub fn ranks_desc(scores: &[f64]) -> Vec<usize> {
    let order = order_desc(scores);
    let mut r = vec![0usize; scores.len()];
    for (rank, &idx) in order.iter().enumerate() {
        r[idx] = rank;
    }
    r
}

/// Reciprocal Rank Fusion of two explicit score arrays (both higher = better, aligned by index) —
/// a dense signal (cosine) and a sparse one (BM25). Returns indices in fused order, best first.
#[must_use]
pub fn rrf_fuse_scores(dense: &[f64], sparse: &[f64], k0: usize) -> Vec<usize> {
    let n = dense.len().max(sparse.len());
    if n == 0 {
        return Vec::new();
    }
    let dr = ranks_desc(dense);
    let sr = ranks_desc(sparse);
    let k0 = k0 as f64;
    let fused: Vec<f64> = (0..n)
        .map(|i| {
            let di = dr.get(i).copied().unwrap_or(n) as f64;
            let si = sr.get(i).copied().unwrap_or(n) as f64;
            1.0 / (k0 + di) + 1.0 / (k0 + si)
        })
        .collect();
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| {
        fused[b]
            .partial_cmp(&fused[a])
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    order
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenize_lowercases_and_keeps_alnum_underscore() {
        assert_eq!(tokenize("Hello, World!"), vec!["hello", "world"]);
        assert_eq!(tokenize("a_b-C9"), vec!["a_b", "c9"]);
        assert_eq!(tokenize("   "), Vec::<String>::new());
    }

    #[test]
    fn bm25_scores_the_lexically_matching_doc_highest() {
        let docs: Vec<String> = vec![
            "unrelated text about weather".into(),
            "the convention is to use tabs".into(),
            "something else entirely".into(),
        ];
        let ix = build_index(&docs);
        let s = bm25_scores("convention tabs", &ix, 1.5, 0.75);
        assert!(s[1] > s[0] && s[1] > s[2], "doc 1 should win: {s:?}");
    }

    #[test]
    fn empty_index_scores_all_zero() {
        let ix = build_index(&[]);
        assert!(bm25_scores("x", &ix, 1.5, 0.75).is_empty());
    }

    #[test]
    fn rrf_fuse_prefers_a_doc_strong_on_either_signal() {
        // doc 0 strong dense, doc 1 strong sparse, doc 2 weak on both.
        let dense = [0.9, 0.1, 0.2];
        let sparse = [0.0, 5.0, 0.1];
        let order = rrf_fuse_scores(&dense, &sparse, 60);
        // docs 0 and 1 fuse to the top two (each is rank-0 on one signal); doc 2 is last.
        assert_eq!(order[2], 2, "weak-on-both must be last: {order:?}");
    }

    /// #574: the streaming scorer must reproduce the in-memory index **exactly**, not approximately.
    ///
    /// This is the whole recall-quality claim of moving chunk text to disk. The retained index (a
    /// per-document term-frequency map) goes away; the corpus statistics stay resident and each
    /// candidate's own term frequencies are recomputed from its text at query time. If the two paths
    /// disagree by even one ULP the *ordering* can flip between two near-tied chunks and recall
    /// changes silently — the exact failure mode this test exists to forbid.
    ///
    /// The corpus is deliberately awkward: repeated terms, a term in every document (IDF ≈ 0), a
    /// unicode/identifier mix that tokenizes unevenly, one empty document (len 0 against a non-zero
    /// `avgdl`), and a query whose terms appear in some documents only.
    #[test]
    fn the_streaming_scorer_reproduces_the_in_memory_index_exactly() {
        let docs: Vec<String> = vec![
            "the deploy port is 8080 and the host is 127.0.0.1:8097".into(),
            "the convention is tabs; tabs tabs not spaces".into(),
            "".into(),
            "Unrelated filler about weather — no shared terms at all".into(),
            "the the the the the".into(),
            "deploy deploy DEPLOY port port v0.2.0".into(),
        ];
        let query = "the deploy port 8080 tabs convention weather v0.2.0 absent-term";
        let ix = build_index(&docs);
        let stats = CorpusStats::from_docs(&docs);
        assert_eq!(stats.len, ix.len, "per-doc lengths must agree");
        assert_eq!(stats.n, ix.n);
        assert_eq!(stats.df, ix.df, "document frequencies must agree");
        assert_eq!(stats.avgdl(), ix.avgdl, "avgdl must agree");

        let reference = bm25_scores(query, &ix, 1.5, 0.75);
        let q = Bm25Query::new(query, &stats, 1.5, 0.75);
        let streamed: Vec<f64> = docs
            .iter()
            .zip(&stats.len)
            .map(|(text, &len)| q.score(text, len))
            .collect();
        for (i, (got, want)) in streamed.iter().zip(&reference).enumerate() {
            assert_eq!(
                got.to_bits(),
                want.to_bits(),
                "doc {i} ({:?}) diverged: streaming {got} vs in-memory {want}",
                docs[i]
            );
        }
        // …and the ORDERING is the same, which is what recall actually consumes.
        assert_eq!(order_desc(&streamed), order_desc(&reference));
    }

    /// #574: an empty corpus and a query with no in-corpus term both score zero rather than
    /// dividing by `avgdl == 0`. Degenerate-input arms are where a streaming rewrite of this shape
    /// goes to die (`NaN` sorts as neither above nor below and silently scrambles `order_desc`).
    #[test]
    fn an_empty_corpus_or_absent_query_term_scores_zero() {
        let empty = CorpusStats::new();
        assert_eq!(empty.avgdl(), 0.0);
        let q = Bm25Query::new("deploy port", &empty, 1.5, 0.75);
        assert!(q.is_empty());
        assert_eq!(q.score("deploy port", 2), 0.0);

        let stats = CorpusStats::from_docs(&["the convention is tabs".into()]);
        let absent = Bm25Query::new("nothing here matches", &stats, 1.5, 0.75);
        assert!(absent.is_empty(), "no query term is in the corpus");
        assert_eq!(absent.score("the convention is tabs", 4), 0.0);
        // A present term does score, so the arm above is not passing vacuously.
        let present = Bm25Query::new("tabs", &stats, 1.5, 0.75);
        assert!(!present.is_empty());
        assert!(present.score("the convention is tabs", 4) > 0.0);
    }
}
