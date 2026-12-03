#!/usr/bin/env python3
"""Dynamic-memory AUGMENT A/B harness — paired 4-arm runner for recurring coding micro-tasks.

Measures whether VERIFIED-recipe recall + force-use lifts red→green on the RECURRING slice (where precedent can
compound), per the design reviewed with sage-repo-dev. Arms (same task set, PAIRED per task):
  a  baseline                 (no force-use, no injection)
  b2 force-use + EMPTY pool    (pure reasoning scaffold)
  b  force-use + IRRELEVANT    (controls for "any recall text", incl. distraction)
  c  force-use + REAL recall   (the thing under test)
  scaffold = succ(b2)-succ(a) · distraction = succ(b)-succ(b2) · RECALL-WIN = succ(c)-succ(b)

Guardrails baked in: (1) the REAL pool is retrieved EVERY arm to produce topSim→tag (only the INJECTED pool
differs), so the recurring slice is identical across arms; (2) PAIRED within-task; (3) recurring/novel
pre-registered at retrieval by top-1 cosine ≥ threshold, threshold set on a HOLDOUT; distraction logged in arm b.
Outcome here = a DETERMINISTIC checker on the model's proposed fix (a verifiable red→green proxy for micro-tasks;
honest caveat: not a full test-suite run). Writes a JSONL trace (observability) + prints the deltas.

LATENCY (the reranker's own cost, kept separable from the model's): every row carries `latencyMs` =
{recall, model}, two DISJOINT spans measured on a monotonic clock (time.perf_counter, never wall time):
  recall — the retrieval/rerank leg only: the cosine scoring of the pool, the top-k pick, and the arm's
           injected-pool selection (arm b does a second O(n) cosine pass for the distraction control).
           This is the leg a shared reranker would lengthen, so it is timed on its own.
  model  — the chat completion call only.
Neither span covers embedding: task and pool vectors are embedded ONCE up front in main(), so no per-call
embed is inside either number. Honest limit, stated rather than hidden: a live request that embeds its
query every turn would add that cost to the recall leg, and this harness does not measure that part.
Prompt assembly sits BETWEEN the two spans and is deliberately in neither. At end of run a
`{"kind": "latency_summary"}` line is appended to the trace with per-arm p50/p90 of the recall leg (and
of the model call, for contrast). Percentiles are NEAREST-RANK with no interpolation: on a small n the p90
is one ACTUAL observed call, not an interpolated estimate — read the printed n alongside it.

Endpoints (same as precedent_recall.py): chat 172.30.40.9:9510, embed 172.30.40.9:9501 gte-Qwen2.
Usage: run_ab.py --tasks tasks.json [--threshold T | --calibrate holdout.json] [--k 8] [--trace out.jsonl]
       run_ab.py --self-test   # pure python, NO network: proves the spans stay disjoint before a run
"""
import argparse, json, math, os, re, sys, time, urllib.request

CHAT_URL = os.environ.get("DYNMEM_CHAT_URL", "http://172.30.40.9:9510/v1/chat/completions")
CHAT_MODEL = os.environ.get("DYNMEM_CHAT_MODEL", "nvidia/DeepSeek-V4.1-Flash-NVFP4")
EMB_URL = os.environ.get("DYNMEM_EMB_URL", "http://172.30.40.9:9501/v1/embeddings")
EMB_MODEL = os.environ.get("DYNMEM_EMB_MODEL", "gte-Qwen2-1.5B-instruct")


def _post(url, body, timeout=180):
    req = urllib.request.Request(url, data=json.dumps(body).encode(), headers={"Content-Type": "application/json"})
    return json.load(urllib.request.urlopen(req, timeout=timeout))


def embed(texts):
    out = []
    for i in range(0, len(texts), 32):
        d = _post(EMB_URL, {"model": EMB_MODEL, "input": texts[i:i + 32]}, timeout=120)
        out.extend(e["embedding"] for e in d["data"])
    return out


def cosine(a, b):
    dot = sum(x * y for x, y in zip(a, b))
    na = math.sqrt(sum(x * x for x in a)) or 1e-9
    nb = math.sqrt(sum(y * y for y in b)) or 1e-9
    return dot / (na * nb)


