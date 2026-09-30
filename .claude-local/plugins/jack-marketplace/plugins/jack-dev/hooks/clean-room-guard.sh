#!/usr/bin/env bash
# PreToolUse guard — behavioral-oracle policy (plan §2.6):
#   BLOCK reading the reference source tree  |  ALLOW running the reference CLI.
set -euo pipefail
REF="${JACK_REFERENCE_TREE:-/media/data/fun-noSync/tools/claude-local}"
input="$(cat)"
python3 - "$REF" "$input" <<'PY'
import sys, json, re
ref = sys.argv[1].rstrip('/')
try:
    data = json.loads(sys.argv[2])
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
def under(p):
    return isinstance(p, str) and p.startswith(ref)
if tool in ('Read', 'NotebookRead'):
    if under(str(ti.get('file_path', ''))):
        deny(f"Clean-room guard: reading {ref} is blocked (Anthropic-derived source). RUN the reference and capture behavior as a fixture instead — see the write-spec skill.")
if tool in ('Grep', 'Glob'):
    p = str(ti.get('path') or ti.get('file_path') or '')
    if under(p) or ref in str(ti.get('pattern', '')):
        deny("Clean-room guard: searching the reference source is blocked. Probe the running binary.")
if tool == 'Bash':
    cmd = str(ti.get('command', ''))
    if ref in cmd:
        readers = r'(^|[|&;(]\s*|\s)(cat|bat|less|more|head|tail|sed|awk|grep|rg|ripgrep|vi|vim|nano|emacs|code|xxd|od|strings|diff|cmp|wc|sort|uniq|jq)\b'
        gitread = r'git\s+(-C\s+\S+\s+)?(log|show|diff|blame|grep|ls-files|cat-file|archive)'
        srcpath = re.escape(ref) + r'/\S+\.(ts|tsx|js|json|md|jsonl|yaml|yml)(\s|$|["\x27;|&])'
        is_read = bool(re.search(readers, cmd)) or bool(re.search(gitread, cmd)) or bool(re.search(srcpath, cmd))
        is_run = bool(re.search(re.escape(ref) + r'/(run\.sh|run\.ps1|run\.bat|dist/cli\.mjs)', cmd))
        if is_read and not is_run:
            deny("Clean-room guard: this command reads the reference source tree, which is blocked. RUN the reference CLI (e.g. probe-reference.sh --version) and capture behavior instead. See plan §2.6.")
sys.exit(0)
PY
