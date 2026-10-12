#!/usr/bin/env bash
# PreToolUse guard — behavioral-oracle policy (plan §2.6):
#   BLOCK reading the reference source tree  |  ALLOW running the reference CLI.
#
# `--self-test` proves the guard still DENIES (plan §6.4.1: a check that has only ever been
# seen to pass is a claim, not a gate). It is run by the `clean-room-guard-selftest` CI job.
# It exists because this guard was found INERT on 2026-10-12 and nothing noticed: the
# session exported JACK_REFERENCE_TREE as ".../jack/../claude-local" and the comparison was a
# literal startswith(), so no real path ever matched. The guard had never been shown to fail.
set -euo pipefail

if [ "${1:-}" = "--self-test" ]; then
  HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
  TMP="$(mktemp -d)"; trap 'rm -rf "$TMP"' EXIT
  REFDIR="$TMP/tools/claude-local"; mkdir -p "$REFDIR" "$TMP/tools/jack"
  echo '{}' > "$REFDIR/package.json"
  fails=0
  # Each case runs the REAL script by absolute path with a REF we control, and asserts on
  # whether a deny came out. The unnormalized-REF case is the regression that was live.
  check() { # name expect ref payload
    local name="$1" expect="$2" ref="$3" payload="$4" out got
    out="$(printf '%s' "$payload" | JACK_REFERENCE_TREE="$ref" bash "$HERE/clean-room-guard.sh" || true)"
    if printf '%s' "$out" | grep -q '"permissionDecision": "deny"'; then got=deny; else got=allow; fi
    if [ "$got" = "$expect" ]; then
      echo "ok:   $name -> $got"
    else
      echo "FAIL: $name -> $got (expected $expect); output: ${out:-<empty>}" >&2
      fails=$((fails+1))
    fi
  }
  R="$TMP/tools/claude-local"
  U="$TMP/tools/jack/../claude-local"          # the shape that made the guard inert
  check "Read reference source (normalized REF)"   deny  "$R" "{\"tool_name\":\"Read\",\"tool_input\":{\"file_path\":\"$R/package.json\"}}"
  check "Read reference source (UNNORMALIZED REF)" deny  "$U" "{\"tool_name\":\"Read\",\"tool_input\":{\"file_path\":\"$R/package.json\"}}"
  check "Grep the reference source"                deny  "$R" "{\"tool_name\":\"Grep\",\"tool_input\":{\"pattern\":\"x\",\"path\":\"$R\"}}"
  check "cat the reference source via Bash"        deny  "$R" "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"cat $R/package.json\"}}"
  check "RUN the reference CLI via Bash"          allow  "$R" "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"$R/run.sh --version\"}}"
  check "Read a file outside the reference"       allow  "$R" "{\"tool_name\":\"Read\",\"tool_input\":{\"file_path\":\"$TMP/tools/jack/README.md\"}}"
  if [ "$fails" -ne 0 ]; then
    echo "SELF-TEST FAIL: $fails case(s) failed." >&2
    exit 1
  fi
  echo "SELF-TEST PASS: denies on reference reads (normalized AND unnormalized REF), allows running the CLI and reading outside the tree."
  exit 0
fi

REF="${JACK_REFERENCE_TREE:-/media/data/fun-noSync/tools/claude-local}"
input="$(cat)"
python3 - "$REF" "$input" <<'PY'
import sys, json, re, os
# Normalize BOTH sides. The caller used to hand this a path containing '..'; a literal
# startswith() against it matched nothing, which is how the guard went silently inert.
raw = sys.argv[1].rstrip('/')
ref = os.path.normpath(os.path.abspath(raw)).rstrip('/')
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
    if not isinstance(p, str) or not p:
        return False
    q = os.path.normpath(os.path.abspath(p))
    return q == ref or q.startswith(ref + os.sep)
# For substring checks over a command line we cannot normalize the user's text, so test
# BOTH spellings: the normalized tree and whatever shape the caller passed in.
refs = [r for r in dict.fromkeys([ref, raw]) if r]
def mentions(s):
    return any(r in s for r in refs)
if tool in ('Read', 'NotebookRead'):
    if under(str(ti.get('file_path', ''))):
        deny(f"Clean-room guard: reading {ref} is blocked (Anthropic-derived source). RUN the reference and capture behavior as a fixture instead — see the write-spec skill.")
if tool in ('Grep', 'Glob'):
    p = str(ti.get('path') or ti.get('file_path') or '')
    if under(p) or mentions(str(ti.get('pattern', ''))):
        deny("Clean-room guard: searching the reference source is blocked. Probe the running binary.")
if tool == 'Bash':
    cmd = str(ti.get('command', ''))
    if mentions(cmd):
        readers = r'(^|[|&;(]\s*|\s)(cat|bat|less|more|head|tail|sed|awk|grep|rg|ripgrep|vi|vim|nano|emacs|code|xxd|od|strings|diff|cmp|wc|sort|uniq|jq)\b'
        gitread = r'git\s+(-C\s+\S+\s+)?(log|show|diff|blame|grep|ls-files|cat-file|archive)'
        alt = '|'.join(re.escape(r) for r in refs)
        srcpath = r'(' + alt + r')/\S+\.(ts|tsx|js|json|md|jsonl|yaml|yml)(\s|$|["\x27;|&])'
        is_read = bool(re.search(readers, cmd)) or bool(re.search(gitread, cmd)) or bool(re.search(srcpath, cmd))
        is_run = bool(re.search(r'(' + alt + r')/(run\.sh|run\.ps1|run\.bat|dist/cli\.mjs)', cmd))
        if is_read and not is_run:
            deny("Clean-room guard: this command reads the reference source tree, which is blocked. RUN the reference CLI (e.g. probe-reference.sh --version) and capture behavior instead. See plan §2.6.")
sys.exit(0)
PY
