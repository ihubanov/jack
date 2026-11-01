#!/usr/bin/env bash
# PreToolUse guard — behavioral-oracle policy: lanes consume CAPTURED FIXTURES ONLY.
#   DENY reading the reference source tree  |  DENY running the reference CLI.
#
# History: this guard was found INERT on 2026-10-12 — the session exported
# JACK_REFERENCE_TREE as ".../jack/../claude-local" and the comparison was a literal
# startswith(), so no real path ever matched and the guard had never been shown to fail.
# It was then a "read-blocked, run-allowed" guard: lanes were allowed to RUN the reference
# CLI (via tasks/probe-reference.sh) to capture behavior. A lane then launched the reference
# ~29 times because running it was permitted. Policy changed (issue #439): a lane never runs
# the reference in any shape; if a capture is missing, it asks the supervisor.
#
# `--self-test` proves the guard still DENIES (plan §6.4.1: a check that has only ever been
# seen to pass is a claim, not a gate). It is run by the `clean-room-guard-selftest` CI job.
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

  # --- reads of the reference source: still denied, for every shape ---
  check "Read reference source (normalized REF)"   deny  "$R" "{\"tool_name\":\"Read\",\"tool_input\":{\"file_path\":\"$R/package.json\"}}"
  check "Read reference source (UNNORMALIZED REF)" deny  "$U" "{\"tool_name\":\"Read\",\"tool_input\":{\"file_path\":\"$R/package.json\"}}"
  check "Grep the reference source"                deny  "$R" "{\"tool_name\":\"Grep\",\"tool_input\":{\"pattern\":\"x\",\"path\":\"$R\"}}"
  check "cat the reference source via Bash"        deny  "$R" "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"cat $R/package.json\"}}"

  # --- running the reference: denied in every shape (issue #439) ---
  check "direct run.sh launch"                     deny  "$R" "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"$R/run.sh --version\"}}"
  check "built dist/cli.mjs launch"                deny  "$R" "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"$R/dist/cli.mjs --version\"}}"
  check "built dist/cli launch"                    deny  "$R" "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"$R/dist/cli --version\"}}"
  check "probe-reference.sh by name (no path)"     deny  "$R" "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"probe-reference.sh --version\"}}"
  check "relocated wrapper path"                   deny  "$R" "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"bash .claude-local/capture/probe-reference.sh --version\"}}"
  check "env-sourced JACK_REFERENCE_TREE"          deny  "$R" "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"env JACK_REFERENCE_TREE=$R $R/run.sh --version\"}}"
  check "bash -c indirect launch"                  deny  "$R" "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"bash -c 'exec $R/run.sh --version'\"}}"
  check "sh -c indirect launch"                    deny  "$R" "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"sh -c \\\"$R/run.sh --version\\\"\"}}"
  check "heredoc-fed shell launch"                 deny  "$R" "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"bash <<'EOF'\n$R/run.sh --version\nEOF\"}}"
  check "command substitution builds the path"     deny  "$R" "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"X=\$($R/run.sh --version); echo \$X\"}}"
  check "exec launch"                              deny  "$R" "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"exec $R/run.sh --version\"}}"
  check "nohup launch"                             deny  "$R" "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"nohup $R/run.sh --version\"}}"
  check "xargs launch"                             deny  "$R" "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"echo --version | xargs $R/run.sh\"}}"
  check "find -exec launch"                        deny  "$R" "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"find /tmp -name x -exec $R/run.sh {} +\"}}"
  check "assign then \$X launch"                   deny  "$R" "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"X=$R/dist/cli; \$X --version\"}}"
  check "bare \$VAR/run.sh (path assembled)"       deny  "$R" "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"\$REF/run.sh --version\"}}"
  check "bare \$JACK_REFERENCE_TREE/run.sh"        deny  "$R" "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"\$JACK_REFERENCE_TREE/run.sh --version\"}}"
  check "session launcher (indirect, execs ref)"   deny  "$R" "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"./run-jack-session.sh jack-core\"}}"

  # --- planted negatives: ordinary commands must stay green ---
  check "benign ls"                                allow "$R" "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"ls -la\"}}"
  check "benign git status"                        allow "$R" "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"git status --short\"}}"
  check "Read a file outside the reference"        allow "$R" "{\"tool_name\":\"Read\",\"tool_input\":{\"file_path\":\"$TMP/tools/jack/README.md\"}}"

  # The refusal must name the new policy (captured fixtures only / ask the supervisor).
  _msg_out="$(printf '%s' "{\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"$R/run.sh --version\"}}" | JACK_REFERENCE_TREE="$R" bash "$HERE/clean-room-guard.sh" || true)"
  if printf '%s' "$_msg_out" | grep -q 'ask the supervisor'; then
    echo "ok:   refusal message names the supervisor"
  else
    echo "FAIL: refusal message missing 'ask the supervisor'; output: ${_msg_out:-<empty>}" >&2
    fails=$((fails+1))
  fi

  if [ "$fails" -ne 0 ]; then
    echo "SELF-TEST FAIL: $fails case(s) failed." >&2
    exit 1
  fi
  echo "SELF-TEST PASS: denies reference READS and LAUNCHES in every probed shape, allows ordinary commands, and names the supervisor in the refusal."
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

MSG = ("Clean-room guard: lanes consume captured fixtures only — running or reading the "
       "reference CLI or source tree is blocked. If a capture is missing, ask the supervisor.")

def deny():
    print(json.dumps({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": MSG}}))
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
        deny()

if tool in ('Grep', 'Glob'):
    p = str(ti.get('path') or ti.get('file_path') or '')
    if under(p) or mentions(str(ti.get('pattern', ''))):
        deny()

if tool == 'Bash':
    cmd = str(ti.get('command', ''))
    # 1. Any literal mention of the reference tree is a read OR a launch — both forbidden.
    if mentions(cmd):
        deny()
    # 2. Path-independent launch signatures. These catch shapes where the tree path never
    #    appears verbatim: env-sourced or variable-assembled invocations, the plugin wrapper,
    #    the pin variable, the session launcher (which execs the reference), and the real
    #    launcher / built-entry basenames reached through a variable or the tree's own dir name.
    launch = [
        r'probe-reference\.sh',
        r'\bJACK_REFERENCE_TREE\b',
        r'\bJACK_REF\b',
        r'\bCLAUDE_LOCAL_RUN\b',
        r'run-jack-session\.sh',
        r'claude-local/(run\.(sh|ps1|bat)|dist/cli)',
        r'dist/cli\.mjs',
        r'\$\{?[A-Za-z_][A-Za-z0-9_]*\}?/(run\.sh|dist/cli)',
    ]
    if any(re.search(pat, cmd) for pat in launch):
        deny()
sys.exit(0)
PY
