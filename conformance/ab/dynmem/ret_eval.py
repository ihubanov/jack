#!/usr/bin/env python3
"""Offline retrieval eval: does HYBRID recall (BM25 ∪ cosine, RRF) lift the true note into the top-cand_n
shortlist more often than plain cosine? Measures in_pool@N only — embeddings + BM25, NO Hunch, NO :8080 chat —
so it is cheap and does not contend with a running end-to-end job.

Mirrors the harness KB: 1000 ambient noise notes (make_noise seed 0) + the real convention recipes (one per
class), queried by the WITHHELD-convention apply/compose task prompts. Reports in_pool@N for cosine vs hybrid,
and for each cosine miss that hybrid recovers, the true note's cosine rank (why cosine missed)."""
import argparse, os, sys
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import run_ab as H
import run_loop_verified as V
import hybrid_recall as HR
from tasks_exec import SPEC
from run_ctx_vs_mem import make_noise


def in_pool(order, kb_sigs, sig, n):
    return any(kb_sigs[i] == sig for i in order[:n])


def argsort_desc(xs):
    return sorted(range(len(xs)), key=lambda i: -xs[i])


def true_rank(order, kb_sigs, sig):
    for rank, i in enumerate(order):
        if kb_sigs[i] == sig:
            return rank
    return None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--seeds", default="1,2,3")
    ap.add_argument("--noise", type=int, default=1000)
    ap.add_argument("--cands", default="10,20,30,50")
    a = ap.parse_args()
    seeds = [int(s) for s in a.seeds.split(",") if s.strip()]
    cands = [int(c) for c in a.cands.split(",") if c.strip()]

    noise = make_noise(a.noise, seed=0)
    noise_vecs = H.embed([n["recipe"] for n in noise]) if noise else []

    tot = {c: {"cos": 0, "hyb": 0, "n": 0} for c in cands}
    recovered = []  # (cls, cosine_rank, hybrid_rank)
    for seed in seeds:
        stream = V.build_stream(SPEC, seed)
        real = {}
        for it in stream:
            if it.get("sig") and it.get("conv"):
                real.setdefault(it["sig"], it["conv"]["recipe"])
        kb_texts = list(real.values()) + [n["recipe"] for n in noise]
        kb_sigs = list(real.keys()) + [None] * len(noise)
        kb_vecs = H.embed(list(real.values())) + noise_vecs
        index = HR.build_index(kb_texts)

        apply_items = [it for it in stream if it["kind"] in ("apply", "compose") and it.get("sig")]
        q_vecs = H.embed([it["prompt"] for it in apply_items])
        for it, qv in zip(apply_items, q_vecs):
            sig = it["sig"]
            cos = [H.cosine(qv, kv) for kv in kb_vecs]
            bm = HR.bm25_scores(it["prompt"], index)
            cos_order = argsort_desc(cos)
            hyb_order = HR.rrf_order(cos, bm)
            for c in cands:
                tot[c]["n"] += 1
                if in_pool(cos_order, kb_sigs, sig, c):
                    tot[c]["cos"] += 1
                if in_pool(hyb_order, kb_sigs, sig, c):
                    tot[c]["hyb"] += 1
            # diagnostic at cand=20: cases cosine misses but hybrid catches
            cr = true_rank(cos_order, kb_sigs, sig)
            hr = true_rank(hyb_order, kb_sigs, sig)
            if cr is not None and cr >= 20 and hr is not None and hr < 20:
                recovered.append((it["cls"], cr, hr))

    print(f"\n==== offline retrieval eval: cosine vs hybrid(BM25∪cosine RRF)  seeds={seeds} noise={a.noise} ====")
    print("cand_n | in_pool cosine | in_pool hybrid | delta")
    for c in cands:
        t = tot[c]
        cr = t["cos"] / t["n"]; hr = t["hyb"] / t["n"]
        print(f"{c:>6} |  {t['cos']}/{t['n']} = {cr:.3f}   |  {t['hyb']}/{t['n']} = {hr:.3f}   | {hr-cr:+.3f}")
    print(f"\nrecovered by hybrid at cand_n=20 (true note outside cosine top-20 but inside hybrid top-20): {len(recovered)}")
    for cls, cr, hr in recovered:
        print(f"  {cls:<12} cosine_rank={cr:>4} -> hybrid_rank={hr:>3}")


if __name__ == "__main__":
    main()