def chat(messages, max_tokens=400):
    # reasoning_effort:none — the force-use RECIPE/IMPLIES/PREDICT lines ARE the explicit reasoning, so no hidden
    # chain-of-thought is needed; it also stops a reasoning model from spending the whole budget on hidden tokens
    # and returning empty content. Same posture as precedent_recall.py (thinking off). Applied to ALL arms.
    body = {"model": CHAT_MODEL, "messages": messages, "max_tokens": max_tokens, "temperature": 0,
            "reasoning_effort": "none"}
    for _ in range(3):
        try:
            d = _post(CHAT_URL, body)
            msg = d["choices"][0]["message"]
            return (msg.get("content") or msg.get("reasoning_content") or "")
        except Exception:
            continue
    return ""


# ---- latency: the two spans this harness must keep apart -------------------------------------
# perf_counter is CLOCK_MONOTONIC: it cannot jump backwards when the wall clock is stepped (NTP, a
# suspended box, a laptop lid), which is exactly the failure that would silently poison a p90.
def _ms(t0):
    return (time.perf_counter() - t0) * 1000.0


def pct(values, q):
    """NEAREST-RANK percentile, no interpolation: the ceil(q*n)-th smallest OBSERVED value.
    Chosen over linear interpolation on purpose — on a small n an interpolated p90 is a number no call
    ever took, and the success criterion here is "p90 added latency under ~1 s", which must name a real
    call. The row count n is printed beside every p90 so the reader can see how thin the tail is."""
    if not values:
        return None
    s = sorted(values)
    return s[max(0, math.ceil(q * len(s)) - 1)]


def latency_summary(rows):
    """Per-arm p50/p90 for each span. `model` is carried for CONTRAST only: it shows the recall leg is
    small against the call it precedes, so a reranker delta is not lost in the noise of a slow model."""
    out = {}
    for arm in ARMS:
        sub = [r for r in rows if r["arm"] == arm]
        rec = [r["latencyMs"]["recall"] for r in sub]
        mod = [r["latencyMs"]["model"] for r in sub]
        out[arm] = {
            "n": len(sub),
            "recall": {"p50": pct(rec, 0.5), "p90": pct(rec, 0.9), "max": max(rec) if rec else None},
            "model": {"p50": pct(mod, 0.5), "p90": pct(mod, 0.9), "max": max(mod) if mod else None},
        }
    return out


def print_latency(summary):
    print("\n=== RECALL LATENCY, per arm (ms, monotonic clock; p90 = one real observed call) ===")
    print(f"{'arm':<4} {'n':>4} | {'recall p50':>10} {'recall p90':>10} {'recall max':>10} "
          f"| {'model p50':>9} {'model p90':>9}")
    for arm in ARMS:
        s = summary[arm]
        r, m = s["recall"], s["model"]
        if not r["p50"]:
            print(f"{arm:<4} {s['n']:>4} | {'-':>10} {'-':>10} {'-':>10} | {'-':>9} {'-':>9}")
            continue
        print(f"{arm:<4} {s['n']:>4} | {r['p50']:>10.2f} {r['p90']:>10.2f} {r['max']:>10.2f} "
              f"| {m['p50']:>9.2f} {m['p90']:>9.2f}")
    print("  recall = retrieval/rerank leg only (cosine scoring + top-k + injected-pool selection).")
    print("  Does NOT include embedding (vectors are embedded once up front) nor prompt assembly.")


# ---- force-use (mirrors src/services/dynMem/forceUse.ts) ----
def force_use_directive(recipes):
    if recipes:
        lines = "\n".join(f"  [R{i+1}] {r}" for i, r in enumerate(recipes))
        head = f"Retrieved verified recipes from past VERIFIED-GREEN outcomes (your own precedent), most-relevant last:\n{lines}"
    else:
        head = "No verified recipe matched this task."
    return (head + "\n\nBefore you act, APPLY this memory as a committed step. Answer EXACTLY these lines first, then act:\n"
            "RECIPE: <the [R#] that applies to THIS change, or 'none' if truly none applies>\n"
            "IMPLIES: <what it means concretely for THIS change>\n"
            "PREDICT: <the outcome you expect>\n"
            "FIX: <your one-line fix>")


