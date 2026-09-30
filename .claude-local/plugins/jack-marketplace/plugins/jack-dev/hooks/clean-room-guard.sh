#!/usr/bin/env bash
# PreToolUse guard — enforces the behavioral-oracle policy (plan §2.6):
#   BLOCK reading the reference source tree  |  ALLOW running the reference CLI.
# The reference tree is a de-minified bundle of Anthropic's proprietary CLI; reading it to
# implement Jack would make Jack a derivative. Observing its behavior is fine.
set -euo pipefail
REF="${JACK_REFERENCE_TREE:-/media/data/fun-noSync/tools/claude-local}"
python3 - "$REF" <<'PY'
import sys, json, re
ref = sys.argv[1].rstrip('/')
try:
    data = json.loads(sys.stdin.read())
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

# Direct file access ----------------------------------------------------------
if tool in ('Read', 'NotebookRead'):
    if under(str(ti.get('file_path', ''))):
        deny(f"Clean-room guard: reading {ref} is blocked (Anthropic-derived source). "
             f"RUN the reference and capture its behavior as a fixture instead — see the write-spec skill.")

if tool in ('Grep', 'Glob'):
    p = str(ti.get('path') or ti.get('file_path') or '')
    if under(p) or ref in str(ti.get('pattern', '')):
        deny("Clean-room guard: searching the reference source is blocked. Probe the running binary.")

# Shell -----------------------------------------------------------------------
if tool == 'Bash':
    cmd = str(ti.get('command', ''))
    if ref in cmd:
        # Signals that the command READS files rather than EXECUTES the CLI.
        readers = r'(^|[|&;(]\s*|\s)(cat|bat|less|more|head|tail|sed|awk|grep|rg|ripgrep|' \
                  r'vi|vim|nano|emacs|code|xxd|od|strings|diff|cmp|wc|sort|uniq|jq|python3?|node\s+-e)\b'
        gitread = r'git\s+(-C\s+\S+\s+)?(log|show|diff|blame|grep|ls-files|cat-file|archive)'
        srcpath = re.escape(ref) + r'/\S+\.(ts|tsx|js|json|md|jsonl|yaml|yml|sh)\b(?!\s*$)'
        is_read = bool(re.search(readers, cmd)) or bool(re.search(gitread, cmd)) or bool(re.search(srcpath, cmd))
        # Explicit allow: executing the CLI entrypoints even though the path is under ref.
        is_run = bool(re.search(re.escape(ref) + r'/(run\.sh|run\.ps1|run\.bat)', cmd)) or \
                 bool(re.search(re.escape(ref) + r'/dist/cli\.mjs', cmd))
        if is_read and not is_run:
            deny("Clean-room guard: this command reads the reference source tree, which is blocked. "
                 "RUN the reference CLI (e.g. `probe-reference.sh --version`) and capture behavior instead. "
                 "See the clean-room policy in plan §2.6.")
        # otherwise: executing the reference is allowed (the behavioral oracle).
sys.exit(0)
PY
