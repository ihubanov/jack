---
name: ci-watch
description: Watch a pushed branch's pipeline or CI run and drive it to green — read the run's conclusion field, fetch the failed job's log or trace, fix everything the first red names, and push the fix once.
---

# CI watch — take a pushed branch's run to green

You pushed. Now watch the run that push started and drive it to green: read the run's **conclusion
field**, fetch the failed job's **trace**, fix what the **first red** names, and push **once**.

## Two rules this skill exists for

**Read the field, never judge the text.** A log line that looks alarming is not a verdict, and a
line that looks fine is not a pass. A run's colour comes from its own status field — GitHub's
`conclusion`, GitLab's `status` on the pipeline and on each job. Never decide "it failed" or "it
passed" by reading log text.

**No local builds.** The run is the only build. Never re-run the suite on the machine that just
pushed — it is slower, it competes with the run for the same CPU, and on a loaded host its result
is not even the one that ships.

## Which forge — read the project's CI file, do not guess

| The project has | Forge | CLI |
|---|---|---|
| `.gitlab-ci.yml` | GitLab | `glab` |
| `.github/workflows/` | GitHub | `gh` |

Both can exist. Ask the project, not a habit: a repository that carries both is watched on the
forge the branch was **pushed to** (`git remote -v`), and the other file's runs are not yours.

## Step 1 — find the run from the SHA, never from a name guess

A branch name can match several runs, several workflows, several old attempts. The pushed **sha**
matches exactly the run that push started.

| GitLab | GitHub |
|---|---|
| `glab ci list --branch <branch>` then take the row whose sha is the push, or `glab ci list` and match the sha column | `gh run list --commit <sha> --json databaseId,status,conclusion,headSha,url` |

Confirm the sha on the row before you watch it. Watching a run for the previous commit is the
classic way to report green on code that never ran.

## Step 2 — read the conclusion field

| Forge | Field | Success | Failure | Still going |
|---|---|---|---|---|
| GitLab | pipeline/job `status` | `success` | `failed` | `created`, `pending`, `running`, `manual`, `scheduled` |
| GitHub | run `conclusion` (a run is `status: completed` first) | `success` | `failure`, `timed_out`, `startup_failure` | `status` not `completed` |

Note the **third column**: `canceled`, `skipped`, `neutral` and `stale` are *not* success. A run
that never executed is not a run that passed — say "not measured", never "green".

## Step 3 — success is terminal: stop

On a terminal success, stop. Report the run's own **URL** and its conclusion, and do not re-run
anything to "make sure".

## Step 4 — failure: read the FIRST red, then fix it

| GitLab | GitHub |
|---|---|
| `glab ci trace <job>` for the job the API reports `failed` | `gh run view <run-id> --log-failed` |

`--log-failed` already narrows GitHub to the failed steps; on GitLab resolve the failed job id
from the pipeline's job inventory instead of reading the trace of a job that passed.

Read the **first** error and fix **everything that error names** — a warn-as-error list, a stale
lock file, six lint hits, one broken import. Fixing only the first item re-runs the whole pipeline
to discover the second, which is how one red becomes five pushes.

Push **once**, then go back to Step 1 for the new sha.

## Red before you push again

A pipeline badge is the wrong thing to wait on. A **blocking** job can be red for fifteen minutes
or more while the pipeline still reports `running`, because the pipeline only terminalises when its
whole graph settles. Poll the **job inventory** for a `failed` job whose `allow_failure` is false —
that red is real on the next poll, whatever the badge says.

The mechanism is a watch loop over the run:

- A `WatchOutput` on the run wakes you on a change. Two caveats carry over from the watch's own
  defect history: poll output that is **unchanged** must not post a new notice (dedupe by content,
  or the transcript fills with identical blocks), and the **conclusion field** decides done, not
  the watched command's exit status — a poll helper commonly exits non-zero on a red run while the
  run itself concluded `success`.
- Or poll the inventory directly in a loop with an interval.

Either way a failed *fetch* is not "nothing is red". An empty or garbled job list read as "no
failures" certifies a colour nobody read.

## Reporting

State the run's URL, its conclusion field, and — on failure — the job name, the first red, and the
one-line fix. "Green" is a claim about a field, and the report should let a reader check it.

## When not to use it

Not for a local pre-push check (there is no run yet), and not for a run on a forge the branch was
not pushed to. If the project has no CI file at all, there is nothing to watch — say so rather than
guessing a URL.
