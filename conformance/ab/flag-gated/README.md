# Flag-gated A/B harness

One reusable instrument for every Jack feature that ships **default OFF** behind a flag and must
win an A/B before it is on for anyone.

The first two arms are `#549` (`JACK_DYN_MEM_SUFFICIENCY_GATE`) and `#456`
(`JACK_SAGE_REPLACES`).

Governing rule: **code counts, the model only judges.** The harness measures; it never infers,
estimates, or fills in a number. Three rules follow, and each is a hard failure rather than a
warning:

1. **Exactly one environment variable differs between arms.** Two differences measure nothing.
   Enforced by `build_arm_envs` + `assert_single_variable`, and re-verified from disk by
   `score` before it reports anything.
2. **An observation that could not be taken is `scored: false` with a reason — never a `0`.**
3. **An arm whose flag did not demonstrably take effect is "not activated"**, which `score`
   reports as `INCONCLUSIVE` and exits 3 — never as a measured zero.

Rule 3 exists because this repository already contains a run that read 0/78 on a flag the node
never applied (`conformance/ab/replaces/RESULTS.md`). A clean zero from an unactivated arm is
the most expensive mistake this instrument could help make, so it is refused by construction.

## What an arm is, and why CI cannot run one

An **arm** is one replay of one fixture against one built `jack` binary. Running it needs:

- a built `jack` binary (the harness never builds; it hashes the binary and requires both arms
  to use the same one);
- a live SAGE node, a model endpoint, and an embedder;
- for `#549`, additionally a reachable judge — an unarmed judge makes that gate a silent no-op,
  which would measure nothing while looking like a result.

None of these exist in CI, so **an arm runs on the Jetson and never in CI**. The CI gate
validates the instrument only, and its closing line says so: `NO ARM WAS RUN — this is not an
A/B result.`

## Files

| file | role |
|---|---|
| `run_ab.py` | the harness: `verify-fixture`, `run`, `score`, `self-test` |
| `gate.sh` | the CI gate — determinism, fixture integrity, a negative control, publish exclusion |
| `fixtures/` | the fixture corpus; ships one arm-neutral `example.jsonl` so the gate is never vacuous |
| `arms/<issue>/` | one directory per arm: its design, its fixtures, its extractor |

## The fixture schema

JSONL, **one session per line**, `fixtures/<name>.jsonl`:

```json
{
  "schema": "jack.ab.flag-gated/1",
  "session": "example-0001",
  "split": "calibration",
  "notes": "arm-owned prose, never scored",
  "metrics": [
    {"name": "cue_answered", "type": "rate"},
    {"name": "recall_precision", "type": "score"},
    {"name": "turn_latency_s", "type": "latency"}
  ],
  "turns": [
    {"i": 0, "role": "user", "text": "...", "kind": "plant"},
    {"i": 2, "role": "user", "text": "...", "kind": "filler"},
    {"i": 19, "role": "user", "text": "...", "kind": "probe"}
  ],
  "context_boundary": {
    "verbatim_tail": 6,
    "recallable_first": 0,
    "recallable_last": 13,
    "tail_first": 14
  },
  "truth": [
    {"turn": 19, "metric": "cue_answered", "expect": true, "kind": "bool"},
    {"turn": 19, "metric": "turn_latency_s", "expect": null, "kind": "measured"}
  ]
}
```

Three things are first-class and machine-checked, not decorative:

- **turn sequence** — `turns[]` with dense, unique `i` and a `kind` (`plant` / `filler` /
  `probe`), so a scorer never has to guess which turn carries the needle.
- **the recalled-context boundary** — *derived and checked*: `verify-fixture` asserts
  `tail_first == len(turns) - verbatim_tail` and `recallable_last < tail_first`. A plant inside
  the verbatim tail can never be recalled, so a probe built on it tests nothing.
- **per-turn ground truth** — `truth[]`, keyed `(turn, metric)`, unique. `kind: "measured"` with
  `expect: null` is the honest escape hatch for a magnitude nobody can pre-state (a latency): it
  is collected, but it can never be scored right or wrong.

**The fixture declares the metric names and their statistical type**, and `score` dispatches its
test off `type` — never off a hardcoded metric list. That is the extension point: `#549` declares
`{"name": "answered_from_cut_context", "type": "rate"}` and `#456` declares
`{"name": "stale_value_returned", "type": "rate"}` and uses the same scorer, unedited.

