# A0 CI baseline (#630, part of #309)

The denominator for #309's "30-50% CI cut". Before this, the last measured number was #570's
42.9 min MR median and the census note was older than that. A target nobody can re-measure is not
falsifiable, so this page and `ops/ci-baseline.py` exist to make every later A1/A2 claim checkable
by anyone with the script.

Re-measure with:

```
GITLAB_API=<api base> python3 ops/ci-baseline.py --window 20 --critical-path
```

The script is read-only. It never triggers a pipeline, never reads an artifact, never builds. It
takes the token from the environment the same way `ops/ci-watch.py` and `ops/gate-verdict.py` do
(`GITLAB_TOKEN`, then `CI_JOB_TOKEN`, then the GitLab line in `~/.git-credentials`), passes it to
curl on stdin, and never prints the host or the token.

## Table (measured 2026-11-30, window of 20 per shape)

| shape | pipelines | wall-clock median | wall-clock p90 | queue median |
|---|---|---|---|---|
| main | 20 | 24.7 min | 36.7 min | 0.1 min |
| mr | 20 | 20.8 min | 28.2 min | 0.8 min |

| job | runner-minutes | runs | median per run |
|---|---|---|---|
| `msrv-floor` | 298.9 | 20 | 897 s |
| `build` | 213.3 | 35 | 366 s |
| `test` | 208.8 | 35 | 358 s |
| `feature-live-transport` | 203.1 | 30 | 406 s |
| `build-macos` | 133.5 | 35 | 229 s |
| `feature-tui` | 129.6 | 34 | 229 s |
| `sage-node` | 108.0 | 35 | 185 s |
| `test-macos-census` | 95.9 | 21 | 274 s |
| `tui-parity` | 78.9 | 35 | 135 s |
| `sage-node-darwin` | 69.3 | 35 | 119 s |

Excluded from the window (not success): canceled=6, failed=14.

## Critical path

On pipeline 11989 (main, wall 2412 s), the chain that owns the wall-clock:

```
  msrv-floor                     1027 s
                                 1027 s  (sum of the chain)
```

Chain 1027 s of 2412 s wall-clock; the remaining 1385 s is stage serialisation and runner queueing
outside the needs graph.

`msrv-floor` is a single-job chain by fact, not by degradation: it has no `needs` and nothing needs
it, so it is a root that runs in parallel with the rest of the graph. It is still the longest chain
— the next longest are `install-smoke` 658 s, `bundle-session-smoke` 652 s and `kanban-e2e` 637 s.
Verified by brute-force longest-path over the same DAG, which agrees to 1027.1 s.

That it is a root and not a dependent matters for A1: cutting anything upstream of `msrv-floor`
cannot shorten it, because nothing is upstream of it.

## Method

- **window** — the last N terminal pipelines per shape (default 20), success-only by default.
  Canceled/skipped pipelines are excluded because they under-report wall-clock; the count excluded
  is always printed, so the window is never silently narrower.
- **wall-clock** — GitLab's own pipeline `duration` (`finished_at - started_at`). Queue time is not
  in it; `queued_duration` is reported separately so the two are never conflated.
- **runner-minutes** — sum of each job's `duration` over the window, /60, grouped by job name. This
  is wall-clock-per-job, not billed compute: concurrent jobs on one runner each count.
- **median** — `statistics.median` (mean of the two central values on an even count).
- **p90** — nearest-rank: the value at `ceil(0.9 * n)`, 1-indexed, on the sorted sample. Chosen
  over interpolation because a baseline should be a number that actually occurred.
- **critical path** — the longest path through the pipeline's `needs` DAG weighted by job duration.

## Two traps this had to work around

Both were found by running it, and both fail *loudly* in the script rather than quietly returning
a wrong number.

1. **`/pipelines` omits `duration`.** The list endpoint returns `duration: null` even for a finished
   pipeline (12087: status success, duration null). The first live run filtered on it and selected
   nothing; the script refused an empty window instead of publishing a table of zeros. `duration`
   and `queued_duration` live only on `/pipelines/:id`, so each candidate is hydrated from there,
   and one that cannot be hydrated is excluded and counted, never treated as zero.
2. **The REST jobs inventory has no `needs`.** Not one job in pipeline 11989's 54 carried the key.
   A REST-only critical path therefore degrades to "the single longest job", which looks like a
   chain and is not one. The edges come from GraphQL (`jobs.needs`); if that read fails the script
   prints **Unavailable** rather than falling back, so a wrong chain cannot be mistaken for a
   measured one.

## Declared limits

- It cannot see a job a `rules: changes` filter did not create. A job absent from the inventory is
  absent from the runner-minutes, so a tightening filter looks like a saving — true for cost,
  false for coverage. `ops/gate-verdict.py` answers the coverage question.
- Wall-clock is what the runner reported. A pipeline whose job was retried reports the retry's
  duration, not the spent one.
- The critical path needs GraphQL. If that read fails the tool says so; it does not fall back to a
  REST-only chain, because REST has no edges to walk.
- There is deliberately **no** per-crate compile attribution. An earlier version charged each crate
  the interval from its `Compiling` line to the next one. Measured on pipeline 12087's `build`
  trace, 198 crates opened 197 intervals summing to 0.03 s against a real 74 s compile, because
  cargo emits `Compiling` lines in microsecond bursts as it schedules parallel work. The
  timestamps are real; the attribution is not. It was removed rather than tuned.

## How the numbers were checked

The script carries an offline self-test (`--self-test`, no network) covering the credential
contract, the placeholder-base refusal, nearest-rank p90, the DAG walk (absent parent, cycle,
longest-not-widest), the GraphQL `needs` parse, the "say Unavailable" degradation, and byte
determinism of the rendered table.

The published critical path was additionally checked against a brute-force longest-path over the
same GraphQL DAG, which agrees at 1027.1 s, and `msrv-floor`'s empty `needs` and empty dependent
set were inspected directly rather than assumed.
