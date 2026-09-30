#!/usr/bin/env bash
# Scheduled: report the latest pipeline status so a red build is surfaced without polling by hand.
set -euo pipefail
: "${GITLAB_TOKEN:?set GITLAB_TOKEN}"
: "${GITLAB_PROJECT:=dreamteam%2Fjack}"
API="${GITLAB_API:-https://gl-dcnf-rwn.infosec-consult.com/api/v4}"
curl -sk -H "PRIVATE-TOKEN: $GITLAB_TOKEN" "$API/projects/$GITLAB_PROJECT/pipelines?per_page=5" \
  | python3 -c 'import sys,json;d=json.load(sys.stdin);[print(p["id"], p["status"], p["ref"], p["created_at"]) for p in d]'
