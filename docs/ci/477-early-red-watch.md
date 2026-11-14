# #477 — the CI watch wakes on a BLOCKING JOB, not on the pipeline badge

## The defect, measured

Jack's CI watchers polled `/projects/13/pipelines/<id>` and reported `status`. A pipeline's status
terminalises only when its entire DAG settles, so a blocking job that fails early stays invisible
for the 10–20 minutes the rest of the pipeline takes to drain. Two live instances from issue #477
(project 13, 2026-11-04, job inventories recorded in `ops/ci-watch-fixtures/`):

| pipeline | MR | blocking job | job failed (Z) | pipeline terminal (Z) | blind spot |
|---|---|---|---|---|---|
| **8501** | !1124 | `164366 feature-tui`, `allow_failure=false` | `12:53:59.659` | `13:10:14.267` `failed` | **16m14s** |
| **8506** | !1127 | `164575 fmt-clippy`, `allow_failure=false` | `13:21:55.114` | `13:37:07.030` `failed` | **15m12s** |

On p8501 the other jobs were not red at all: `164367 conformance` and `164368 tui-parity` were
`skipped`, and `164393 m8-evidence-staleness` was `success` with `allow_failure=true`. So the badge
said `running` while the one job that could block the MR had already been red for a quarter of an
hour.

## What the watch emits now

`ops/ci-watch.py` reads the pipeline's **job inventory** and reports a failed job whose
`allow_failure` is false on the next poll, **whatever the pipeline status says**. The whole fix is
that one sentence: the decision never consults `pipeline_status` to decide whether a red is
reportable.

```
EARLY-RED  feature-tui 164366 — failed (allow_failure=false, stage=test, finished=2026-11-04T12:53:59.659Z); PIPELINE STILL RUNNING (status=running) — the badge will not say failed until it terminalises
POLL pipeline 8501 status=running 49 job(s), 1 blocking red(s), 2 blocking gate(s) NOT RUN at 2026-11-04T14:34:36Z
```

The line carries **both the job name and the job id**: the name says what broke, the id is what
resolves to the trace. `allow_failure: true` failures are **never** early reds — they cannot block
the pipeline, so waking someone for them trains them to ignore the watcher. They are reported once,
clearly labelled:

```
ADVISORY-FAIL m8-evidence-staleness 162000 — failed with allow_failure=true; NOT a blocking red (advisory only, ...)
```

`created` / `running` / `success` never trigger. The old behaviour is kept:
when the pipeline settles, the watch prints `TERMINAL <status>`.

## #217 — a gate that never ran is not a gate that passed

A blocking job (`allow_failure: false`) that the pipeline *skipped* measured **nothing**, and its
silence used to be indistinguishable from a pass: the pipeline is green either way. That is how main
stayed red for seven hours behind a green badge — the release-inputs gates were filtered out of the
13-job pipeline entirely, so "green" certified a set the gates were not in.

A blocking gate that did not run now gets its own event, its own count in the POLL line, and its
own exit code:

```
NOT-RUN    conformance 164367 — BLOCKING gate was skipped by its rules; nothing was measured, so this is NOT a pass (stage=conformance, ...) [#217]
POLL pipeline 8501 status=running 49 job(s), 1 blocking red(s), 2 blocking gate(s) NOT RUN at ...
```

The cause is always named, because the three are not the same fact: `skipped` means the rules
selected it out, `canceled` can mean the pipeline was superseded (a timing fact, not a statement
about the code), and `manual` means no human has run it. On a green pipeline the `TERMINAL` line
adds `N blocking gate(s) did NOT run — green here does NOT certify them`, so a settled green can
never be read as "every blocking gate passed".

An `allow_failure: true` job that did not run is **not** reported: its absence cannot block
anything, so counting it would inflate the number with non-gates — the same reason an `af` failure
is advisory, never an early red. A blocking job that *ran and failed* is still `EARLY-RED`; `NOT-RUN`
never fires for a job that ran.

## The poll contract

| flag | meaning |
|---|---|
| `--pipeline <id>` | the pipeline to watch (required unless `--self-test`) |
| `--interval <s>` | seconds between polls (default 30) |
| `--once` | one poll, then exit |
| `--max-failures <n>` | consecutive fetch failures before `NO STATE OBSERVED` (default 5) |
| `--self-test` | fully offline: the committed fixtures only, no network |
| `--record` | write a fixture from `--pipeline` (reduced job shape) |

Each reported job is deduped across polls by job id, so a long watch prints a red once and not once
per poll.

