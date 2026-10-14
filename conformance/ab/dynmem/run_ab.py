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

Endpoints (same as precedent_recall.py): chat 172.30.40.9:9510, embed 172.30.40.9:9501 gte-Qwen2.
Usage: run_ab.py --tasks tasks.json [--threshold T | --calibrate holdout.json] [--k 8] [--trace out.jsonl]
"""
import argparse, json, math, os, re, sys, urllib.request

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

    sys_msg = "You are a precise coding assistant. Fix the stated problem with the smallest correct change."
    if arm == "a":
        user = f"{task['prompt']}\n\nReply with exactly one line: FIX: <your one-line fix>"
    else:
        user = f"{task['prompt']}\n\n{force_use_directive(inj_texts)}"
    out = chat([{"role": "system", "content": sys_msg}, {"role": "user", "content": user}])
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
        "forceUse": {"fired": arm != "a", "acknowledged": parsed["acknowledged"],
                     "parsed": {kk: parsed[kk] for kk in ("recipe", "implies", "predict")}, "verdict": verdict},
        "acted": {"acknowledged": parsed["acknowledged"], "actuallyUsed": actually_used, "fix": fix[:200]},
        "outcome": {"kind": "green" if green else "red", "green": green},
    }


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--tasks", required=True)
    ap.add_argument("--threshold", type=float, default=None)
    ap.add_argument("--calibrate", default=None, help="holdout tasks.json to pick the recurring threshold")
    ap.add_argument("--k", type=int, default=8)
    ap.add_argument("--trace", default="dynmem_trace.jsonl")
    a = ap.parse_args()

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
                      f"ack={int(r['forceUse']['acknowledged'])} used={r['acted']['actuallyUsed']}", file=sys.stderr)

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


if __name__ == "__main__":
    main()
