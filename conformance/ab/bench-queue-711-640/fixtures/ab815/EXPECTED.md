# Expected readings for the ab815 fixtures

One row per case, per arm. The runner (`run.sh`) greps the real `analysis.py` report and fails if
any value here moves. Every number says whether it is **COUNTED** into an arm mean or **EXCLUDED**
from it, so a changed exclusion shows up as a changed mean rather than a silent pass.

Trial dirs are `<task>__1/`; each task name ends `_a` so no name is a prefix of another. The two
arms hold the same task list, so every case is exercised in BOTH arms and the pair has no
one-sided task. `--seed 815 --bootstrap 2000` throughout; the interval is a function of the seed
alone.

## The cases

Columns: `pass` is the primary metric's per-task value (`1.000` / `0.000` / `unreported`), `ctrf`
is the secondary fraction (`passed/total` tests, or `unreported`), `reason` is the validity reason
(`-` when the trial is valid), `flag` is the load-window flag, and `use` is COUNTED or EXCLUDED
**for each metric that the trial reports**.

### armR (reference)

| task | pass | ctrf | reason | flag | use |
| --- | --- | --- | --- | --- | --- |
| allpassed_a | 1.000 | 1.000 (2/2) | - | no | COUNTED to both |
| badvalid_a | unreported | unreported | reward_valid_false | no | EXCLUDED from both |
| deadjudge_a | unreported | unreported | judge_unavailable | no | EXCLUDED from both |
| down_a | 1.000 | 1.000 (1/1) | - | no | COUNTED to both |
| fail_a | 0.000 | 0.000 (0/1) | - | no | COUNTED to both |
| listed_a | unreported | unreported | listed_invalid | no | EXCLUDED from both |
| mixed_a | 1.000 | 0.500 (1/2) | - | no | COUNTED to both |
| noctrf_a | 1.000 | unreported | - | no | COUNTED to pass; EXCLUDED from ctrf |
| nojudge_a | 1.000 | 1.000 (1/1) | - | no | COUNTED to both (judge OFF is a configuration) |
| nosink_a | 1.000 | 1.000 (1/1) | - | no | COUNTED to both (no sink is not a fault) |
| noreward_a | unreported | unreported | no_reward | no | EXCLUDED from both |
| outside_a | 1.000 | 1.000 (1/1) | - | no | COUNTED to both |
| pass_a | 1.000 | 1.000 (1/1) | - | no | COUNTED to both |
| up2_a | 0.000 | unreported | - | no | COUNTED to pass; EXCLUDED from ctrf |
| up_a | 0.000 | 0.000 (0/1) | - | no | COUNTED to both |
| windowed_a | 1.000 | 1.000 (1/1) | - | **yes** | COUNTED to both (a flag never invalidates) |
| zerotests_a | 1.000 | unreported (0 tests) | - | no | COUNTED to pass; EXCLUDED from ctrf |
| zeroverdict_a | unreported | unreported | judge_unavailable | no | EXCLUDED from both |

### armJ (treatment)

| task | pass | ctrf | reason | flag | use |
| --- | --- | --- | --- | --- | --- |
| allpassed_a | 1.000 | 1.000 (3/3) | - | no | COUNTED to both |
| badvalid_a | unreported | unreported | reward_valid_false | no | EXCLUDED from both |
| deadjudge_a | unreported | unreported | judge_unavailable | no | EXCLUDED from both |
| down_a | 0.000 | 0.000 (0/1) | - | no | COUNTED to both |
| fail_a | 0.000 | 0.000 (0/1) | - | no | COUNTED to both |
| listed_a | unreported | unreported | listed_invalid | no | EXCLUDED from both |
| mixed_a | 1.000 | 0.333 (1/3) | - | no | COUNTED to both |
| noctrf_a | 1.000 | unreported | - | no | COUNTED to pass; EXCLUDED from ctrf |
| nojudge_a | 1.000 | 1.000 (1/1) | - | no | COUNTED to both (judge OFF is a configuration) |
| nosink_a | 1.000 | 1.000 (1/1) | - | no | COUNTED to both (no sink is not a fault) |
| noreward_a | unreported | unreported | no_reward | no | EXCLUDED from both |
| outside_a | 1.000 | 1.000 (1/1) | - | no | COUNTED to both |
| pass_a | 1.000 | 1.000 (1/1) | - | no | COUNTED to both |
| up2_a | 1.000 | 1.000 (1/1) | - | no | COUNTED to both |
| up_a | 1.000 | 1.000 (1/1) | - | no | COUNTED to both |
| windowed_a | 1.000 | 1.000 (1/1) | - | **yes** | COUNTED to both (a flag never invalidates) |
| zerotests_a | 1.000 | unreported (0 tests) | - | no | COUNTED to pass; EXCLUDED from ctrf |
| zeroverdict_a | unreported | unreported | judge_unavailable | no | EXCLUDED from both |

