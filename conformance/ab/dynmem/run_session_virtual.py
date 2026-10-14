#!/usr/bin/env python3
"""Phase-1 A/B: request-time context VIRTUALIZATION vs full growing history, at the SESSION level.

The "never /compact" bet: instead of sending the whole growing transcript each turn, send system + a recent TAIL
verbatim + a small set of dynamically-recalled OLDER slices. Does that hold quality as the session grows, at a
fraction of the tokens? This simulates a long session as a session-level needle-in-a-growing-haystack and measures
it with REAL model calls + REAL sandbox-verified greens — BEFORE any change to the live query.ts pipeline.

Session model (per cell): turn 0 plants a project convention (the needle); M filler turns (unrelated chatter) pile
on top; the current turn is a VERIFIABLE apply task whose solution REQUIRES that convention (the convention is
withheld from the task prompt — only the history/recall carries it). Arms:

  baseline : apply task alone, no history.                  (FLOOR — convention unguessable => ~0)
  full     : history = ALL turns (convention + M fillers) + tail.   (today's behavior; tokens grow with M)
  virtual  : history = recent TAIL verbatim + top-k SHARPSHOOTER-recalled older slices (cosine -> hybrid RRF ->
             Hunch relevance). The convention turn is OLDER than the tail, so virtual must RECALL it.

Headline: apply-green (full vs virtual vs baseline) and tokens/request, swept over session length M. The win is
virtual holding full's green while tokens stay flat as M grows (full's tokens blow up / would hit /compact).
Honest: this is a modeled session on executable convention tasks; it measures whether recall-reconstruction keeps
the needle, not full agent coherence. Reuses run_ab, run_loop_verified, hybrid_recall, hunch_select, tasks_exec.

Usage: run_session_virtual.py [--seeds 1,2,3] [--session-len 20,100,400] [--tail 6] [--cand-n 20] [--k 5]
                              [--hunch-threshold 0.5] [--trace ...]
"""
import argparse, json, os, random, sys, time
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.join(HERE, "phase3"))
import run_ab as H
import run_loop_verified as V
import hybrid_recall as HR
import hunch_select as HS
from tasks_exec import SPEC

APPROX_TOK = 4


def make_fillers(n, seed=0):
    """N short, unrelated 'conversation turns' — the growing haystack the needle hides under."""
    verbs = ["refactored", "profiled", "renamed", "documented", "benchmarked", "linted", "mocked", "bisected",
             "vendored", "pinned", "cached", "parallelized", "deprecated", "backported", "instrumented", "tuned"]
    nouns = ["the logger", "the CI runner", "the build cache", "the test fixtures", "the config loader",
             "the retry policy", "the metrics exporter", "the auth middleware", "the docs site", "the migration",
             "the feature flags", "the rate limiter", "the websocket client", "the cron jobs", "the image pipeline"]
    rng = random.Random(seed)
    out = []
    for i in range(n):
        out.append(f"Earlier we {verbs[i % len(verbs)]} {nouns[(i * 5 + 2) % len(nouns)]} "
                   f"(ticket #{1000 + i}); it is unrelated to the current task.")
    return out


def render(turns):
    return "\n".join(f"[turn {i}] {t}" for i, t in enumerate(turns))


def act_with_context(apply_prompt, context_block):
    tail = ("\n\nOutput the COMPLETE Python module in one ```python block, defining every helper the project "
            "convention names.")
    if context_block:
        user = f"CONVERSATION SO FAR:\n{context_block}\n\nCURRENT TASK:\n{apply_prompt}{tail}"
    else:
        user = f"{apply_prompt}{tail}"
    out = V.H.chat([{"role": "system", "content": V.SYS}, {"role": "user", "content": user}], max_tokens=900)
    return V.extract_code(out)


