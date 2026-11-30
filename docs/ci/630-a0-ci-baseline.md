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

## Why the remaining minutes are not a cache/artifact problem (#635)

#635 concluded with `conformance` consuming the shipped build artifact. The natural next step —
"the other heavy jobs must be recompiling the same workspace, so let them consume it too" — was
measured on 2026-11-30 and is **false**. The measurement is recorded here so the idea is not
re-litigated from intuition.

Every job that extends `.cargo-job` (or inherits `default:`) restores the shared cargo cache, whose
`paths` are `['.cargo/registry/', 'target/']` keyed on `Cargo.lock`. The traces confirm it: each
one logs `Restoring cache … Successfully extracted cache` before compiling. A full-workspace
compile therefore lands at 11–16 s, not minutes.

Compile time as a share of job time, summed from the `Finished … in Ns` lines of the actual job
traces (pipeline 12227 unless noted):

| job | job time | compile | compile share |
|---|---|---|---|
| `test` | 348.7 s | 11.66 s | 3.3 % |
| `feature-tui` | 231.9 s | 15.56 s | 6.7 % |
| `feature-live-transport` (job 306114) | 419.7 s | 48.81 s | 11.6 % |
| `export-test-compile` | 24.2 s | 16.40 s | 67.8 % |
| `msrv-floor` (MR arm) | 128.1 s | 120.23 s | 93.9 % |

Read the table the other way round: `test` and `feature-live-transport` are **88–97 % test
execution**, not compilation. There is no duplicate compile left to harvest, and an artifact cannot
shorten a job whose time is spent running tests. `export-test-compile`'s compile is deliberate — it
compiles the *published export tree* in a temp dir, and that is the assertion.

`msrv-floor` is the only compile-dominated job, and its compile **is** the gate: it proves all seven
feature sets build at rustc 1.86. Two reasons it is not a candidate for the same treatment:

- Its toolchain is the point. An artifact built on the CI image's newer rustc says nothing about
  1.86, so it cannot consume `build`'s artifact and keep its meaning.
- Its seven plain `cargo build` lines duplicate the package/feature sets of the seven
  `cargo test --no-run` lines that follow, so a dedup looks free. It is not: #124 requires those
  sets be built **plain** at the floor ("no `--ignore-rust-version`, since the point is the
  user-facing promise"), and the plain build is the readable evidence of it.

So the remaining runner-minutes are execution and MSRV-floor compile. Cutting them is a coverage or
a correctness trade-off, not a mechanical dedup — which is why this page records the measurement
rather than a change.

Measured-before/after for the merged `conformance` change is the one number that moved:

| | job time |
|---|---|
| before (#635 baseline, `cargo build -p jack-cli` in the job) | ~26.6 s local build |
| after (shipped artifact from `build`) | 24.5 s (MR pipeline 12227) / 16.4 s (main pipeline 12234) |

Verification for that change, including the two proofs the earlier MR left unconfirmed:

- **Red on a real broken test.** A graded expectation in `conformance/fixtures/harness/jack-add-dir-flag.meta.json`
  was set to a flag that cannot exist; `bash conformance/run.sh` then printed
  `58 active passed, 38 pending, 1 failing` and exited 1. Restored afterwards.
- **No false red on a main-shaped pipeline.** Main pipeline 12234's `conformance` job (306575)
  succeeded in 16.4 s reading the artifact — the same shape as an MR, green.

One incidental finding while doing that negative control: flipping `expect.current_ask_in_last_request`
to `False` leaves the suite **green**. That key appears in `runner.py` only in the set of permitted
manifest keys (line ~1500); the arm-A check runs unconditionally and never reads it. It is a
documentary key, not a graded one, and a manifest that sets it wrongly cannot fail. Filed as a side
observation, not fixed here.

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
