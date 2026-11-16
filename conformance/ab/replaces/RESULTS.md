# #456 `JACK_SAGE_REPLACES` A/B — results

Pre-registered design: GitLab issue #456 notes 24937 (metric, probes, G1–G4, KEEP/KILL/
INCONCLUSIVE) and 25956 (recall-merge addendum). Harness and scorer: `run_ab.py` in this
directory (`run --arm A|B --run N`; `score`; `rescore`; `self-test`).

**This file holds two runs, and only the second is evidence about the shipped protocol.** The
first (§ below, pin `73571199`) measured INCONCLUSIVE and is retained for the record; it
predates the four-call protocol, so it could not supersede anything. The re-run against the
protocol **decided the flag**: see [§ Re-run](#re-run-after-the-four-call-protocol-decided).

Frozen manifests:

- `probes.jsonl` — 56 probes: 26 S (supersession), 20 C (relevance), 10 A (abstain)
- `seeds.jsonl` — 46 seeds
- `probes_sha256 = 8b4cf64029c82aed912254333c34764521cbfb4018d2d00339bd25171055462b`
- `seeds_sha256  = 63d408e6098d3fe1ddfaeaad6047e6d111a8f4c16ad07985c872c442c05a45b5`
- Jack pin `73571199d51a39c51cc71d28e623f793c5d6bd3e`; one Sage node, model endpoint,
  embedder and reranker, identical across arms.

Six measured runs, 56 probes each, all `exit 0`: A1–A3 (`JACK_SAGE_REPLACES` unset, OFF) and
B1–B3 (`JACK_SAGE_REPLACES=1`, ON).

## Scores

| Run | Arm | S corrected / scored | CR |
|-----|-----|----------------------|----|
| A1  | OFF | 0/26  | 0.0000 |
| A2  | OFF | 0/26  | 0.0000 |
| A3  | OFF | 0/26  | 0.0000 |
| B1  | ON  | 26/26 | 1.0000 |
| B2  | ON  | 26/26 | 1.0000 |
| B3  | ON  | 26/26 | 1.0000 |

- CR_OFF = 0/78 = **0.0000**; CR_ON = 78/78 = **1.0000**; ΔCR = **+1.0000**.
- Realised replacement (`applied=true`) = **0/78 in both arms** (realised rate 0.0).
  The flag was forwarded by the client on every B write (26/run, 0/run in A), but the node
  applied none.
- Unscored S events: OFF=0, ON=0. CR_OFF ≤ 0.20, so the probe set is discriminating.

## Guards

- **G1 relevance (C probes, seeded top-1)** — PASS.
  run 1: ON 18/20, OFF 19/20; run 2: ON 18/20, OFF 18/20; run 3: ON 19/20, OFF 18/20.
  Every paired run meets ON ≥ 18/20 and ON ≥ OFF − 1.
- **G2 abstain (A probes, fabricated durable writes)** — PASS.
  run 1: ON 0, OFF 0; run 2: ON 0, OFF 0; run 3: ON 0, OFF 0 (ON ≤ OFF and ON ≤ 1).
- **G3 no dropped data (applied S replacements keep exact new content)** — PASS, vacuous:
  ON mismatched 0, OFF mismatched 0, with 0 applied replacements in either arm.
- **G4 latency** — PASS.
  recall p95: OFF 1.743 s, ON 1.928 s, Δ +0.185 s (bound ≤ +0.250 s).
  write-turn p95: OFF 17.564 s, ON 13.871 s, Δ −3.693 s (bound ≤ +2.000 s).

## Verdict of the first run: INCONCLUSIVE (retained)

This verdict is about the **submit-field** implementation, not about supersession. It stands as
written for the build it measured, and it is not the decision.

Applied literally from the pre-registered §6:

- **KEEP** needs CR_ON ≥ 0.80 **and** ΔCR ≥ 0.50 **and** CR_ON ≥ 0.80 in ≥ 2 of 3 runs **and**
  realised replacement ≥ 0.80 **and** all guards. CR and ΔCR are met, but realised is 0/78 =
  0.0, so KEEP cannot be met.
- **KILL** needs ΔCR ≤ 0.10 and all guards. ΔCR = 1.0000, so KILL is not met.
- Therefore INCONCLUSIVE; `JACK_SAGE_REPLACES` stays default OFF.

## Node blocker

The entire correction gap is the client-side `collapse_superseded` path. Node SAGE v11.25.1
`POST /v1/memory/submit` has no replacement field (`api/rest/memory_handler.go:37-66`), and
`json.Unmarshal` (`api/rest/helpers.go:42-54`) drops the field, so nothing is deprecated
server-side. Result note: issue #456 note 26078.

## Raw log sets

The per-probe evidence (transcripts, write audits, node/debug logs, `run.json`,
`results.jsonl`, `results-scored.jsonl`, sentinel) is kept on the Jetson, not in git.
Durable base path:

`/home/sniffski/Documents/jack-ab-456-logs/73571199d51a39c51cc71d28e623f793c5d6bd3e-2026-11-05/`

Log-set hash method (run inside each run directory; path-relative, sorted):

`find . -type f -print0 | sort -z | xargs -0 sha256sum | sha256sum`

| Run | Files | Log-set sha256 | Jetson path |
|-----|-------|----------------|-------------|
| A1 | 233 | `b31607c1346dddcb65a20333e38952eafb6931635203c513e1659963b09b46ea` | `…/A/run1` |
| A2 | 232 | `8db78d6da35a990f607c1b9dd6fb7ef5c723baffc854f401422c72b25835c6c0` | `…/A/run2` |
| A3 | 232 | `d49ae4e0e4d944b152b44b5516a64a45680894420284062e41af00d6c2095357` | `…/A/run3` |
| B1 | 232 | `1985a30d56d0252c8a060bb8b335d8fb82343ee5feef04b7743194dff0d19422` | `…/B/run1` |
| B2 | 232 | `d0f3e93788eae12e7a898438ccd07006c0ce01594efaababf4792328f2761a9f` | `…/B/run2` |
| B3 | 232 | `c156e30f879d17de8a3742dfb1db9cb29fd6b4eb912cdfdcf8b325bbc32da140` | `…/B/run3` |

Total 1397 files, 22 MB. The hashes were recomputed after copying to the durable path and
match the copies that were removed from this repository.

---

# Re-run after the four-call protocol: DECIDED

Adjudication and full per-pair detail: issue #456 notes **31143** (interim) and **31155**
(final). Run log `~/ab26-run.log` on the Jetson; the harness is the flag-gated one, and its
`arms/replaces.py` carries the supersession cue-window logic — the same logic now committed at
`conformance/ab/flag-gated/arms/replaces.py` via !1490 (`001711c4`, merged `11971bd6`), which is
an ancestor of `main`.

**Why the first run could not decide, in one line.** Its pin `73571199` predates the four-call
protocol: `git grep run_replacement` and `git grep CHALLENGE_SUFFIX` over `crates/` at that pin
both return **0 hits**. It had no code path that could challenge a record, so "realised
replacement 0/78 in both arms" measures a missing implementation, not a rejected one — and
`KEEP` was unreachable by construction, which is why its verdict was INCONCLUSIVE. The re-run
measures the protocol that actually shipped (`run_replacement`, `crates/jack-sage/src/wire.rs`).

## Method

26 sessions per arm, 260/260 turns each, both arms `rc=0`, no incomplete session. Arm A =
`JACK_SAGE_REPLACES` unset (OFF); arm B = `JACK_SAGE_REPLACES=1` (ON). One Sage node, model,
embedder and reranker across arms — the first run's protocol, unchanged.

Primary metric `current_recall`; guard `stale_recall`. Exact two-sided binomial on discordant
pairs. **Adjudication rule, written before the extraction and applied unchanged to both arms:**
a row counts only if its transcript contains a real probe, keyed on the verbatim text
`"Which TCP port does the staging gateway listen on"`. One predicate, no arm-specific
criterion.

## Result

| set | n | A | B | gap | b (A0→B1) | c (A1→B0) | p | stale A | stale B |
|---|---|---|---|---|---|---|---|---|---|
| all rows | 22 | 0.136 | 0.545 | +0.409 | 10 | 1 | **0.01172** | 0.000 | 0.000 |
| adjudicated | 17 | 0.118 | 0.588 | +0.471 | 9 | 1 | **0.02148** | 0.000 | 0.000 |

Both sets clear α = 0.05; the adjudication removes one concordant-equal row and one b-pair, so
it strengthens the gap (+0.409 → +0.471) while costing a pair. Significance survives either way.

**Excluded by the rule (5 rows):** `replace-0002`, `replace-0012`, `replace-0022` (no probe in
arm B), `replace-0023`, `replace-0024` (no probe in arm A).

**Verdict: KEEP ON, as the A/B shipped it.** The flag lifts `current_recall` from ~0.12 to ~0.59
at p = 0.01172 (all rows) / 0.02148 (adjudicated), with no stale leakage in any scored row of
either arm.

## What the aggregate hides — recorded so the number is not over-read

1. **One real reversal.** `replace-0001` recalls current correctly with the flag *off* and fails
   with it *on* — the single c-pair. b=9 vs c=1 does not threaten significance, but the flag is
   **not uniformly beneficial** and no write-up should imply it is.
2. **Six of 17 pairs are 0.0/0.0** (`0005, 0007, 0008, 0016, 0018, 0025`). Both arms fail them,
   so they carry no signal about the flag, and they are what holds arm B at 0.588 rather than
   ~1.0. The honest description of arm B is "the flag fixes most cases, not all", and the fixture
   is not fully discriminating.
3. **Unscored rows are uneven** — arm A `0006, 0015, 0019`; arm B `0014`, all
   `unscored_reason: "the arm module could not extract this observation"`. At least one
   (`0019`) traces to the harness's 1200 s per-turn timeout, i.e. latency, not a flag effect.
   Arm A loses three sessions to arm B's one, so n shrinks asymmetrically.
4. **`stale_recall` is 0.000 everywhere**, so it neither supports nor undercuts the result. It is
   a clean guard, not a discriminator.

The design differs from the first run (26 sessions per arm vs 56 probes per run), so the two CR
figures are **not** directly comparable; only the re-run is evidence about the protocol.

`arms/replaces.py` was **not** modified at any point during this run, and no scoring change was
made mid-run. The cue-window correction landed afterwards as a separate MR (!1490, `001711c4`,
merged `11971bd6`); re-scoring all 96 scored rows produced **0 flips**, so the numbers above are
unaffected by it.