## Arm-level means, derived by hand

Each arm has 18 cases and 5 invalid trials, leaving **13 valid**. The invalid five are the SAME
on both sides (`badvalid_a`, `deadjudge_a`, `listed_a`, `noreward_a`, `zeroverdict_a`) — a pair
drops a task if a side is invalid, so neither can gain by its opponent's exclusions.

`nojudge_a` and `nosink_a` are the two cases #815 is about, and both are VALID in both arms: a
judge left OFF writes no judge line and is a configuration, and a trial with no sink cannot be
judged on the rule at all. Only `deadjudge_a`/`zeroverdict_a` — a judge that was configured and
never answered — are invalid.

**Pass rate (primary).** A pass is 1.0, a fail 0.0, over the 13 valid trials.

- R passes on `allpassed, down, mixed, noctrf, nojudge, nosink, outside, pass, windowed,
  zerotests` = **10**. `sum = 10`, mean `10 / 13 = 0.769`.
- J passes on the same ten PLUS `up`, `up2`, and NOT `down` = **11**. `sum = 11`,
  mean `11 / 13 = 0.846`.

**Test fraction (secondary).** Mean over the valid trials that WROTE a ctrf — 10 in R, 11 in J —
never over all 13, so `ctrf_tasks` is printed beside it.

- R reports 10 fractions: `1.0, 1.0, 0.0, 0.5, 1.0, 1.0, 1.0, 1.0, 0.0, 1.0`; `sum = 7.5`,
  mean `7.5 / 10 = 0.750`. The three with no usable ctrf (`noctrf`, `up2`, `zerotests`) are out.
- J reports 11: `1.0, 0.0, 0.0, 0.333, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0`; `sum = 8.333`,
  mean `8.333 / 11 = 0.758`. Only the two with no usable ctrf (`noctrf`, `zerotests`) are out;
  `up2` now has a ctrf and is IN.

`ctrf_tasks` is 10 for R, 11 for J, against 13 valid tasks on each side.

## The paired J − R difference, derived by hand

Pairing keeps only tasks measured in BOTH arms, so the five invalid tasks leave, and so does any
task where a side never reported the metric. Both are COUNTED as drops and printed.

**Pass pairs.** 13 tasks survive; only `up` (+1), `up2` (+1) and `down` (−1) differ, the other
ten tie at 0. `sum = +1`, mean `+1 / 13 = +0.0769`. `up2` is paired on pass even with no ctrf,
because its PASS was reported.

**Test pairs.** `up2` leaves for lack of a ctrf, so 10 tasks survive: `allpassed` 0, `down` −1,
`fail` 0, `mixed` `0.333 − 0.500 = −0.167`, `nojudge` 0, `nosink` 0, `outside` 0, `pass` 0,
`up` +1, `windowed` 0. `sum = −0.167`, mean `−0.167 / 10 = −0.0167`. Three tasks (`noctrf`,
`up2`, `zerotests`) are dropped as unreported on a side — `up2` now carries a ctrf only on J.

Intervals at `--seed 815 --bootstrap 2000`, in the shape `run.sh` reads back:

| metric | mean | lo | hi |
| --- | --- | --- | --- |
| pass | +0.077 | -0.154 | +0.308 |
| test | -0.017 | -0.300 | +0.283 |

Both intervals span zero: the fixture set is built to be readable, not to decide a verdict.

## The arm summary, as a table the runner parses

The means above, in the one shape `run.sh` reads back so a corrupted value here goes red. `scored`
is the count each mean is over — the pass mean over valid tasks, the test mean over the strict
subset that reported a ctrf — and the two must differ, or `ctrf_tasks` has been folded in.

| arm | pass | scored | ctrf_tasks | tests | flagged |
| --- | --- | --- | --- | --- | --- |
| R | 0.769 | 13 | 10 | 0.750 | 1 |
| J | 0.846 | 13 | 11 | 0.758 | 1 |

## Counts the report must also show

- R and J each: `invalid trials 5` broken down as `judge_unavailable=2, listed_invalid=1,
  no_reward=1, reward_valid_false=1`.
- R and J each: `load-window flagged (STILL IN the numbers): 1`; `unflaggable: 0`.
- R and J each: `judge deliberately OFF ...: 1` and `judge unjudgeable, no debug sink ...: 1` —
  `nojudge_a` and `nosink_a`, neither of them an invalidity.
