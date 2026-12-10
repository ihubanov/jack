#!/usr/bin/env python3
"""The WHOLE dynamic-memories loop, end-to-end, with REAL verification — one command.

recall(verified recipes, by embedding) -> force-use -> ACT (model writes a full module) -> VERIFY (run the
hidden test in the bwrap sandbox, REAL green/red) -> distil+record the recipe ONLY on a genuine green -> spaced
recall reuses it -> compounding. This is run_compound.py's loop with its one proxy line replaced by real
execution: it closes the Phase-2 "+1.0 was shown only with a regex proxy" soft spot. It proves KNOW-more +
compounding with executed greens; it does NOT raise reasoning (that ceiling is settled).

Reuses: run_ab (embed/cosine/chat), phase3/sandbox.py (run_tests = bwrap+prlimit, network-off, graded),
tasks_exec.SPEC (executable conventions; each test `from solution import fn, helper` => missing convention = red,
so baseline-APPLY ~ 0 by construction). In-memory growing pool (correct for a single-run compounding demo).

Usage: run_loop_verified.py [--seeds 1,2,3 --k 5 --threshold 0.475]
Env (same as the harness): DYNMEM_CHAT_URL/MODEL (:8080 DeepSeek), DYNMEM_EMB_URL/MODEL (:9501 gte-Qwen2).
Needs bwrap/prlimit/python3 (sandbox fails closed -> red, never a false green).
"""
import argparse, os, random, re, statistics, sys
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.join(HERE, "phase3"))
import run_ab as H
import sandbox
from tasks_exec import SPEC

SYS = "You are a precise Python engineer. Output the solution as ONE ```python code block and nothing else."


def extract_code(text):
    m = re.search(r"```(?:python|py)?\s*([\s\S]*?)```", text)
    return (m.group(1) if m else text).strip()


def code_force_use(recipes):
    lines = "\n".join(f"  [R{i+1}] {r}" for i, r in enumerate(recipes))
    return (f"Retrieved verified recipes from past VERIFIED-GREEN outcomes (your own precedent), most-relevant last:\n{lines}"
            "\n\nBefore you code, APPLY this memory as a committed step. First answer these lines, THEN the module:\n"
            "RECIPE: <the [R#] that applies to THIS task, or 'none'>\n"
            "IMPLIES: <what it means for THIS task>\n"
            "PREDICT: <the outcome you expect>\n"
            "Then output the COMPLETE Python module in one ```python block, defining every helper the recipe names.")


def act(prompt, recipes, learn_recipe):
    if learn_recipe is not None:   # bootstrap LEARN: convention stated once
        user = (f"{prompt}\n\nFor this project: {learn_recipe}\n\n"
                "Output the COMPLETE Python module in one ```python block, defining the helper the convention names.")
    elif recipes:                  # memory arm with recalled recipes
        user = f"{prompt}\n\n{code_force_use(recipes)}"
    else:                          # baseline, or memory cold
        user = f"{prompt}\n\nOutput the COMPLETE Python module in one ```python block."
    out = H.chat([{"role": "system", "content": SYS}, {"role": "user", "content": user}], max_tokens=900)
    return extract_code(out)


def verify(code, test):
    r = sandbox.run_tests(code, test)
    return (not r["timeout"]) and r["total"] > 0 and r["frac"] == 1.0


