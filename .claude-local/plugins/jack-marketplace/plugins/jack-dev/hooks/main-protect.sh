#!/usr/bin/env bash
# PreToolUse guard: never commit/push to main from a dev session. Use a branch + MR.
set -euo pipefail
input="$(cat)"
python3 - "$input" <<'PY'
import sys, json, re, subprocess
try:
    data = json.loads(sys.argv[1])
except Exception:
    sys.exit(0)
if data.get('tool_name') != 'Bash':
    sys.exit(0)
cmd = str((data.get('tool_input') or {}).get('command', ''))
def deny(r):
    print(json.dumps({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": r}}))
    sys.exit(0)
def branch():
    try:
        return subprocess.check_output(['git', 'rev-parse', '--abbrev-ref', 'HEAD'], text=True).strip()
    except Exception:
        return ''
if re.search(r'\bgit\s+push\b', cmd):
    if re.search(r'\b(main|master)\b', cmd) or '--all' in cmd or '--mirror' in cmd:
        deny("main-protect: refusing to push to main/master. Push a feature branch and open an MR.")
    if branch() in ('main', 'master'):
        deny("main-protect: you are on main. Switch to a feature branch before pushing.")
if re.search(r'\bgit\s+commit\b', cmd) and branch() in ('main', 'master'):
    deny("main-protect: do not commit directly to main. Work on a feature branch; the Architect merges.")
sys.exit(0)
PY
