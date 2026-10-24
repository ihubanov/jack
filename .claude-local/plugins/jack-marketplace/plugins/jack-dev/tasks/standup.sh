#!/usr/bin/env bash
# Scheduled: print a board roll-up (used by the standup task). Needs GITLAB_TOKEN + GITLAB_PROJECT.
set -euo pipefail
: "${GITLAB_TOKEN:?set GITLAB_TOKEN}"
: "${GITLAB_PROJECT:=dreamteam%2Fjack}"
API="${GITLAB_API:-https://gl-dcnf-rwn.infosec-consult.com/api/v4}"
# Never put the token on the curl command line (visible in the process list):
# write a mode-600 config for -K and remove it on exit.
cfg="$(mktemp)"; chmod 600 "$cfg"; trap 'rm -f "$cfg"' EXIT
printf 'header = "PRIVATE-TOKEN: %s"\n' "$GITLAB_TOKEN" > "$cfg"
curl -sk -K "$cfg" "$API/projects/$GITLAB_PROJECT/issues?state=opened&per_page=100" \
  | python3 -c 'import sys,json;d=json.load(sys.stdin);[print(i["iid"], i["milestone"]["title"] if i.get("milestone") else "-", "|", i["labels"], "|", i["title"]) for i in d]'
