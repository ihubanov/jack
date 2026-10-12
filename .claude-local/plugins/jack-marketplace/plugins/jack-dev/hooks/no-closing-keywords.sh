#!/usr/bin/env bash
# PreToolUse (Bash): block authoring GitLab's AUTO-CLOSE trigger.
#
# GitLab's INSTANCE `issue_closing_pattern` is case-insensitive and matches ANYWHERE in an MR
# description, a commit message, or a merge-commit message. So prose like "...the architect's
# independent re-run is authoritative and closes #78/M5" auto-closed #78 (via !138) even though
# the author linked it correctly with "Relates to #78" — defeating architect-only closure (§10).
# The merge-commit template is NOT the cause (project merge_commit_template is unset); the
# instance pattern is. Until it is neutralised instance-side, this guard refuses a commit/MR
# command whose text carries a closing keyword + an issue ref, so the trigger can't be authored
# inline. (Text passed via `-F file` or `--data @file` isn't visible here — scrub those too.)
set -euo pipefail
input="$(cat)"
python3 - "$input" <<'PY'
import sys, json, re
try:
    data = json.loads(sys.argv[1])
except Exception:
    sys.exit(0)
if data.get('tool_name') != 'Bash':
    sys.exit(0)
cmd = str((data.get('tool_input') or {}).get('command', ''))
closing = re.search(r'(?i)\b(close[sd]?|closing|fix(?:e[sd]|ing)?|resolve[sd]?|resolving)\b\s*:?\s*#\d+', cmd)
authored = re.search(r'\bgit\s+(commit|merge)\b|merge_requests|glab\s+mr\s+create|gh\s+pr\s+create', cmd)
if closing and authored:
    print(json.dumps({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": (
            "no-closing-keywords: GitLab's instance closing pattern is case-insensitive and matches "
            "ANYWHERE, so a closing keyword + issue ref (even in prose) AUTO-CLOSES the issue and "
            "bypasses architect-only closure (#138 closed #78 exactly this way). Use 'Relates to #N' "
            "and never write close/fix/resolve + #N. If the text lives in a -F/@ file, scrub it there.")}}))
sys.exit(0)
PY
