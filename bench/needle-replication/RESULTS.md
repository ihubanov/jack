# Needle replication — results (#901)

Run against freeze v3 (`FREEZE.json` `765d566f22182901b271e486cbf0a1a82e2c71e56a28c4ff6bbe060671d86790`). 240 cells, all clean: no missing token counts, no non-zero exits, no driver errors. Produced by the frozen `analyze_needle.py`; nothing in it was edited after the freeze.

Raw rows: `results/rows.jsonl`.

## Primary

`full` 0.917, `jack` 0.917, diff +0.000, 95% CI [-0.125, +0.125] over 24 task x seed clusters. Validity gate passes (`full` >= 0.75). Raw counts full 118/120, jack 117/120.

## Request-size ratio at 2400 turns (ratio of means, per task group, as defined in the v3 freeze note)

| group | full mean tok | jack mean tok | ratio |
|---|---|---|---|
| held_out | 77022 | 67785 | 0.880 |
| original | 96859 | 61906 | 0.639 |

At 400 turns on the same definition: held_out 1.002, original 0.938 — no difference, because nothing has reached the fold trigger yet.

## Pass by arm and length

| length | full | jack |
|---|---|---|
| 20 | 24/24 | 24/24 |
| 100 | 24/24 | 24/24 |
| 400 | 24/24 | 24/24 |
| 1200 | 24/24 | 23/24 |
| 2400 | 22/24 | 22/24 |

Mean request tokens: full 52186, jack 44600.

## Per-task median request-size ratio at 2400 turns (descriptive, unlabeled)

- task 0: 0.51
- task 1: 0.50
- task 2: 0.50
- task 3: 0.51
- task 4: 1.00
- task 5: 1.53
- task 6: 0.50
- task 7: 0.50

Five of eight tasks settle at ~0.50: the fold halves the history and holds. One sits at 1.00. Two go *above* full — on those, recall attaches history that the fold then keeps, so the request outgrows the no-fold control (25 of 240 cells, ratios ~1.5-2.0).

## Failures

Five, all on seed 1 except one at 2400 seed 2, and all ordinary wrong or truncated answers (181-574 chars), not infra faults; the failed check is the pytest import.

