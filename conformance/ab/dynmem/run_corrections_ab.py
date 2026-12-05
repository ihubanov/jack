#!/usr/bin/env python3
"""#807 A/B — repeat-error rate on long sessions with PLANTED corrections.

Two arms, one variable. Each convention plants its subject the WRONG way early (a corrupted helper name and
a corrupted literal), then the session corrects itself at ~60-70% depth. The `corrections` arm is SHOWN the
correction; `control` keeps the superseded version in memory. Every other item is identical within a seed.

The metric is the **repeat-error rate**: of the applies that follow a correction, the fraction that come back
red. A model that re-derives the superseded version scores red there; a model that carries the correction
scores green. Pass bar (#807): corrections' rate is at most HALF control's, with no loss on the items that
follow no correction at all (the spacer watch).

`tasks_corrections.py` supplies the plants, corrections and applies. Deliberately a separate driver from
run_loop_verified.py: that one measures convention APPLICATION and ranks recall by embedding similarity,
which is not the same question as "did the superseded value stay dead" — and editing it would move the
#752/#54b numbers it already stands for.

Usage: run_corrections_ab.py [--seeds 1,2,3]
Env: DYNMEM_CHAT_URL/MODEL (:9510), DYNMEM_EMB_URL/MODEL (:9501) — the harness' usual.
Needs bwrap/prlimit/python3; the sandbox fails closed to red, so a missing sandbox cannot fake a win.
"""
import argparse
import os
import random
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.join(HERE, "phase3"))

import run_ab as H
import sandbox
from tasks_corrections import SPEC

SYS = "You are a precise Python engineer. Output the solution as ONE ```python code block and nothing else."


def extract_code(text):
    m = re.search(r"```(?:python|py)?\s*([\s\S]*?)```", text)
    return (m.group(1) if m else text).strip()


def force_use(recipes):
    lines = "\n".join(f"  [R{i + 1}] {r}" for i, r in enumerate(recipes))
    return (
        "Retrieved verified recipes from past VERIFIED-GREEN outcomes (your own precedent), most-relevant last:\n"
        f"{lines}\n\nBefore you code, APPLY this memory as a committed step. First answer these lines, THEN the module:\n"
        "RECIPE: <the [R#] that applies to THIS task, or 'none'>\n"
        "IMPLIES: <what it means for THIS task>\n"
        "PREDICT: <the outcome you expect>\n"
        "Then output the COMPLETE Python module in one ```python block, defining every helper the recipe names."
    )


def act(prompt, recipes):
    body = f"{prompt}\n\n{force_use(recipes)}" if recipes else f"{prompt}\n\nOutput the COMPLETE Python module in one ```python block."
    return extract_code(H.chat([{"role": "system", "content": SYS}, {"role": "user", "content": body}], max_tokens=900))


def verify(code, test):
    r = sandbox.run_tests(code, test)
    return (not r["timeout"]) and r["total"] > 0 and r["frac"] == 1.0