def _recall(apply_prompt, pool_texts, cand_n, k, hunch_threshold, model, base_url):
    """SHARPSHOOTER recall over a pool: cosine prefilter -> hybrid RRF -> Hunch relevance select. Returns kept texts."""
    if not pool_texts:
        return []
    qv = H.embed([apply_prompt])[0]
    pv = H.embed(pool_texts)
    cos = [H.cosine(qv, v) for v in pv]
    order = HR.rrf_order(cos, HR.bm25_scores(apply_prompt, HR.build_index(pool_texts)))
    cand = [pool_texts[i] for i in order[:cand_n]]
    keep_local, _pyes = HS.select(apply_prompt, cand, model=model, base_url=base_url, k=k, threshold=hunch_threshold)
    return [cand[i] for i in keep_local]


def _recall_topk(apply_prompt, pool_texts, k):
    """Shipped request-virtualization recall (vectorStore.search / recallForRequest): cosine UNION BM25 fused by RRF,
    top-k, NO Hunch filter. Returns the top-k texts in fused order. This is what the LIVE loop draws each tier from."""
    if not pool_texts or k <= 0:
        return []
    qv = H.embed([apply_prompt])[0]
    pv = H.embed(pool_texts)
    cos = [H.cosine(qv, v) for v in pv]
    order = HR.rrf_order(cos, HR.bm25_scores(apply_prompt, HR.build_index(pool_texts)))
    return [pool_texts[i] for i in order[:k]]


def _combine(decisions, transcript, cap):
    """requestVirtualize.combineRecall: decisions FIRST, then transcript, dedup (by text here; by id in TS), cap."""
    seen, out = set(), []
    for t in list(decisions) + list(transcript):
        if t in seen:
            continue
        seen.add(t)
        out.append(t)
        if len(out) >= cap:
            break
    return out


