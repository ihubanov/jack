"""Primary analysis for the needle replication (#901). Stdlib only.

Usage: python3 analyze_needle.py rows.jsonl

Paired bootstrap over task x seed clusters, 20,000 resamples, the paper's shape
(`analyze_heldout.py`): cells are paired within a cluster, the statistic is the difference of
pooled means. Prints the pass-rate difference with its 95% CI, the validity gate, and the
400-turn request-size ratio. The ratio is the `jack`/`full` mean over 400-turn cells.
"""

import json
import random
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

    clusters = {}
    for r in cells:
        clusters.setdefault((r["task"], r["seed"]), {})[r["arm"]] = r
    # A cluster only counts where BOTH arms ran, so the pairing is real.
    paired = {k: v for k, v in clusters.items() if "full" in v and "jack" in v}

    def arms(pairs):
        full = sum(1 for v in pairs.values() if v["full"]["pass"])
        jack = sum(1 for v in pairs.values() if v["jack"]["pass"])
        return full, jack, len(pairs)

    f, j, n = arms(paired)
    full_rate, jack_rate = f / n, j / n
    diff = jack_rate - full_rate

    keys = sorted(paired)
    rng = random.Random(SEED)
    boots = []
    for _ in range(B):
        samp = [paired[rng.choice(keys)] for _ in keys]
        bf, bj, bn = arms({i: v for i, v in enumerate(samp)})
        boots.append(bj / bn - bf / bn)
    boots.sort()
    lo, hi = boots[int(0.025 * B)], boots[int(0.975 * B) - 1]

    print(f"clusters={n} full={full_rate:.3f} jack={jack_rate:.3f} "
          f"diff={diff:+.3f} 95% CI [{lo:+.3f}, {hi:+.3f}]")
    if full_rate < VALID_FULL_MIN:
        print("VERDICT: INVALID (full context below 75%: tasks not solvable)")
    else:
        print("VERDICT: valid")

    # 400 turns is reported for continuity with the paper, but both arms sit at the same size
    # there because the histories are still below the fold's trigger (#901); 2400 is the length
    # where the fold genuinely engages, so that is the ratio that means something.
    for length in (2400, 400):
        print(f"\nrequest-size ratio at {length} turns (jack/full), descriptive")
        for cluster in ("held_out", "original"):
            rs = [r for r in rows if r["session_len"] == length]
            if cluster == "held_out":
                rs = [r for r in rs if r["held_out"]]
            else:
                rs = [r for r in rs if not r["held_out"]]
            full_t = [r["req_tokens"] for r in rs if r["arm"] == "full" and r.get("req_tokens")]
            jack_t = [r["req_tokens"] for r in rs if r["arm"] == "jack" and r.get("req_tokens")]
            if full_t and jack_t:
                print(f"  {cluster}: full {sum(full_t)/len(full_t):.0f} tok  "
                      f"jack {sum(jack_t)/len(jack_t):.0f} tok  "
                      f"ratio {sum(jack_t)/len(jack_t) / (sum(full_t)/len(full_t)):.3f}")

    print("\ndescriptive (not tested): per arm / task / length")
    for label, keyf in [("arm", lambda r: r["arm"]), ("task", lambda r: r["task"]),
                        ("length", lambda r: r["session_len"])]:
        groups = {}
        for r in cells:
            groups.setdefault(keyf(r), []).append(r)
        for g in sorted(groups, key=str):
            gs = groups[g]
            toks = [r["req_tokens"] for r in gs if r.get("req_tokens")]
            mean_tok = f"{sum(toks)/len(toks):.0f}" if toks else "n/a"
            print(f"  {label}={g}: {sum(1 for r in gs if r['pass'])}/{len(gs)} passed  "
                  f"mean req tokens {mean_tok}")


if __name__ == "__main__":
    main()