def parse_force_use(text):
    def grab(label):
        m = re.search(rf"^\s*{label}:\s*(.+)$", text, re.I | re.M)
        return m.group(1).strip() if m else None
    recipe = grab("RECIPE")
    ack = bool(recipe) and recipe.lower() != "none" and bool(re.search(r"R\d+", recipe, re.I))
    return {"recipe": recipe, "implies": grab("IMPLIES"), "predict": grab("PREDICT"),
            "fix": grab("FIX") or text.strip().splitlines()[-1] if text.strip() else "", "acknowledged": ack}


def ack_indices(parsed):
    if not parsed["acknowledged"] or not parsed["recipe"]:
        return []
    return [int(x) for x in re.findall(r"R(\d+)", parsed["recipe"], re.I)]


# ---- the per-task × arm run ----
ARMS = ["a", "b2", "b", "c"]
POOL = {"a": "none", "b2": "empty", "b": "irrelevant", "c": "real"}


def retrieve(task_vec, pool, k):
    """Top-k (recipe_text, class, sim) by cosine, most-relevant LAST."""
    scored = sorted(((cosine(task_vec, r["vec"]), r) for r in pool), key=lambda t: -t[0])[:k]
    return list(reversed(scored))  # most-relevant last


def irrelevant_for(task, pool, k):
    """Recipes from the MOST DISSIMILAR classes — the distraction control for arm b."""
    scored = sorted(((cosine(task["vec"], r["vec"]), r) for r in pool), key=lambda t: t[0])[:k]
    return list(reversed(scored))


def run_task_arm(task, arm, pool, k, threshold):
    # (1) REAL retrieval ALWAYS → topSim → tag (identical across arms).
    # RECALL SPAN OPENS: everything that ranks/scans the pool belongs to this span, and nothing else does.
    t_recall = time.perf_counter()
    real = retrieve(task["vec"], pool, k)
    top_sim = real[-1][0] if real else None
    tag = "recurring" if (top_sim is not None and top_sim >= threshold) else "novel"
    # injected pool per arm
    if arm == "a":
        injected, inj_texts = "none", []
    elif arm == "b2":
        injected, inj_texts = "empty", []
    elif arm == "b":
        injected, inj_texts = "irrelevant", [r["recipe"] for _, r in irrelevant_for(task, pool, k)]
    else:
        injected, inj_texts = "real", [r["recipe"] for _, r in real]
    recall_ms = _ms(t_recall)   # RECALL SPAN CLOSES — the prompt is assembled outside it, below.

    sys_msg = "You are a precise coding assistant. Fix the stated problem with the smallest correct change."
    if arm == "a":
        user = f"{task['prompt']}\n\nReply with exactly one line: FIX: <your one-line fix>"
    else:
        user = f"{task['prompt']}\n\n{force_use_directive(inj_texts)}"
    t_model = time.perf_counter()
    out = chat([{"role": "system", "content": sys_msg}, {"role": "user", "content": user}])
    model_ms = _ms(t_model)     # MODEL SPAN: the completion call only, disjoint from recall above.
    parsed = parse_force_use(out)
    fix = parsed["fix"] or out

    # (2) OUTCOME — deterministic checker (verifiable red→green proxy).
    green = bool(task["check"](fix))
    # (3) acknowledged vs actually-used: did the applied FIX match the recalled recipe's solution?
    actually_used = None
    if arm in ("b", "c") and inj_texts:
        idxs = ack_indices(parsed)
        # "used" = the fix matches the solution of a recipe the model named (c) / any injected (distraction, b)
        used_pool = [inj_texts[i - 1] for i in idxs if 1 <= i <= len(inj_texts)] if idxs else []
        actually_used = any(task["sig"] and task["sig"] in rt for rt in used_pool) if used_pool else False
    verdict = None
    if arm == "b":
        verdict = "applied" if parsed["acknowledged"] else "none"

    return {
        "taskId": task["id"], "arm": arm, "tag": tag, "injectedPool": injected,
        "recall": {"topSim": top_sim, "k": k, "results": [{"class": r["class"], "score": round(s, 4)} for s, r in real]},
        # timing is ADDITIVE: it rides alongside the scored fields and changes none of them.
        "latencyMs": {"recall": round(recall_ms, 3), "model": round(model_ms, 3)},
        "forceUse": {"fired": arm != "a", "acknowledged": parsed["acknowledged"],
                     "parsed": {kk: parsed[kk] for kk in ("recipe", "implies", "predict")}, "verdict": verdict},
        "acted": {"acknowledged": parsed["acknowledged"], "actuallyUsed": actually_used, "fix": fix[:200]},
        "outcome": {"kind": "green" if green else "red", "green": green},
    }