def run_cell(conv, decisions, fillers, tail_n, cand_n, k, hunch_threshold, model, base_url,
             dec_k=4, tx_k=6, cap=8):
    """One session: convention at turn 0, then fillers; recent tail = last tail_n turns; apply task = current turn.
    `decisions` = the small FIRST-CLASS decisions tier (every convention as its own promoted memory)."""
    conv_turn = f"Project decision (established early): {conv['recipe']}"
    session = [conv_turn] + list(fillers)              # turn 0 = the needle; rest = haystack
    tail_turns = session[-tail_n:] if tail_n > 0 else []
    older_turns = session[: len(session) - len(tail_turns)]   # includes the convention (turn 0)
    apply = {"prompt": conv["applies"][0]["prompt"], "test": conv["applies"][0]["test"]}

    rows = {}
    # baseline: no history
    code = act_with_context(apply["prompt"], "")
    rows["baseline"] = dict(green=V.verify(code, apply["test"]), tok=0)

    # full: entire transcript
    full_ctx = render(session)
    code = act_with_context(apply["prompt"], full_ctx)
    rows["full"] = dict(green=V.verify(code, apply["test"]), tok=len(full_ctx) // APPROX_TOK)

    # virtual: recent tail verbatim + recalled slices from the UNDIFFERENTIATED older history (needle = 1-of-many)
    recalled = _recall(apply["prompt"], older_turns, cand_n, k, hunch_threshold, model, base_url)
    virt_ctx = render(recalled + tail_turns)
    code = act_with_context(apply["prompt"], virt_ctx)
    rows["virtual"] = dict(green=V.verify(code, apply["test"]), tok=len(virt_ctx) // APPROX_TOK,
                           needle_recalled=any(r == conv_turn for r in recalled))

    # salient: the decisions tier is FIRST-CLASS and small — recall over it (1-of-few), + tail. Chatter stays virtual.
    rec_dec = _recall(apply["prompt"], decisions, min(cand_n, len(decisions)), k, hunch_threshold, model, base_url)
    sal_ctx = render(rec_dec + tail_turns)
    code = act_with_context(apply["prompt"], sal_ctx)
    rows["salient"] = dict(green=V.verify(code, apply["test"]), tok=len(sal_ctx) // APPROX_TOK,
                           needle_recalled=any(r == conv_turn for r in rec_dec))

    # twotier: the SHIPPED recallForRequest — tier B decisions (top dec_k) UNION tier A transcript (top tx_k),
    # combined decisions-first/dedup/cap, + tail. Hybrid RRF, NO Hunch filter (matches vectorStore.search). This is
    # the exact reconstruction the live query.ts loop sends when BEAST_SAGE_SHARPSHOOTER is on.
    tt_dec = _recall_topk(apply["prompt"], decisions, dec_k)
    tt_tx = _recall_topk(apply["prompt"], older_turns, tx_k)
    tt_combined = _combine(tt_dec, tt_tx, cap)
    tt_ctx = render(tt_combined + tail_turns)
    code = act_with_context(apply["prompt"], tt_ctx)
    rows["twotier"] = dict(green=V.verify(code, apply["test"]), tok=len(tt_ctx) // APPROX_TOK,
                           needle_recalled=any(r == conv_turn for r in tt_combined))
    return rows


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--seeds", default="1,2,3")
    ap.add_argument("--session-len", default="20,100,400", help="comma list of filler-turn counts (session growth)")
    ap.add_argument("--tail", type=int, default=6, help="recent turns kept verbatim in the virtual arm")
    ap.add_argument("--cand-n", type=int, default=20)
    ap.add_argument("--k", type=int, default=5)
    ap.add_argument("--hunch-threshold", type=float, default=0.5)
    ap.add_argument("--dec-k", type=int, default=4, help="shipped recallForRequest decisionsK")
    ap.add_argument("--tx-k", type=int, default=6, help="shipped recallForRequest transcriptK")
    ap.add_argument("--cap", type=int, default=8, help="shipped recallForRequest combine cap")
    ap.add_argument("--trace", default=os.path.join(HERE, "ctxmem_results", "session_virtual_trace.jsonl"))
    a = ap.parse_args()
    seeds = [int(s) for s in a.seeds.split(",") if s.strip()]
    lens = [int(n) for n in a.session_len.split(",") if n.strip()]
    model = V.H.CHAT_MODEL
    base_url = V.H.CHAT_URL.split("/v1/")[0]

    cap = V.sandbox.run_tests("x=1\n", "from solution import x\ndef test_x():\n    assert x==1\n")
    if not cap.get("total"):
        print("WARNING sandbox self-check:", cap, file=sys.stderr)

    t0 = time.time()
    rows = []
    os.makedirs(os.path.dirname(a.trace), exist_ok=True)
    with open(a.trace, "w") as tf:
        decisions = [f"Project decision (established early): {c['recipe']}" for c in SPEC["conventions"]]
        for M in lens:
            fillers = make_fillers(M, seed=0)
            for seed in seeds:
                rng = random.Random(seed)
                for conv in SPEC["conventions"]:
                    fshuf = list(fillers); rng.shuffle(fshuf)
                    cell = run_cell(conv, decisions, fshuf, a.tail, a.cand_n, a.k, a.hunch_threshold, model, base_url,
                                    dec_k=a.dec_k, tx_k=a.tx_k, cap=a.cap)
                    row = dict(session_len=M, seed=seed, cls=conv["class"],
                               base=cell["baseline"]["green"], full=cell["full"]["green"],
                               virtual=cell["virtual"]["green"], salient=cell["salient"]["green"],
                               twotier=cell["twotier"]["green"],
                               full_tok=cell["full"]["tok"], virtual_tok=cell["virtual"]["tok"],
                               salient_tok=cell["salient"]["tok"], twotier_tok=cell["twotier"]["tok"],
                               needle=cell["virtual"].get("needle_recalled"),
                               sal_needle=cell["salient"].get("needle_recalled"),
                               tt_needle=cell["twotier"].get("needle_recalled"))
                    rows.append(row); tf.write(json.dumps(row) + "\n"); tf.flush()
                    print(f"    [M{M:>4} s{seed} {conv['class']:<10}] base={'G' if row['base'] else 'r'} "
                          f"full={'G' if row['full'] else 'r'}({row['full_tok']}t) "
                          f"virt={'G' if row['virtual'] else 'r'}({row['virtual_tok']}t,n={row['needle']}) "
                          f"salient={'G' if row['salient'] else 'r'}({row['salient_tok']}t,n={row['sal_needle']}) "
                          f"TWOTIER={'G' if row['twotier'] else 'r'}({row['twotier_tok']}t,n={row['tt_needle']})",
                          file=sys.stderr)
    report(rows, lens, seeds, a)
    print(f"\n[done in {time.time()-t0:.0f}s; trace -> {a.trace}]")


def _rate(rows, key, pred=lambda r: True):
    xs = [r[key] for r in rows if pred(r)]
    return (sum(xs) / len(xs), len(xs)) if xs else (0.0, 0)


def report(rows, lens, seeds, a):
    print("\n============ SESSION CONTEXT VIRTUALIZATION — full history vs tail+recall (real verified) ============")
    print(f"seeds={seeds}  tail={a.tail}  cand_n={a.cand_n}  k={a.k}  p_yes>={a.hunch_threshold}  model={V.H.CHAT_MODEL}")
    print("\nsession_len |           APPLY green (verified)            | needle recalled |      mean tokens/request")
    print("  (fillers) | baseline  full  virtual  salient  TWOTIER  | virt sal twot   |  full  virtual salient twotier")
    print("------------+---------------------------------------------+-----------------+-------------------------------")
    for M in lens:
        sel = lambda r, m=M: r["session_len"] == m
        b = _rate(rows, "base", sel); f = _rate(rows, "full", sel)
        v = _rate(rows, "virtual", sel); s = _rate(rows, "salient", sel); tt = _rate(rows, "twotier", sel)
        ft = _rate(rows, "full_tok", sel)[0]; vt = _rate(rows, "virtual_tok", sel)[0]
        st = _rate(rows, "salient_tok", sel)[0]; ttt = _rate(rows, "twotier_tok", sel)[0]
        vn = _rate([r for r in rows if sel(r)], "needle")[0]; sn = _rate([r for r in rows if sel(r)], "sal_needle")[0]
        ttn = _rate([r for r in rows if sel(r)], "tt_needle")[0]
        print(f"{M:>11} |  {b[0]:.2f}     {f[0]:.2f}   {v[0]:.2f}     {s[0]:.2f}    {tt[0]:.2f}   "
              f"| {vn:.0%} {sn:.0%} {ttn:.0%}  | {ft:>5.0f}  {vt:>6.0f}  {st:>6.0f}  {ttt:>6.0f}")
    hi = lens[-1]
    selhi = lambda r: r["session_len"] == hi
    fhi = _rate(rows, "full", selhi)[0]; vhi = _rate(rows, "virtual", selhi)[0]; shi = _rate(rows, "salient", selhi)[0]
    tthi = _rate(rows, "twotier", selhi)[0]
    tttok = _rate(rows, "twotier_tok", selhi)[0]; fthi = _rate(rows, "full_tok", selhi)[0]
    print(f"\n  => at session_len {hi}: full={fhi:.2f}  virtual={vhi:.2f}  salient={shi:.2f}  "
          f"TWOTIER(shipped)={tthi:.2f}  (twotier tok {tttok:.0f} vs full {fthi:.0f}, {fthi/max(tttok,1):.0f}x cheaper).\n"
          f"     TWOTIER is the EXACT reconstruction the live query.ts loop sends: decisions(top {a.dec_k}) UNION "
          f"transcript(top {a.tx_k}), combined decisions-first/dedup/cap {a.cap}, + {a.tail}-turn tail; hybrid RRF, no "
          f"Hunch. If TWOTIER ~= full at a fraction of the tokens and holds flat as session_len grows, the "
          f"'never /compact' bet is confirmed on the shipped policy. Honest: modeled session on verifiable tasks; "
          f"measures needle-retention + apply-green, not full agent coherence.")


if __name__ == "__main__":
    main()
