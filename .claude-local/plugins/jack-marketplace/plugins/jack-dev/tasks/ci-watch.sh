#!/usr/bin/env bash
# Scheduled: report the latest pipeline status so a red build is surfaced without polling by hand.
#
# #477: reporting the pipeline STATUS is not enough. A blocking job can fail early while the
# pipeline stays `running` for another 15-20 minutes, and the status line says nothing (measured:
# p8501 `164366 feature-tui` red at 12:53:59Z, pipeline not `failed` until 13:10:14Z). So after the
# status line this task now reads the pipeline's JOB inventory through `ops/ci-watch.py`, which
# emits the EARLY-RED the moment a blocking job goes red.
#
# Never put the token on the curl command line (visible in the process list): write a mode-600
# config for -K and remove it on exit. `ops/ci-watch.py` does the same for its own requests.
set -euo pipefail
: "${GITLAB_TOKEN:?set GITLAB_TOKEN}"
: "${GITLAB_PROJECT:=13}"
# The internal host is NEVER baked in here (#106): resolve it the way every ops tool does, and
# refuse loudly rather than guess a base.
API="${GITLAB_API:-${CI_API_V4_URL:-}}"
case "$API" in
  "") echo "ci-watch: GITLAB_API / CI_API_V4_URL is unset — refusing to guess an API base" >&2; exit 2 ;;
  *example.com*) echo "ci-watch: $API is the #106 placeholder — refusing to use it" >&2; exit 2 ;;
esac
API="${API%/}"

REPO="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel 2>/dev/null || true)"
[ -n "$REPO" ] || { echo "ci-watch: cannot locate the repo root — refusing to guess" >&2; exit 2; }
WATCH="$REPO/ops/ci-watch.py"
[ -r "$WATCH" ] || { echo "ci-watch: $WATCH is missing — cannot read the job inventory" >&2; exit 2; }

cfg="$(mktemp)"; chmod 600 "$cfg"; trap 'rm -f "$cfg"' EXIT
printf 'header = "PRIVATE-TOKEN: %s"\n' "$GITLAB_TOKEN" > "$cfg"

# 1. The latest pipeline status (the original behaviour, kept).
latest="$(curl -sk -K "$cfg" "$API/projects/$GITLAB_PROJECT/pipelines?per_page=5")" || {
  echo "FETCH-FAIL — cannot list pipelines for project $GITLAB_PROJECT; state UNKNOWN" >&2; exit 4; }
[ -n "$latest" ] || { echo "FETCH-FAIL — empty pipeline list; state UNKNOWN" >&2; exit 4; }
printf '%s' "$latest" | python3 -c '
import sys, json
try:
    d = json.load(sys.stdin)
    assert isinstance(d, list) and d
except Exception as exc:
    print("FETCH-FAIL — non-JSON / empty pipeline list (%s); state UNKNOWN" % exc); raise SystemExit(4)
for p in d:
    print(p["id"], p["status"], p["ref"], p["created_at"])
'

# 2. The job inventory of the newest pipeline: the early red the status line hides (#477).
head_id="$(printf '%s' "$latest" | python3 -c 'import sys,json;print(json.load(sys.stdin)[0]["id"])')"
exec python3 "$WATCH" --project "$GITLAB_PROJECT" --pipeline "$head_id" --once
