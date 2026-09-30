#!/usr/bin/env bash
# PostToolUse nudge: when Rust is written, remind about the provenance log.
set -euo pipefail
input="$(cat)"
python3 - "$input" <<'PY'
import sys, json
try:
    data = json.loads(sys.argv[1])
except Exception:
    sys.exit(0)
p = str((data.get('tool_input') or {}).get('file_path', ''))
if p.endswith('.rs') or '/src/' in p:
    print(json.dumps({"hookSpecificOutput": {
        "hookEventName": "PostToolUse",
        "additionalContext": "Reminder: log the OBSERVATION that established this behavior in docs/provenance.md — never cite the reference source."}}))
sys.exit(0)
PY