**The event stream is deduped; the POLL counts are not** (#477). The `N blocking red(s)` and
`N blocking gate(s) NOT RUN` numbers — and the exit code that reads them — are computed from the
CURRENT job inventory, not from the printed events. So they stay monotonic while the same jobs stay
failed: a watch that printed `2 blocking red(s)` on one poll prints `2` again on the next, rather
than falling to `0` because the reds were already reported. Without this a terminal poll could
return `0` ("the blocking gates passed") for a pipeline whose blocking gate never ran, which is
exactly what `5` exists to prevent.

## Exit codes

| code | meaning |
|---|---|
| `0` | a terminal pipeline status that is not `failed` was observed (success / canceled / manual / skipped), or `--once` found nothing to act on — **and every blocking gate either ran or was an `allow_failure` job** |
| `1` | the pipeline reached `failed` |
| `2` | configuration error: no usable API base (refused, never guessed) |
| `3` | an `EARLY-RED` was observed while the pipeline was still running |
| `4` | `NO STATE OBSERVED` — N consecutive fetch failures; the pipeline's colour is **UNKNOWN** |
| `5` | a **blocking** gate did not run (skipped / canceled / manual) — green does **not** certify it, so the answer is "not measured", never "passed" |

`1` outranks `5`: a `failed` pipeline is already "not green", and the red is what an operator acts
on, so a red does not become a not-run merely because a gate also did not run. `3` outranks `5` for
the same reason on the `--once` path.

`--once` also returns `5` when a blocking gate did not run, even while the pipeline is still
running. This matters because the scheduled plugin task polls the **newest** pipeline with `--once`
and that pipeline is usually mid-flight — returning `0` there would have left the defect open on the
path the fleet actually uses.

**A failed fetch is loud, never "unchanged".** A non-JSON body, a transport error, or an empty job
inventory prints `FETCH-FAIL (n consecutive) — <cause>`; after the budget it prints
`NO STATE OBSERVED` and exits 4. An empty inventory is a *failed read*, never "nothing is red"
(`early_reds` raises on it). A watcher that goes quiet on a broken fetch certifies a colour it never
read, which is the vacuous pass this repo treats as the cardinal sin.

## Credentials

The API base is `GITLAB_API`, then `CI_API_V4_URL`. If neither is set, or either still carries the
`example.com` placeholder left by the #106 redaction, the tool **refuses at startup** rather than
guessing — the same rule as `require_api()` in `ops/jack_ops.py`. The token is never placed on a
command line: it goes into a mode-600 curl `-K` config that is removed at process exit.

## Declared limits

* **It cannot see a job before GitLab creates it.** A gate filtered out by `rules: changes`, or a
  job in a stage the pipeline has not reached, is absent from the inventory and invisible here.
  `#217`'s fix covers the gate that IS in the inventory and reads `skipped`/`canceled`/`manual`;
  a gate GitLab never created at all still has no row to report. That case is
  `ops/gate-verdict.py`'s (`NEVER_RAN` asks whether the gate is *in* the pipeline at all). The two
  are complementary and neither subsumes the other: this tool now answers "did every blocking job
  in this inventory actually run", and `gate-verdict` answers "was the gate even selected".
* **A blue pipeline with a never-created gate is out of scope.** That is `ops/gate-verdict.py`'s
  question (it asks whether the gate is *in* the pipeline and whether it ran); this tool asks
  whether an *existing* job went red or did not run. Neither subsumes the other.
* It reports reds **in the pipeline you name**. It does not search other pipelines for the same
  commit.
* It reads the job inventory, which is eventually consistent with a very recent job start; a job
  that has just begun running may appear one poll later. That delays a red by at most one interval;
  it never invents one.

## Wiring

The self-test is wired into CI and runs on every pipeline that reaches it. It landed with
`970f360f` as its own `ci-watch-selftest` job (stage `lint`, `before_script: []`, compiles nothing);
on main pipeline 10023 that job passed in 326 s. It is now a STEP of the merged `lint-gates` job,
which is still stage `lint`, still blocking, still `before_script: []` — the job name changed and the
gate did not (#309: the six always-run lint gates cost 24.4 runner-min for 161 s of work, 74 % of it
per-job runner overhead, so they share one job and pay that overhead once). Because `ops/ci-watch.py`
is the thing that reports a red, its own self-test goes first, ahead of the live watch it is trusted
to drive.

## Why the merged fix stayed invisible: the plugin cache is keyed by version

`ops/ci-watch.py` and the corrected `skills/work-issue/SKILL.md` were on `main`, yet lanes still
missed early reds. The reason was not the watcher: the model was reading an **installed plugin
cache snapshot**, not the repository.

The marketplace source is THIS tree, but a session loads the installed copy under
`~/.claude-local/plugins/cache/jack-local/jack-dev/<version>/`. That cache is keyed by the
`version` in `.claude-plugin/plugin.json` — which is `0.1.0` in BOTH trees. A refresh keyed on
version therefore had no reason to replace anything, and nothing compared the two trees.

Measured on the dev host (2026-11-14), `python3 ops/jack-plugin-freshness.py --check` exits 1 with
**13 named drifts**: five hooks absent from the cache (`credential-argv-guard.sh`,
`credential-file-guard.sh`, `guard-by-jack-merge.sh`, `no-local-build.sh`, `push-storm-guard.sh`),
one extra task script the source does not ship, and seven differing files including
`skills/work-issue/SKILL.md` and `tasks/ci-watch.sh` — the two files this work loop depends on.

The fix ships as `ops/jack-plugin-freshness.py`:

* `--check` recomputes a sha256 over the plugin tree, compares it with the checked-in
  `ops/jack-plugin.stamp`, and — where a claude-local registry exists — compares the installed cache
  byte-for-byte, naming every differing, missing or extra file. Exit 1 on drift.
* `--install` is the refresh path: staged copy, digest verified, then moved over the registered
  `installPath`, updating `installed_plugins.json` and `known_marketplaces.json`. It never edits the
  repo. A running session keeps the copy it loaded at startup, so a refresh affects the NEXT session.
* `--stamp` is the only way to move the digest, so a plugin edit without a stamp update REDS.
* `--self-test` proves every arm can fail on a temp tree (mutated file, missing stamp, version-only
  mismatch, drifted cache, extra cache file, registry mismatch) and that `--install` repairs one.

**Declared limit:** CI runs `--check --no-cache`. The runner has no plugin install, so that job
proves the source matches its stamp and version — never that any host's cache is fresh. The cache
arm is exercised by `--self-test` (fake home) and by `--check` on a host that has the plugin.