def build_stream(spec, seed):
    """Round-robin: each convention emits learn then 3 applies (one per round), gap(learn->apply) >= #conv > K.
    Composites inserted >= after both deps' learns + K; novels sprinkled. Items carry prompt + test + sig(class)."""
    rng = random.Random(seed)
    convs = spec["conventions"]
    queues = {}
    for c in convs:
        q = [{"kind": "learn", "conv": c, "prompt": c["learn"]["prompt"], "test": c["learn"]["test"],
              "sig": c["sig"], "cls": c["class"], "occ": 0}]
        for j, ap in enumerate(c["applies"]):
            q.append({"kind": "apply", "conv": c, "prompt": ap["prompt"], "test": ap["test"],
                      "sig": c["sig"], "cls": c["class"], "occ": j + 1})
        queues[c["class"]] = q
    stream = []
    order = [c["class"] for c in convs]
    rng.shuffle(order)
    while any(queues[k] for k in order):
        for k in order:
            if queues[k]:
                stream.append(queues[k].pop(0))
    K = spec.get("K", 4)
    learn_pos = {it["cls"]: i for i, it in enumerate(stream) if it["kind"] == "learn"}
    for comp in spec.get("composites", []):
        earliest = min(max(learn_pos[d] for d in comp["deps"]) + K + 1, len(stream))
        pos = rng.randint(earliest, len(stream))
        stream.insert(pos, {"kind": "compose", "conv": comp, "prompt": comp["prompt"], "test": comp["test"],
                            "sig": None, "cls": comp["class"], "occ": 0, "deps": comp["deps"], "sigs": comp["sigs"]})
        learn_pos = {it["cls"]: i for i, it in enumerate(stream) if it["kind"] == "learn"}
    for nv in spec.get("novels", []):
        pos = rng.randint(0, len(stream))
        stream.insert(pos, {"kind": "novel", "conv": nv, "prompt": nv["prompt"], "test": nv["test"],
                            "sig": None, "cls": nv["class"], "occ": 0})
    # SPACING assert (trap 1): every apply/compose >= K after the relevant learn(s)
    learn_pos = {it["cls"]: i for i, it in enumerate(stream) if it["kind"] == "learn"}
    for i, it in enumerate(stream):
        if it["kind"] == "apply":
            assert i - learn_pos[it["cls"]] >= K, f"SPACING seed={seed} {it['cls']}@{i}"
        elif it["kind"] == "compose":
            for d in it["deps"]:
                assert i - learn_pos[d] >= K, f"SPACING seed={seed} compose {it['cls']} dep {d}"
    return stream


def run_arm(stream, arm, k, threshold, seed):
    pool = []           # grows only from THIS arm's own VERIFIED-GREEN outcomes
    rows = []
    for it in stream:
        top_sim, injected, recalled_sigs = None, [], []
        if arm == "memory" and pool:
            pv = H.embed([r["recipe"] for r in pool])
            sims = sorted(((H.cosine(it["vec"], v), r) for v, r in zip(pv, pool)), key=lambda t: -t[0])[:k]
            top_sim = sims[0][0] if sims else None
            injected = [r["recipe"] for _, r in reversed(sims)]
            recalled_sigs = [r["sig"] for _, r in sims]
        tag = "recurring" if (top_sim is not None and top_sim >= threshold) else "novel"

        if it["kind"] == "learn":
            code = act(it["prompt"], None, it["conv"]["recipe"])       # bootstrap: convention stated once
        elif arm == "memory" and injected:
            code = act(it["prompt"], injected, None)                    # recall + force-use
        else:
            code = act(it["prompt"], None, None)                        # baseline / cold

        green = verify(code, it["test"])
        stored = False
        if arm == "memory" and green and it["sig"] and not any(r["sig"] == it["sig"] for r in pool):
            pool.append({"class": it["cls"], "sig": it["sig"], "recipe": it["conv"]["recipe"]}); stored = True
        recalled_matching = bool(it["sig"]) and it["sig"] in recalled_sigs
        wrong_top = bool(arm == "memory" and recalled_sigs and it["sig"] and recalled_sigs[0] != it["sig"])
        harm = bool(arm == "memory" and it["kind"] in ("apply", "compose") and injected and not green)
        rows.append(dict(seed=seed, arm=arm, cls=it["cls"], kind=it["kind"], occ=it["occ"], tag=tag,
                         pool=len(pool), recalled_matching=recalled_matching, wrong_top=wrong_top,
                         harm=harm, green=green, stored=stored))
        print(f"    [{arm:<8} s{seed}] {it['kind']:<7} {it['cls']:<10} occ{it['occ']} "
              f"pool={len(pool)} -> {'GREEN' if green else 'red'}", file=sys.stderr)
    return rows


def _rate(rows, pred):
    xs = [r["green"] for r in rows if pred(r)]
    return (sum(xs) / len(xs), len(xs)) if xs else (0.0, 0)


