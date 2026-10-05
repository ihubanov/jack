# Raising the CI runner's `concurrent` — do NOT `docker restart`

`concurrent` in `/opt/data/services/jack-runner/config.toml` is a global gitlab-runner
setting: it is read at startup and is **not** picked up by a config reload. So raising it
needs a restart — and that is where the trap is.

## What went wrong (2026-10-05)

Raised `concurrent` 26 → 34 while the queue was full and ran `docker restart jack-runner`.
The runner began a graceful shutdown, but `docker restart` sends SIGTERM with a **10 second**
stop timeout and then kills the container, so the drain never finished:

```
WARNING: [runWait] received stop signal                       builds=24 max_builds=26
WARNING: Starting graceful shutdown, waiting for builds to finish
Starting multi-runner from /etc/gitlab-runner/config.toml...   builds=0 max_builds=34
```

**24 in-flight builds were abandoned.** GitLab kept them in `running` with no process behind
them: traces frozen mid-`step_script`, byte-identical minutes apart, and they would have sat
there until the job timeout. Six MRs stopped advancing and a 30-minute merge watch recorded
zero events — the fleet looked idle when it was actually blocked on jobs that no longer
existed.

## The procedure

Raise it when the queue is **empty**, or drain explicitly with a stop timeout longer than the
longest job:

```bash
cp config.toml config.toml.bak-$(date +%s)
sed -i 's/^concurrent = .*/concurrent = N/' config.toml
docker stop -t 3600 jack-runner && docker start jack-runner   # -t must exceed the longest job
```

## If it has already happened

A job is orphaned if its trace does not grow. Confirm, then cancel and retry the pipelines —
cancelling is reversible, the retry re-runs the work:

```bash
# cancel every `running` job whose started_at predates the restart, then:
#   POST /projects/:id/pipelines/:pipeline_id/retry   for each affected pipeline
```

Retry allocates **new job ids**; same id still running means the retry did not take.

## Two measurement cautions, both of which cost a wrong conclusion here

- **Trace growth is not a liveness test for a young job.** A job in `prepare_executor`
  (pulling an image, restoring cache) sits at a constant ~1.2 KB for minutes. Six such jobs
  sampled over 30s all showed zero growth and looked like a second mass stall. Check the
  runner log for `Appending trace to coordinator` instead, or sample a job past `step_script`.
- **`running` job count can exceed `concurrent`.** 39 jobs reported running against a cap of
  34 because the orphans were counted. A count above the cap is itself the orphan signal.

## One more trap in the recovery itself

Retrying **branch** pipelines en masse generates spurious failures. A retried job re-clones its
ref, so if the branch merged and was auto-deleted (`remove_source_branch`) in the meantime, the
job dies with:

```
fatal: couldn't find remote ref refs/heads/<branch>
ERROR: Job failed: exit code 1
```

That red sits in the project's failed-jobs list looking like a broken build. It is not — it is a
job whose branch no longer exists. Before concluding a failure is real, check the trace for a
missing-ref fatal and whether the MR has since merged. Prefer retrying only the pipelines whose
MRs are still **open**, and leave branch pipelines for merged MRs alone.

Related: a merged MR's own pipeline may be a small **gated subset** (per-area rules), so the
absence of `build` from it is not evidence the build was never run — the branch push pipeline
usually carries the full job set. Check that one before claiming a job was skipped.

## The supervisor is a CI load source too

Every push to `main` starts a pipeline, and on `main` these run **unconditionally** (no `changes:`
guard): `default`, `bootstrap-check`, `fmt-clippy`, `msrv-floor`, `build`, `install-smoke`. `build`
is the ~9-minute musl release build and `install-smoke` `needs:` it. So a **shift-log-only commit
triggers a release build.**

Measured on 2026-10-05: **12 of the 19 most recent `main` pipelines were supervisor ops-only
commits**, 8 jobs each — roughly 96 jobs of pure bookkeeping, competing for the same 34 slots as the
MR pipelines whose slowness was being diagnosed. The saturation was blamed twice on "five MRs x 18
jobs" without counting this.

**Rule: a commit that touches nothing but `ops/shift-log.md` (or similar prose) gets `[skip ci]`.**
Nothing that runs on `main` can be affected by a markdown file in `ops/`, and `arm-mrs` is
`schedule`-only so it is unaffected. Do **not** make this a blanket habit: the moment such a commit
also touches a script (`ops/arm-eligible-mrs.sh`, `ops/provenance-build.sh`) or anything under
`conformance/`, `crates/` or `docs/provenance/`, it must run CI like anything else.

`build` running on every `main` commit is a deliberate choice — main should always have a current
artifact — so the fix belongs on the pusher's side, not in the job's rules.
