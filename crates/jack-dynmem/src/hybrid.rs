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
}
