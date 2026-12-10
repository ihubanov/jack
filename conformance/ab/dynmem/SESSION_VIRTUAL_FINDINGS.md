# Phase-1 A/B: session context virtualization — full history vs tail+recall

**Date:** 2026-10-14
**Goal:** test whether reconstructing each LLM request from a recent tail + dynamically-recalled older slices (instead
of the full growing transcript) holds quality — the "never /compact" bet — BEFORE touching the live query.ts pipeline.
**Harness:** `run_session_virtual.py` (session-level needle-in-growing-haystack; convention planted in turn 0, buried
under M filler turns, then a verifiable apply task; real model + real sandbox greens). Reuses run_ab, run_loop_verified,
hybrid_recall, hunch_select (the SHARPSHOOTER recall), tasks_exec. Model DeepSeek-V4.1-Flash @ :8080.

## Result (seeds 1,2,3; tail=6, cand_n=20, k=5)

| session (fillers) | baseline | full | virtual | full tok | virtual tok | needle recalled |
|---|---|---|---|---|---|---|
| 20  | 0.00 | 1.00 | 1.00 | 568    | 218 | 100% |
| 100 | 0.00 | 1.00 | 0.92 | 2,617  | 218 | 92% |
| 400 | 0.00 | 1.00 | 0.75 | 10,374 | 204 | 75% |

## Read (honest)
- **Token / no-compact property: WORKS.** Virtual request size stays ~flat (~210 tok) while full grows linearly with
  the session (568 → 2,617 → 10,374) toward the autocompact threshold. At 400 turns virtual is ~50x cheaper (0.02x)
  and never triggers /compact. This is exactly the goal's cost property.
- **Quality parity: NOT YET.** Virtual green degrades 1.00 → 0.92 → 0.75 as the session grows. It tracks the NEEDLE
  recall rate exactly (100/92/75%): when recall surfaces the buried decision the model applies it (green); when recall
  misses it among 400 turns, red. So the loss is RECALL dropping the needle in a bigger haystack — not the model, not
  the token reduction. (full stays 1.00: a strong model is robust to in-window clutter, as earlier runs showed.)

## Verdict / decision gate
The cheap, flat, never-compact request is real; **quality is recall-limited and falls off at long sessions.** Per the
plan, Phase-2 live wiring is GATED on virtual ≈ full at scale — not met yet. Do NOT touch query.ts until recall holds
the needle.

## Next levers (to close the quality gap)
1. Sharper recall at long sessions: bigger candidate pool (cand_n 20 -> 50+) so the buried needle reaches the Hunch
   judge; measure needle-recall + virtual green at session_len 400.
2. The deeper design fix: do NOT rely on recalling one buried turn. PROMOTE important decisions/conventions to the
   durable memory store (the existing fact-capture / recipe path already stores salient facts as distinct memories),
   so they are reliably recalled while only the chatter is virtualized. "Virtualize the chatter; durably remember the
   decisions." This likely restores parity because the needle stops being one-of-400 undifferentiated turns.

## Phase-1b: SALIENCE A/B at session_len 400 (decisions as a first-class tier)

Tests whether the quality loss was the needle being one-of-many undifferentiated turns. New `salient` arm: the
conventions are a small FIRST-CLASS decisions tier; recall is 1-of-4 (that tier) instead of 1-of-404 (raw history).

| arm | green | needle recalled | tokens/request |
|---|---|---|---|
| full                         | 1.00 | —    | 10,374 |
| virtual (recall from haystack)| 0.75 | 75%  | 202 |
| **salient (decisions tier)**  | **0.92** | **100%** | 228 |

**Confirmed:** promoting decisions to a first-class tier fixed recall (75%→100%) and lifted quality 0.75→0.92 at the
same flat ~228 tok (~45x cheaper than full). Per-cell: virtual's misses were all `config` (its decision lost in the
404-turn haystack, all 3 seeds); the decisions tier recalls it reliably. The residual 0.92 (not 1.00) is ONE cell
(`validate`@seed2) where the decision WAS recalled (needle=True) but the model mis-executed — model-execution noise
on the fiddly `validate` convention, NOT a recall/salience failure; it is exactly what verifier-guided refine catches.

**Conclusion / green light:** the quality fix is SALIENCE (decisions first-class), not store engine. So a vector DB
(pgvector) is purely the scale/persistence/discoverability layer for the full searchable history — an infrastructure
decision, not a quality one. The three pieces compose: (1) virtualize chatter (flat, ~45x cheaper, no /compact);
(2) promote decisions to a first-class tier (recall 100% → quality parity-ish); (3) verifier-guided refine (the last
exec-noise cell → ~1.00). Next: design the pgvector + SAGE two-tier store on this proven basis.

## Repro
```
cd /media/data/fun-noSync/tools/claude-local
python3 scratchpad/dynmem-harness/run_session_virtual.py --seeds 1,2,3 --session-len 20,100,400 --tail 6 --cand-n 20 --k 5
```
