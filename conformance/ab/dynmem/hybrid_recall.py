#!/usr/bin/env python3
"""Hybrid recall — the cheap-retrieval fix for the cosine recall ceiling (NOT the Hunch judge).

Run 3 showed Hunch's selection is exact on whatever reaches the candidate pool, so the only residual miss is
RECALL: the true note never lands in cosine's top-k (some noise note is lexically/semantically closer to the
withheld-convention apply task). Fix on the cheap side: fuse the dense cosine ranking with a sparse LEXICAL
(BM25) ranking via Reciprocal Rank Fusion, so a true note ranked high by EITHER signal is surfaced into a SMALL
shortlist — then the tight Hunch rerank (<=cand_n deliberate calls) stays unchanged. No new endpoint, stdlib only.

This is deliberately NOT a wider cand_n (which pays O(n) more deliberate calls AND lets more noise clear the
gate); it lifts recall on the free retrieval side and keeps the judge tight."""
import math
import re
from collections import Counter

_TOK = re.compile(r"[a-z0-9_]+")


def tokenize(s):
    return _TOK.findall((s or "").lower())


def build_index(docs):
    """docs: list[str]. Returns (doc_tf, doc_len, df, N, avgdl) for BM25."""
    doc_tf, doc_len, df = [], [], Counter()
    for d in docs:
        toks = tokenize(d)
        tf = Counter(toks)
        doc_tf.append(tf)
        doc_len.append(len(toks))
        for t in tf:
            df[t] += 1
    N = len(docs)
    avgdl = (sum(doc_len) / N) if N else 0.0
    return doc_tf, doc_len, df, N, avgdl


def bm25_scores(query, index, k1=1.5, b=0.75):
    doc_tf, doc_len, df, N, avgdl = index
    q = Counter(tokenize(query))
    scores = [0.0] * N
    if not avgdl:
        return scores
    for term, _qf in q.items():
        n_t = df.get(term, 0)
        if not n_t:
            continue
        idf = math.log(1 + (N - n_t + 0.5) / (n_t + 0.5))
        for i in range(N):
            f = doc_tf[i].get(term, 0)
            if not f:
                continue
            denom = f + k1 * (1 - b + b * doc_len[i] / avgdl)
            scores[i] += idf * (f * (k1 + 1)) / denom
    return scores


def _ranks(scores):
    """0-based rank per index (best score = rank 0)."""
    order = sorted(range(len(scores)), key=lambda i: -scores[i])
    r = [0] * len(scores)
    for rank, i in enumerate(order):
        r[i] = rank
    return r


def rrf_order(cosine_sims, bm25, k0=60):
    """Reciprocal Rank Fusion of a dense (cosine) and sparse (bm25) ranking. Both lists aligned to the docs,
    higher = better. Returns doc indices in fused order (best first). k0=60 is the standard RRF constant."""
    n = len(cosine_sims)
    cr = _ranks(cosine_sims)
    br = _ranks(bm25)
    fused = [1.0 / (k0 + cr[i]) + 1.0 / (k0 + br[i]) for i in range(n)]
    return sorted(range(n), key=lambda i: -fused[i])