Unknown fields are refused rather than ignored — a fixture that silently drops a field the
scorer needed is the failure this format exists to prevent.

## The arm extension point

An arm is expressed as a small python module supplied by `--arm-module`, so **an arm never edits
the harness**. It supplies two functions:

```python
def extract(rec, truth, outputs) -> dict | None:
    """Turn one recorded turn's stream-json output into an observation.

    Return {"value": ..., "evidence": "..."} when the observation can be read,
    or None when it cannot. Never guess: an unreadable observation is None.
    """

def witness(run_dir, events) -> str | None:
    """Proof the flag actually took effect in this run.

    Return a short string naming the observable (e.g. a debug line, a counter)
    that could only appear with the flag on, or None.
    """
```

`score` refuses to treat an arm without a witness as measured; it reports `INCONCLUSIVE — arm B
did not demonstrate activation` and exits 3.

## Running an arm on the Jetson

```bash
# 0. locate the binary and the run root; both arms MUST use the same binary
JACK=/path/to/jack
OUT=/home/sniffski/Documents/jack-ab-<issue>-logs/$(date -u +%Y-%m-%d)

# 1. arm A — flag ABSENT (not "0": absent is the only form the tree treats as off)
python3 run_ab.py run --arm A --flag JACK_SAGE_REPLACES \
    --fixture <name> --jack "$JACK" --out "$OUT" --run-tag A1 --seed 1 \
    --arm-module arms/456/arm.py

# 2. arm B — the same env plus exactly FLAG=1
python3 run_ab.py run --arm B --flag JACK_SAGE_REPLACES \
    --fixture <name> --jack "$JACK" --out "$OUT" --run-tag B1 --seed 1 \
    --arm-module arms/456/arm.py

# 3. score, against thresholds pre-registered BEFORE step 1
python3 run_ab.py score --root "$OUT" --fixture <name> \
    --thresholds arms/456/thresholds.json
```

Run layout:

```
$OUT/<fixture>/<A|B>/<run-tag>/
  manifest.json      binary sha256, model, fixture digest, seed, flag, activation witness
  env-diff.json      the invariant evidence, re-verified by `score`
  plan.json          dry-run only
  turns.jsonl        one line per executed turn: wall time, result subtype, error
  results.jsonl      one line per observation, or scored:false with a reason
  logs/runner.log
  logs/<session>.stderr
```

Log-set hash method (run inside a run directory; path-relative, sorted), matching
`conformance/ab/replaces/RESULTS.md`:

```bash
find . -type f -print0 | sort -z | xargs -0 sha256sum | sha256sum
```

## Scoring

`score` reports, per metric: paired means for both arms, the mean difference, the relative
change (or `undefined (control mean 0)`, never `inf`), a seeded percentile-bootstrap 95% CI, and
a significance test chosen by the declared type:

- **rate** → exact McNemar on the discordant pairs, plus Fisher exact on the 2×2
- **score** / **latency** → exact Mann-Whitney U (two-sided)

All statistics are stdlib, so the gate needs nothing installed.

`--thresholds` supplies the **pre-registered** rule; its content is what makes a verdict a
measurement rather than a judgement made after seeing the numbers:

```json
{
  "primary": "answered_from_cut_context",
  "min_n": 20,
  "min_relative_change": 0.30,
  "guards": {"cue_answered": 0.85}
}
```

- `KEEP` — the primary's CI excludes 0 in the improving direction, the pre-registered minimum
  relative change is met, `n >= min_n`, and every guard passes.
- `KILL` — the effect is significant but in the wrong direction.
- `INCONCLUSIVE` — otherwise, including a sample too small to separate the arms.
- Exit **2** with `UNMEASURED: <metric>` and **no verdict at all** when a metric the thresholds
  name has unobserved pairs. "Not measured" must never render as "no effect".

## Conventions

- Fixtures live under `conformance/`, which `ops/publish-exclude.txt:44` excludes from the
  public export — a corpus must not reach a future training set. `gate.sh` asserts that
  exclusion rather than assuming it.
- This harness is pure `python3` + `bash`: no compilation, and the same shape as
  `fact-promotion-gate` and `gate-wiring`.
