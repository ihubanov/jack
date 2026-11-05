# #456 `JACK_SAGE_REPLACES` A/B — results

Pre-registered design: GitLab issue #456 notes 24937 (metric, probes, G1–G4, KEEP/KILL/
INCONCLUSIVE) and 25956 (recall-merge addendum). Harness and scorer: `run_ab.py` in this
directory (`run --arm A|B --run N`; `score`; `rescore`; `self-test`).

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

## Verdict: INCONCLUSIVE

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
