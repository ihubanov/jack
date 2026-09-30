#!/usr/bin/env bash
# Scheduled: print a board roll-up (used by the standup task). Needs GITLAB_TOKEN + GITLAB_PROJECT.
set -euo pipefail
: "${GITLAB_TOKEN:?set GITLAB_TOKEN}"
: "${GITLAB_PROJECT:=dreamteam%2Fjack}"
API="${GITLAB_API:-https://gl-dcnf-rwn.infosec-consult.com/api/v4}"
curl -sk -H "PRIVATE-TOKEN: $GITLAB_TOKEN" "$API/projects/$GITLAB_PROJECT/issues?state=opened&per_page=100" \
  | python3 -c 'import sys,json;d=json.load(sys.stdin);[print(i["iid"], i["milestone"]["title"] if i.get("milestone") else "-", "|", i["labels"], "|", i["title"]) for i in d]'
