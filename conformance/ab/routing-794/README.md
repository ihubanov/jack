# #794 routing A/B — the measurement instrument

This directory is the instrument for the `JACK_ROUTE_ENFORCE` A/B. It produces the task corpus,
provides the two arms, and scores a run against a rule declared in
[`PREREGISTRATION.md`](PREREGISTRATION.md). It does **not** run an arm: an arm needs a live model
through a gateway and the shipped binary, so an arm runs on the Jetson and never in CI.

Nothing here has been scored. No arm has been run. The corpus is frozen at the digest in
`PREREGISTRATION.md`, and that digest goes on #794 before any arm is scored.

## Files

| file | role |
|---|---|
| `tasks.py` | generates the 30-task corpus and prints `corpus_sha256`; `--write <dir>` writes `arms/*/task.jsonl` |
| `run.sh` | runs ONE arm (`control` or `treatment`, plus `--direct`) and records each task |
| `score.py` | scores the arms: use, intended, success, time, and the `--apply` verdict |
| `PREREGISTRATION.md` | the keep/kill rule, the metric definitions, and the honest caveats — written first |

## Running an arm

```sh
# on the Jetson, in a built tree:
cargo build -p jack-cli --features live-transport
python3 conformance/ab/routing-794/tasks.py --write conformance/ab/routing-794
bash   conformance/ab/routing-794/run.sh control
bash   conformance/ab/routing-794/run.sh treatment
bash   conformance/ab/routing-794/run.sh control   --direct
bash   conformance/ab/routing-794/run.sh treatment --direct
python3 conformance/ab/routing-794/score.py conformance/ab/routing-794
```

`run.sh` writes `arms/<arm>/{run,result}.jsonl` plus the raw `stdout`/`stderr`/debug log per task.
A hung turn is killed at the time box and recorded as a timeout, so every arm yields a full row
count. `score.py` reads only the records.

**The gateway must be reachable.** Both arms need `JACK_BASE_URL`; the router additionally needs
`JACK_EMBED_URL`/`JACK_EMBED_MODEL` and `JACK_JUDGE_URL`. With no embedder or judge the router
fails open, the treatment arm routes nothing, and the A/B measures nothing — check the `-!-` notice
and the `jack-route:` lines appear before trusting a flat result. Confirm the version check in
`score.py` output is non-zero for the treatment arm first.

## What each metric is, and what it is not

- **use** is credited from the router's own `jack-route:` line, matched on the name of the task's
  covering item. It measures *routing*. It does not measure whether the model then obeyed the
  loaded skill — the deterministic success tier is what catches a route that landed and was
  ignored.
- **intended** is the chance-free structural floor: any route at all. Read it beside `use`, never
  instead of it.
- **success** is deterministic-first. Route-mismatch is a miss, an injected skill body is a hit, an
  unrouted `direct` task is a hit; only the remainder goes to a 3-pass tool-free oracle and
  unresolved items count UNSCORED. The coverage figure reports how much of the corpus settled
  without the oracle. One live turn is never made to carry the score on its own.
- **time** is the wall milliseconds to answer, embed call included. The embed call is the price of
  arming and is expected to show.

## Reading a result

`score.py` prints the counters and the verdict. Bands for `use`, so a number means something:
`<0.20` inert, `0.20–0.40` weak, `0.40–0.60` fair, `0.60–0.80` strong, `>0.80` over-applied. A high
`use` beside a high `direct_false` is a guessing router, not a good one.

`fleet` and `plugin` are reported separately: a gain that appears only on `plugin` is #744 working
on the set it was tuned for, not #794. The rule is applied to the pooled figure.

## Only prepare, then measure

Nothing here is a result. Until an arm has run, the only claim is that the instrument is built, the
corpus is frozen, and the rule predates the numbers.
