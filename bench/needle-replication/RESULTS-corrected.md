# Corrected analysis (deviation from the frozen protocol)

A labelled correction to `RESULTS.md`. The frozen files — `PROTOCOL.md`, `analyze_needle.py`,
`FREEZE.json`, `RESULTS.md`, `results/rows.jsonl` — are untouched; this is a second, separately
named analysis over the same `results/rows.jsonl` and nothing in it supersedes the freeze record.
Produced by `analyze_needle_corrected.py` (same inputs, same 20,000-resample paired cluster
bootstrap, same seed 20261209).

## The bug

`analyze_needle.py` line 28 keys each cluster by `(task, seed)` only:

```python
clusters.setdefault((r["task"], r["seed"]), {})[r["arm"]] = r
```

A cell's identity is task x seed x **length** x arm, so within an arm each length's row overwrites
the one before it. The rows are written 20 -> 2400, so only the 2400-turn rows survive into the
"pooled" figure. The primary in `RESULTS.md` (`full` 0.917, `jack` 0.917, CI +-0.125, 24 cells) is
therefore a **2400-turn** rate reported as a pooled rate, and it discards 192 of the 240 cells.

The corrected script gives a cluster all five lengths and both arms, so every cell is pooled and
each resample carries the whole cell set.

## Corrected primary

Re-derived here and reproduced independently by the paper's analysis session on the same
`rows.jsonl` (sha256 `b150de45…`):

```
clusters=24 full=0.983 jack=0.975 diff=-0.008 95% CI [-0.033, +0.017]
raw: full 118/120, jack 117/120
VERDICT: valid
```

Validity gate passes (`full` >= 0.75), so the tasks were solvable. The pooled difference is
-0.008 and the CI spans zero: at the majority of lengths the arms are identical by construction
(nothing folds yet), and the whole of the difference sits in the two long lengths.

## Correction to the failure description

`RESULTS.md` says one of the five failures is seed 2. All five are **seed 1**:

| arm | task | length | seed |
|---|---|---|---|
| jack | 5 | 1200 | 1 |
| jack | 2 | 2400 | 1 |
| full | 3 | 2400 | 1 |
| jack | 3 | 2400 | 1 |
| full | 4 | 2400 | 1 |

They remain ordinary wrong or truncated answers, not infra faults.

## Size: use medians, not the ratio of means

A cell's `req_tokens` is **not one request**. In 69 of 240 cells (44 `full`, 25 `jack`) it is
about 2x the minimum for that cell's own length and task — including 20-turn cells, where the two
arms are identical by construction and cannot differ in real history size; 10 of those 48 cells
differ from their pair, up to 2.2x the minimum. The result frame's usage sums several model calls
inside the apply turn.

So the ratio of means in `RESULTS.md` (held_out 0.880, original 0.639) is confounded by call
count, and the reading drawn from it — "jack outgrew `full` because recall injection attached
history the fold then kept" — is **not supported** by these rows.

Robust size figures are the per-length medians:

| length | full median tok | jack median tok | jack/full |
|---|---|---|---|
| 20 | 25367 | 25178 | 0.99 |
| 100 | 26935 | 26745 | 0.99 |
| 400 | 33616 | 33522 | 1.00 |
| 1200 | 51184 | 39284 | 0.77 |
| 2400 | 77250 | 39396 | 0.51 |

The shape is what the design predicts: flat and equal at the three short lengths where nothing
has reached the fold trigger, then a median near half at 2400 turns while `full` keeps scaling.

Per-call usage cannot be recovered from these rows — the per-cell homes and transcripts were not
kept, only the cell cwds.

## Unrecorded: the delivery tier

`needle_in_request` is `null` on every jack cell, so this run cannot say whether a passing needle
arrived via the tail, transcript recall or SAGE. It records that recall exists, not which tier it
was.

## Follow-ups for a future run

- Record the per-call usage and the model-call count per cell, so size is a request figure again.
- Record the tier that delivered the needle.
- Fix the clustering in the frozen script (as a new freeze, not an edit to the v3 one).