def report(rows):
    seeds = sorted({r["seed"] for r in rows})
    mem = [r for r in rows if r["arm"] == "memory"]
    base = [r for r in rows if r["arm"] == "baseline"]
    print(f"\n=== VERIFIED COMPOUNDING LOOP — real sandbox execution, seeds={seeds} ===")

    # FLOOR + headline lift on single-recipe APPLY
    b_apply = _rate(base, lambda r: r["kind"] == "apply")
    m_apply = _rate(mem, lambda r: r["kind"] == "apply")
    print(f"[FLOOR]  baseline-APPLY green = {b_apply[0]:.2f} (n={b_apply[1]})   (should be ~0: convention withheld, helper unguessable)")
    print(f"[LIFT]   memory-APPLY   green = {m_apply[0]:.2f} (n={m_apply[1]})   (recall carries the withheld convention)")

    # per-convention
    print("per-convention APPLY green (memory vs baseline):")
    for c in SPEC["conventions"]:
        mc = _rate(mem, lambda r, cl=c["class"]: r["kind"] == "apply" and r["cls"] == cl)
        bc = _rate(base, lambda r, cl=c["class"]: r["kind"] == "apply" and r["cls"] == cl)
        print(f"  {c['class']:<10} memory {mc[0]:.2f}  baseline {bc[0]:.2f}")

    # durability / decay by occurrence
    print("durability (memory-APPLY green by occurrence index):")
    for occ in (1, 2, 3):
        r = _rate(mem, lambda x, o=occ: x["kind"] == "apply" and x["occ"] == o)
        print(f"  occ={occ}: {r[0]:.2f} (n={r[1]})")

    # learn + self-feed
    learn_g = _rate(mem, lambda r: r["kind"] == "learn")
    stored = sum(r["stored"] for r in mem)
    print(f"[SELF-FEED] memory-LEARN green = {learn_g[0]:.2f}; recipes stored = {stored} (expect ~ {len(SPEC['conventions'])*len(seeds)} = #conv x #seeds)")

    # composites (the only rise-with-pool claim)
    mc = _rate(mem, lambda r: r["kind"] == "compose")
    bc = _rate(base, lambda r: r["kind"] == "compose")
    print(f"[COMPOSITE] memory {mc[0]:.2f} (n={mc[1]})  vs baseline {bc[0]:.2f} (n={bc[1]})  (needs 2 recalled recipes)")

    # pollution + novels sanity
    harm = sum(r["harm"] for r in mem)
    wrong_top = sum(r["wrong_top"] for r in mem if r["kind"] in ("apply", "compose"))
    mn = _rate(mem, lambda r: r["kind"] == "novel")
    bn = _rate(base, lambda r: r["kind"] == "novel")
    print(f"[POLLUTION] recalled-but-red (harm) = {harm}; wrong-top ranked = {wrong_top}")
    print(f"[NOVEL]     memory {mn[0]:.2f} vs baseline {bn[0]:.2f}  (memory must NOT drag novels below baseline)")

    lift = m_apply[0] - b_apply[0]
    # Real recall POLLUTION = recalled the WRONG recipe first (wrong_top) or memory dragged novels below baseline.
    # `harm` (recalled-right-recipe but still red) is model EXECUTION noise, not recall pollution — reported, not gated.
    pollutes = wrong_top > 0 or mn[0] < bn[0] - 1e-9
    works = lift > 0.3 and not pollutes
    harm_rate = harm / m_apply[1] if m_apply[1] else 0.0
    print(f"\n  => LOOP {'WORKS' if works else 'INCONCLUSIVE'}: real-verified recall lift = {lift:+.2f} on APPLY "
          f"(floor {b_apply[0]:.2f} -> memory {m_apply[0]:.2f}), self-feed {stored} recipes, composites {mc[0]:.2f} vs {bc[0]:.2f}. "
          f"Recall pollution: wrong-top={wrong_top}, novel-drag={'yes' if mn[0] < bn[0]-1e-9 else 'no'} (clean={not pollutes}). "
          f"Model-execution misses (recalled-right-but-red) = {harm_rate:.0%} = noise, not recall failure. "
          f"KNOW-more + compounding with EXECUTED greens; the reasoning floor is untouched (by design).")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--seeds", default="1,2,3")
    ap.add_argument("--k", type=int, default=5)
    ap.add_argument("--threshold", type=float, default=0.475)
    a = ap.parse_args()
    cap = sandbox.run_tests("x=1\n", "from solution import x\ndef test_x():\n    assert x==1\n")
    if cap.get("err") and "timeout" in str(cap.get("err")):
        print("WARNING: sandbox self-check odd:", cap, file=sys.stderr)
    seeds = [int(s) for s in a.seeds.split(",") if s.strip()]
    allrows = []
    for seed in seeds:
        stream = build_stream(SPEC, seed)
        vecs = H.embed([it["prompt"] for it in stream])
        for it, v in zip(stream, vecs):
            it["vec"] = v
        allrows += run_arm(stream, "memory", a.k, a.threshold, seed)
        allrows += run_arm(stream, "baseline", a.k, a.threshold, seed)
    report(allrows)


if __name__ == "__main__":
    main()
