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
POLL pipeline 8501 status=running 49 job(s), 1 blocking red(s) at 2026-11-04T14:34:36Z
```

The line carries **both the job name and the job id**: the name says what broke, the id is what
resolves to the trace. `allow_failure: true` failures are **never** early reds — they cannot block
the pipeline, so waking someone for them trains them to ignore the watcher. They are reported once,
clearly labelled:

```
ADVISORY-FAIL m8-evidence-staleness 162000 — failed with allow_failure=true; NOT a blocking red (advisory only, ...)
```

`skipped` / `manual` / `created` / `running` / `success` never trigger. The old behaviour is kept:
when the pipeline settles, the watch prints `TERMINAL <status>`.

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

## Exit codes

| code | meaning |
|---|---|
| `0` | a terminal pipeline status that is not `failed` was observed (success / canceled / manual / skipped), or `--once` found nothing to act on |
| `1` | the pipeline reached `failed` |
| `2` | configuration error: no usable API base (refused, never guessed) |
| `3` | an `EARLY-RED` was observed while the pipeline was still running |
| `4` | `NO STATE OBSERVED` — N consecutive fetch failures; the pipeline's colour is **UNKNOWN** |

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
* **A blue pipeline with a never-created gate is out of scope.** That is `ops/gate-verdict.py`'s
  question (it asks whether the gate is *in* the pipeline and whether it ran); this tool asks
  whether an *existing* job went red. Neither subsumes the other.
* It reports reds **in the pipeline you name**. It does not search other pipelines for the same
  commit.
* It reads the job inventory, which is eventually consistent with a very recent job start; a job
  that has just begun running may appear one poll later. That delays a red by at most one interval;
  it never invents one.

## Wiring

`ops/ci-watch.py --self-test` needs a CI job line. `.gitlab-ci.yml` is Architect-owned, so that is
an explicit item on issue #477 assigned to `jack-architect`, not a sentence in an MR description.
Until it lands the self-test runs where it is invoked (this MR ran it by hand; its output is quoted
in the MR), and the fixtures below are the recorded evidence.
