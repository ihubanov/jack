"""Corrected analysis for the needle replication (#901). Stdlib only.

Usage: python3 analyze_needle_corrected.py rows.jsonl

Same inputs and the same frozen protocol shape as `analyze_needle.py`, with one fix: the frozen
script keys its clusters by (task, seed) only, so within an arm each length's row overwrites the
one before it and only the 2400-turn rows survive into a "pooled" figure. Here a cluster is
(task, seed) holding ALL five lengths and BOTH arms, so every one of the 240 cells is pooled.

Paired cluster bootstrap over task x seed, 20,000 resamples, seed 20261209, the paper's shape:
the statistic is the difference of pooled means. Prints the pass-rate difference with its 95% CI,
the validity gate, and the per-length table with request-token medians.

Medians, not the ratio of means, are the robust size figure: a cell's `req_tokens` is the sum of
several model calls in the apply turn for about a quarter of the cells, so the mean is confounded
by call count.
"""

import json
import random
import statistics
import sys

B = 20000
SEED = 20261209
VALID_FULL_MIN = 0.75


def main():
    rows = [json.loads(line) for line in open(sys.argv[1])]
    cells = [r for r in rows if r.get("pass") is not None]
    if not cells:
        print("no cells")
        return

    # A cluster is task x seed and holds every length for both arms, so a resample carries the
    # full cell set and the pairing is real at every length.
    clusters = {}
    for r in cells:
        clusters.setdefault((r["task"], r["seed"]), {"full": [], "jack": []})[r["arm"]].append(r)
    paired = {k: v for k, v in clusters.items() if v["full"] and v["jack"]}

    def arms(cl):
        full = sum(1 for v in cl for r in v["full"] if r["pass"])
        jack = sum(1 for v in cl for r in v["jack"] if r["pass"])
        nf = sum(len(v["full"]) for v in cl)
        nj = sum(len(v["jack"]) for v in cl)
        return full / nf, jack / nj, full, jack, nf, nj

    keys = sorted(paired)
    full_rate, jack_rate, f, j, nf, nj = arms(paired.values())
    diff = jack_rate - full_rate

    rng = random.Random(SEED)
    boots = []
    for _ in range(B):
        samp = [paired[rng.choice(keys)] for _ in keys]
        bf, bj, _, _, _, _ = arms(samp)
        boots.append(bj - bf)
    boots.sort()
    lo, hi = boots[int(0.025 * B)], boots[int(0.975 * B) - 1]

    print(f"clusters={len(paired)} full={full_rate:.3f} jack={jack_rate:.3f} "
          f"diff={diff:+.3f} 95% CI [{lo:+.3f}, {hi:+.3f}]")
    print(f"raw: full {f}/{nf}, jack {j}/{nj}")
    if full_rate < VALID_FULL_MIN:
        print("VERDICT: INVALID (full context below 75%: tasks not solvable)")
    else:
        print("VERDICT: valid")

    print("\ndescriptive (not tested): per length and arm")
    for length in sorted({r["session_len"] for r in cells}):
        line = [f"  {length:>5}"]
        for arm in ("full", "jack"):
            rs = [r for r in cells if r["session_len"] == length and r["arm"] == arm]
            toks = [r["req_tokens"] for r in rs if r.get("req_tokens")]
            med = f"{statistics.median(toks):.0f}" if toks else "n/a"
            line.append(f"{sum(1 for r in rs if r['pass'])}/{len(rs)} passed  "
                        f"median req tokens {med}")
        print("  ".join(line))


if __name__ == "__main__":
    main()
