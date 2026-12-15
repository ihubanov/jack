#!/usr/bin/env bash
# Scheduled: report the latest public `pr-gate` status so a red build is surfaced without polling
# by hand.
#
# #319: this task used to speak GitLab (`GITLAB_TOKEN`, `/api/v4/projects/13/...`). The board moved
# to GitHub and the GitLab API is retired, so the whole thing is rewritten on `gh` against the
# PUBLIC mirror `ihubanov/jack`. jack-internal's OWN Actions are billing-red by design and must never
# be read: a lane worktree is a clone of jack-internal, so any `gh` call without `-R ihubanov/jack`
# answers about the wrong repository. That is the mistake this task exists to stop repeating.
#
# #477 still holds, and is why this reads JOBS and not a conclusion: a blocking job can fail early
# while the run stays `in_progress` for another 15-20 minutes, and the badge says nothing. So after
# the status line, the newest run's jobs are inventoried and the first blocking failure is printed
# as an EARLY-RED, whatever the run status says.
#
# No token handling: `gh` is already authenticated. `ops/ci-watch.py` is NOT used — it speaks the
# GitLab API too and is keyed by a pipeline id this task has no way to know.
set -euo pipefail

REPO="ihubanov/jack"
WORKFLOW="pr-gate"
LIMIT="${CI_WATCH_LIMIT:-1}"

command -v gh >/dev/null || { echo "ci-watch: gh is not installed" >&2; exit 2; }

# 1. The newest runs, newest first — the status line the task has always produced.
runs="$(gh run list -R "$REPO" --workflow "$WORKFLOW" -L "$LIMIT" \
        --json databaseId,status,conclusion,headBranch,createdAt 2>&1)" || {
  echo "FETCH-FAIL — cannot list $WORKFLOW runs on $REPO; state UNKNOWN" >&2
  printf '%s\n' "$runs" >&2
  exit 4
}
[ -n "$runs" ] || { echo "FETCH-FAIL — empty run list on $REPO; state UNKNOWN" >&2; exit 4; }

printf '%s' "$runs" | python3 -c '
import sys, json
try:
    d = json.load(sys.stdin)
    assert isinstance(d, list) and d
except Exception as exc:
    print("FETCH-FAIL — non-JSON / empty run list (%s); state UNKNOWN" % exc); raise SystemExit(4)
for r in d:
    print(r["databaseId"], r["status"], r.get("conclusion") or "-", r["headBranch"], r["createdAt"])
' || exit 4

head_id="$(printf '%s' "$runs" | python3 -c 'import sys,json;print(json.load(sys.stdin)[0]["databaseId"])')"

# 2. That run's job inventory: the early red the status line hides (#477).
jobs="$(gh run view "$head_id" -R "$REPO" --json status,conclusion,jobs 2>&1)" || {
  echo "FETCH-FAIL — cannot read run $head_id on $REPO; state UNKNOWN" >&2
  printf '%s\n' "$jobs" >&2
  exit 4
}

printf '%s' "$jobs" | python3 -c '
import sys, json
try:
    d = json.load(sys.stdin)
    jobs = d.get("jobs") or []
except Exception as exc:
    print("FETCH-FAIL — non-JSON job inventory (%s); state UNKNOWN" % exc); raise SystemExit(4)

BAD = {"failure", "timed_out", "cancelled", "startup_failure"}
# A red blocking job is the actionable fact and outranks everything printed with it (#217/#477):
# exit 1 so a wrapper cannot read EARLY-RED as success.
red = [j for j in jobs if (j.get("conclusion") or "") in BAD]
for j in sorted(red, key=lambda j: j.get("startedAt") or ""):
    print("EARLY-RED", j["name"], j.get("conclusion"))

not_run = [j for j in jobs if (j.get("conclusion") or "skipped") == "skipped"]
for j in not_run:
    print("NOT-RUN", j["name"])

run_concl = d.get("conclusion") or ""
if run_concl in BAD:
    print("TERMINAL preserved: run %s" % run_concl)
elif run_concl:
    print("TERMINAL: run %s, %d job(s), %d red, %d not run"
          % (run_concl, len(jobs), len(red), len(not_run)))
else:
    print("IN-PROGRESS: %s, %d job(s)" % (d.get("status") or "-", len(jobs)))

raise SystemExit(1 if red or run_concl in BAD else (5 if not_run else 0))
'
