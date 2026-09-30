#!/usr/bin/env bash
# PreToolUse guard: deny any access to the reference source tree.
# The reference tree is the claude-local fork — Jack is implemented from specs + fixtures only.
set -euo pipefail
REF="${JACK_REFERENCE_TREE:-/media/data/fun-noSync/tools/claude-local}"
python3 - "$REF" <<'PY'
import sys, json
ref = sys.argv[1]
raw = sys.stdin.read()
try:
    data = json.loads(raw)
except Exception:
    sys.exit(0)
tool = data.get('tool_name', '')
ti = data.get('tool_input', {}) or {}
def deny(reason):
    print(json.dumps({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": reason}}))
    sys.exit(0)
if tool in ('Read', 'Grep', 'Glob', 'NotebookRead'):
    p = str(ti.get('file_path') or ti.get('path') or ti.get('pattern') or '')
    if ref in p:
        deny(f"Clean-room guard: reading the reference tree ({ref}) is blocked. "
             f"Implement from docs/spec/ and conformance/fixtures/ only — ask jack-spec on the bus.")
if tool == 'Bash':
    cmd = str(ti.get('command', ''))
    if ref in cmd:
        deny(f"Clean-room guard: this command touches the reference tree ({ref}), which is not allowed.")
sys.exit(0)
PY