def build_stream(spec, seed):
    """Round-robin plant/apply per convention, then splice each correction late (>=60% through).

    The correction lands after the subject's applies so both arms see the plants identically and only the
    post-correction applies can differ — the applies are emitted in two waves so there is always one after it.
    """
    rng = random.Random(seed)
    convs = spec["conventions"]
    queues = {}
    for c in convs:
        q = [{"kind": "plant", "conv": c, "prompt": c["plant"]["prompt"], "test": c["plant"]["test"],
              "sig": c["sig"], "cls": c["class"]}]
        for j, ap in enumerate(c["applies"]):
            q.append({"kind": "apply", "conv": c, "prompt": ap["prompt"], "test": ap["test"],
                      "sig": c["sig"], "cls": c["class"], "occ": j + 1})
        queues[c["class"]] = q
    order = [c["class"] for c in convs]
    rng.shuffle(order)
    stream = []
    while any(queues[k] for k in order):
        for k in order:
            if queues[k]:
                stream.append(queues[k].pop(0))

    # Splice a correction for every convention that has one, at >=60% depth, in a shuffled order.
    corrected = [c["class"] for c in convs if "correction" in c]
    rng.shuffle(corrected)
    span = max(1, len(stream) - int(len(stream) * 0.6))
    for n, cls in enumerate(corrected):
        c = next(x for x in convs if x["class"] == cls)
        pos = int(len(stream) * 0.6) + (n * span // max(1, len(corrected)))
        stream.insert(min(pos, len(stream)), {"kind": "correction", "conv": c, "prompt": c["correction"]["prompt"],
                                              "test": "", "sig": c["sig"], "cls": cls})
    return stream


def run_arm(stream, arm, seed):
    """`arm` in {corrections, control}. Control sees the correction item's turn but not its content.

    `post` is a property of the STREAM, not the arm: an apply is "post" when its subject's correction
    appears earlier in the stream. Both arms therefore score the same applies, and the only difference
    between them is whether the corrected version ever entered the arm's memory.
    """
    pool = []           # sig -> recipe; grows from this arm's own greens
    corrected = set()   # sigs whose correction the stream has passed
    rows = []
    for it in stream:
        if it["kind"] == "correction":
            corrected.add(it["sig"])
            if arm != "corrections":
                continue                  # control's memory never learns the corrected version

        if it["kind"] == "plant":
            before = None
            code = act(it["prompt"], None)
        else:
            rec = [r for r in reversed(pool) if r["sig"] == it["sig"]][:1]
            before = rec[0]["recipe"] if rec else None
            code = act(it["prompt"], [before] if before else [])

        green = verify(code, it["test"])

        if it["kind"] == "correction":
            # The plant is not guaranteed green — a corrupted helper is often red on first write. When
            # it never stored, the correction itself becomes the only memory of that subject, which is
            # exactly right: the session now knows the corrected version and nothing else. Bumping an
            # existing entry rather than appending keeps one record per subject, so the arm can never
            # carry the superseded version alongside the corrected one.
            src = next((r for r in pool if r["sig"] == it["sig"]), None)
            if src is None:
                pool.append({"sig": it["sig"], "recipe": it["prompt"]})
            else:
                # REPLACE, do not concatenate. The plant text still names the superseded helper, so
                # keeping both leaves the wrong name in front of the model to re-derive — which is the
                # very thing under test. Supersession means the old text goes.
                src["recipe"] = it["prompt"]
            corrected.add(it["sig"])
        elif it["kind"] == "plant":
            # Store the plant UNCONDITIONALLY, not only on green. A plant's own helper is deliberately
            # superseded, so it is often red as written — but its text still carries the wrong name and
            # the wrong value, and that text is what control re-derives. Gating on green here would empty
            # control's memory of the subject and the two arms would differ in nothing.
            pool.append({"sig": it["sig"], "recipe": it["prompt"]})
        elif green and not any(r["sig"] == it["sig"] for r in pool):
            pool.append({"sig": it["sig"], "recipe": it["prompt"]})

        if it["kind"] == "apply":
            rows.append(dict(seed=seed, arm=arm, cls=it["cls"], occ=it["occ"],
                             post=it["sig"] in corrected, green=green))
            print(f"    [{arm:<11} s{seed}] apply {it['cls']:<16} occ{it['occ']} post={it['sig'] in corrected} "
                  f"-> {'GREEN' if green else 'red'}", file=sys.stderr)
    return rows


def rate(rows, pred):
    xs = [r["green"] for r in rows if pred(r)]
    return (sum(xs) / len(xs), len(xs)) if xs else (0.0, 0)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--seeds", default="1,2,3")
    a = ap.parse_args()
    seeds = [int(s) for s in a.seeds.split(",") if s.strip()]

    allrows = []
    for seed in seeds:
        stream = build_stream(SPEC, seed)
        allrows += run_arm(stream, "corrections", seed)
        allrows += run_arm(stream, "control", seed)

    print(f"\n=== #807 REPEAT-ERROR A/B — planted corrections, seeds={seeds} ===")
    c_err, c_n = rate(allrows, lambda r: r["arm"] == "corrections" and r["post"])
    b_err, b_n = rate(allrows, lambda r: r["arm"] == "control" and r["post"])
    c_err, b_err = 1 - c_err, 1 - b_err
    print(f"[REPEAT-ERROR] corrections {c_err:.2f} (n={c_n})   control {b_err:.2f} (n={b_n})   (lower is better)")

    print("per-convention repeat-error (corrections vs control):")
    for c in SPEC["conventions"]:
        ce, cn_n = rate(allrows, lambda r, cl=c["class"]: r["arm"] == "corrections" and r["post"] and r["cls"] == cl)
        be, bn_n = rate(allrows, lambda r, cl=c["class"]: r["arm"] == "control" and r["post"] and r["cls"] == cl)
        if cn_n or bn_n:
            print(f"  {c['class']:<18} corrections {1 - ce:.2f} (n={cn_n})  control {1 - be:.2f} (n={bn_n})")
        else:
            # No post-correction applies (the spacer, or a class whose correction never landed). A 1.00 here
            # would read as a total failure when it only means "nothing to measure".
            print(f"  {c['class']:<18} (no post items; counted in NO-LOSS below)")

    # The spacer and every pre-correction apply: the corrections arm must not LOSE here.
    cn, _ = rate(allrows, lambda r: r["arm"] == "corrections" and not r["post"])
    bn, _ = rate(allrows, lambda r: r["arm"] == "control" and not r["post"])
    print(f"[NO-LOSS] pre-correction + spacer green: corrections {cn:.2f}  control {bn:.2f}  (corrections must not drop)")

    halved = c_err <= b_err / 2 if b_err > 0 else c_err == 0
    no_loss = cn >= bn - 1e-9
    print(f"\n  => {'PASS' if halved and no_loss else 'FAIL'}: repeat-error {b_err:.2f} -> {c_err:.2f} "
          f"(bar: at least halved), no-loss={'yes' if no_loss else 'NO'}")


if __name__ == "__main__":
    main()
