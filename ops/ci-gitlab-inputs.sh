#!/usr/bin/env bash
# Refuse to run a GitLab-API job with no GitLab API to talk to — unless the caller asked to skip
# quietly instead (#709 item 4).
#
# WHY THIS EXISTS: the scripts in internal.yml are GitLab's, verbatim, and several of them call the
# still-live GitLab API to publish packages and to read gate verdicts. On GitHub those inputs
# arrive as repo VARIABLES and SECRETS (CI_API_V4_URL, CI_PROJECT_ID, GITLAB_JOB_TOKEN,
# BOARD_SYNC_TOKEN). A runner that has the code but not those settings would otherwise fail deep
# inside a script on a confusing curl error, or on an empty URL interpolated into a request.
#
# TWO MODES, and the difference matters:
#   default   exit 1 with a message naming what is missing. For a job whose whole PURPOSE is the
#             API (gate-verdict, publish-route-probe), a silent skip would hide a real regression.
#   --skip    print `export JACK_GITLAB_SKIP=1` and exit 0. For a job whose API use is incidental
#             to work it can still do (board-sync, and publish's tag upload), the job runs its own
#             checks and then stands down at the API call, reporting that it did.
#
# HOW THE CALLER RECEIVES THE VERDICT: human messages go to STDERR and the single assignment goes
# to STDOUT, so the caller can `eval "$(… --skip …)"` and have the variable in ITS OWN shell.
# $GITHUB_ENV is NOT usable for this — it only reaches LATER steps, and the very check that reads
# the flag is in the same step. It is still appended as well, so a later step sees it too.

set -eu

skip=0
if [ "${1:-}" = "--skip" ]; then
    skip=1
    shift
fi
# $1 is a human name for the job, used only in the message.
job="${1:-this job}"
shift || true

missing=''
for var in "$@"; do
    if [ -z "$(eval "printf '%s' \"\${$var:-}\"")" ]; then
        missing="$missing $var"
    fi
done

if [ -z "$missing" ]; then
    echo "gitlab-input: ${job} has every GitLab input it needs" >&2
    exit 0
fi

if [ "$skip" = 1 ]; then
    echo "JACK_GITLAB_SKIP=1" >>"${GITHUB_ENV:-/dev/null}"
    echo "gitlab-input: ${job} is missing${missing} — its GitLab API work SKIPS, the rest still runs" >&2
    printf 'export JACK_GITLAB_SKIP=1\n'
    exit 0
fi

{
    echo "gitlab-input: ${job} is missing${missing}, which the GitLab API needs."
    echo "  Set them as repo variables / secrets (see the header of internal.yml)."
} >&2
exit 1