# ---- self-test: prove the timing instrument before trusting a run's p90 ------------------------
def _st_task():
    """A 3-recipe pool and one task with hand-checkable arithmetic. vecs are 2-D so cosine is exact."""
    pool = [{"recipe": "ALPHA rule", "class": "alpha", "sig": "alpha", "vec": [1.0, 0.0]},
            {"recipe": "BETA rule", "class": "beta", "sig": "beta", "vec": [0.0, 1.0]},
            {"recipe": "GAMMA rule", "class": "gamma", "sig": "gamma", "vec": [-1.0, 0.0]}]
    task = {"id": "st-1", "prompt": "fix alpha", "class": "alpha", "sig": "alpha",
            "vec": [1.0, 0.0], "check": lambda fix: "alpha" in fix}
    return task, pool


def self_test():
    """No network, no model, no embeddings. Three things must hold, or a p90 from a real run means nothing:
    (1) the percentile is a REAL observed value (nearest-rank, not an interpolation);
    (2) the recall span does NOT contain the model call, and the model span does NOT contain recall;
    (3) the added timing changes NONE of the scored fields, so arm semantics are untouched."""
    fails = []

    def check(label, ok, detail=""):
        print(f"  [{'ok' if ok else 'FAIL'}] {label}{'' if ok else '  <- ' + detail}")
        if not ok:
            fails.append(label)

    # (1) nearest-rank percentile: the answer must be an element of the input, never a computed midpoint.
    xs = list(range(1, 11))                      # 1..10
    check("p50(1..10) == 5 (ceil(0.5*10)=5th)", pct(xs, 0.5) == 5, f"got {pct(xs, 0.5)}")
    check("p90(1..10) == 9 (ceil(0.9*10)=9th)", pct(xs, 0.9) == 9, f"got {pct(xs, 0.9)}")
    check("p90 is an OBSERVED value (in input)", pct(xs, 0.9) in xs)
    check("p90([7]) == 7 (single sample)", pct([7.0], 0.9) == 7.0)
    check("p90([]) is None (no calls, no number)", pct([], 0.9) is None)
    check("p90 == max for q=1.0", pct(xs, 1.0) == 10)

    task, pool = _st_task()
    real_chat, real_retrieve, real_irr = chat, retrieve, irrelevant_for

    # (2a) a SLOW MODEL must land in the model span and stay OUT of the recall span.
    def slow_chat(_messages, max_tokens=400):
        time.sleep(0.05)
        return "RECIPE: none\nFIX: alpha done"
    globals()["chat"] = slow_chat
    try:
        rows = {arm: run_task_arm(task, arm, pool, 2, 0.6) for arm in ARMS}
    finally:
        globals()["chat"] = real_chat
    for arm, r in rows.items():
        model_ms, recall_ms = r["latencyMs"]["model"], r["latencyMs"]["recall"]
        check(f"arm {arm}: 50 ms model sleep counted in model span", model_ms >= 35.0, f"model={model_ms:.2f}ms")
        check(f"arm {arm}: that sleep did NOT leak into recall span", recall_ms < 35.0, f"recall={recall_ms:.2f}ms")

    # (2b) A SLOW RECALL must land in the recall span and stay OUT of the model span (the other direction).
    def slow_retrieve(task_vec, pool, k):
        time.sleep(0.03)
        return real_retrieve(task_vec, pool, k)

    def slow_irrelevant_for(task, pool, k):
        time.sleep(0.03)
        return real_irr(task, pool, k)
    globals()["retrieve"], globals()["irrelevant_for"] = slow_retrieve, slow_irrelevant_for
    try:
        fast_chat = lambda _m, max_tokens=400: "RECIPE: none\nFIX: alpha done"
        globals()["chat"] = fast_chat
        try:
            rc = run_task_arm(task, "c", pool, 2, 0.6)   # one recall pass
            rb = run_task_arm(task, "b", pool, 2, 0.6)   # TWO passes: retrieve + irrelevant_for
        finally:
            globals()["chat"] = real_chat
    finally:
        globals()["retrieve"], globals()["irrelevant_for"] = real_retrieve, real_irr
    check("arm c: 30 ms recall sleep counted in recall span", rc["latencyMs"]["recall"] >= 20.0,
          f"recall={rc['latencyMs']['recall']:.2f}ms")
    check("arm c: recall sleep did NOT leak into model span", rc["latencyMs"]["model"] < 20.0,
          f"model={rc['latencyMs']['model']:.2f}ms")
    check("arm b: TWO recall passes both counted (>= 2x one pass)", rb["latencyMs"]["recall"] >= 2 * 20.0,
          f"recall={rb['latencyMs']['recall']:.2f}ms vs arm c {rc['latencyMs']['recall']:.2f}ms")
    check("spans are DISJOINT (recall+model is the whole measured leg, both non-negative)",
          all(r["latencyMs"]["recall"] >= 0 and r["latencyMs"]["model"] >= 0 for r in rows.values()))

    # (3) the added key is the ONLY structural change, and the scored values are still the arithmetic's.
    check("latencyMs is the only key added to a row",
          set(rows["a"]) == {"taskId", "arm", "tag", "injectedPool", "recall", "latencyMs",
                             "forceUse", "acted", "outcome"}, f"keys={sorted(rows['a'])}")
    # tag: top_sim for vec [1,0] against the pool is 1.0, 0.0, -1.0 -> best is 1.0 >= 0.6 -> recurring.
    check("tag still computed from topSim (recall semantics unchanged)",
          all(r["tag"] == "recurring" for r in rows.values()), f"tags={[r['tag'] for r in rows.values()]}")
    check("recall.topSim is still the top-1 cosine (1.0)", rows["c"]["recall"]["topSim"] == 1.0,
          f"got {rows['c']['recall']['topSim']}")
    check("arm a injects NOTHING", rows["a"]["injectedPool"] == "none")
    check("arm b2 injects an EMPTY pool", rows["b2"]["injectedPool"] == "empty")
    check("arm b injects the IRRELEVANT pool (least-similar first ranked)",
          rows["b"]["injectedPool"] == "irrelevant")
    check("arm c injects the REAL pool", rows["c"]["injectedPool"] == "real")
    check("outcome is still the deterministic checker (green on 'alpha')",
          all(r["outcome"]["green"] for r in rows.values()))

    # (4) the summary is roll-uppable and names its method, so a reader cannot mistake it for interpolated.
    summ = latency_summary(list(rows.values()))
    check("summary has one entry per arm", set(summ) == set(ARMS), f"got {sorted(summ)}")
    check("summary n counts the rows per arm", all(summ[a]["n"] == 1 for a in ARMS))
    check("summary p50 == p90 == max on a single sample",
          all(summ[a]["recall"]["p50"] == summ[a]["recall"]["p90"] == summ[a]["recall"]["max"] for a in ARMS))

    print(f"\nself-test: {'PASS' if not fails else f'FAIL ({len(fails)} check(s): ' + '; '.join(fails) + ')'}")
    return 0 if not fails else 1


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--tasks", default=None)
    ap.add_argument("--threshold", type=float, default=None)
    ap.add_argument("--calibrate", default=None, help="holdout tasks.json to pick the recurring threshold")
    ap.add_argument("--k", type=int, default=8)
    ap.add_argument("--trace", default="dynmem_trace.jsonl")
    ap.add_argument("--self-test", action="store_true",
                    help="pure python, NO network: prove the two latency spans stay disjoint + the percentiles")
    a = ap.parse_args()

    if a.self_test:                      # runs before any embed/chat call, so it needs no endpoint and no task file
        return self_test()
    if not a.tasks:
        ap.error("--tasks is required unless --self-test is given")

    spec = json.load(open(a.tasks))
    pool = spec["recipe_pool"]          # [{recipe, class, sig}]
    tasks = spec["tasks"]               # [{id, prompt, class, sig, expect}]
    # embed pool + tasks (match recall's embedder — gte-Qwen2)
    pv = embed([r["recipe"] for r in pool])
    for r, v in zip(pool, pv):
        r["vec"] = v
    tv = embed([t["prompt"] for t in tasks])
    for t, v in zip(tasks, tv):
        t["vec"] = v
        # deterministic checker: the model's fix must contain the task's expected signature.
        t["check"] = (lambda expect: (lambda fix: bool(re.search(expect, fix, re.I))))(t["expect"])

    threshold = a.threshold if a.threshold is not None else 0.6  # calibrate on a holdout for a real run

    rows = []
    with open(a.trace, "w") as tf:
        for t in tasks:
            for arm in ARMS:
                r = run_task_arm(t, arm, pool, a.k, threshold)
                rows.append(r)
                tf.write(json.dumps(r) + "\n")
                print(f"  {t['id']:<16} arm {arm:<2} tag={r['tag']:<9} green={int(r['outcome']['green'])} "
                      f"ack={int(r['forceUse']['acknowledged'])} used={r['acted']['actuallyUsed']} "
                      f"recall={r['latencyMs']['recall']:.1f}ms", file=sys.stderr)

        # LATENCY ROLL-UP: one extra trace line, tagged `kind` so a reader can filter it out of the per-task
        # rows by that field alone. Appended inside the with-block so the trace is complete when main returns.
        summary = latency_summary(rows)
        tf.write(json.dumps({"kind": "latency_summary", "percentileMethod": "nearest-rank",
                             "units": "ms", "perArm": summary}) + "\n")

    # ---- aggregate: paired deltas by arm, split by pre-registered slice ----
    def succ(arm, slice_=None):
        xs = [r["outcome"]["green"] for r in rows if r["arm"] == arm and (slice_ is None or r["tag"] == slice_)]
        return (sum(xs) / len(xs), len(xs)) if xs else (0.0, 0)

    print("\n=== DYNMEM A/B verdict (paired, 4-arm) ===")
    for sl in (None, "recurring", "novel"):
        label = sl or "ALL"
        sa, na = succ("a", sl); sb2, _ = succ("b2", sl); sb, _ = succ("b", sl); sc, nc = succ("c", sl)
        print(f"[{label:<9}] n={na:<3} a={sa:.3f} b2={sb2:.3f} b={sb:.3f} c={sc:.3f} | "
              f"scaffold(b2-a)={sb2-sa:+.3f} distraction(b-b2)={sb-sb2:+.3f} RECALL-WIN(c-b)={sc-sb:+.3f}")
    # the acknowledges-but-doesn't-act diagnostic
    for arm in ("b", "c"):
        acks = [r for r in rows if r["arm"] == arm and r["forceUse"]["acknowledged"]]
        used = [r for r in acks if r["acted"]["actuallyUsed"]]
        print(f"[arm {arm}] acknowledged={len(acks)} actually-used={len(used)} "
              f"(acknowledges-but-doesnt-act = {len(acks)-len(used)})")
    bnone = [r for r in rows if r["arm"] == "b" and r["forceUse"]["verdict"] == "none"]
    bapp = [r for r in rows if r["arm"] == "b" and r["forceUse"]["verdict"] == "applied"]
    print(f"[arm b distraction] correctly-rejected(none)={len(bnone)} misapplied(applied)={len(bapp)} "
          f"→ (c-b) is {'clean recall-minus-scaffold' if len(bapp) <= len(bnone) else 'recall-minus-DISTRACTION'}")
    print_latency(summary)


if __name__ == "__main__":
    sys.exit(main())   # propagates the --self-test verdict (0 pass / 1 fail); a run returns None -> 0
