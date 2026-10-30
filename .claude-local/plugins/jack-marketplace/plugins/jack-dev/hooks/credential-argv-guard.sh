#!/usr/bin/env bash
# PreToolUse (Bash): keep a credential OFF the command line.
#
# Observed in lane J2 on 2026-10-30 (#389, filed as #401): a poll script ran `git credential
# fill`, kept the password in a shell variable, and passed it as `curl -H "PRIVATE-TOKEN: …"`.
# That header is argv — the process list showed the secret to every local user on every call.
# The fleet's safe wrapper (`curl -K <0600 cfg>`, header lives in the file) was available and
# unused. #388 gave this hook seam the power to BLOCK, so this guard now refuses the shape.
#
# DENY:  `git credential fill|approve|store` (resolves a secret into shell text)
#        a token-bearing header on argv (`PRIVATE-TOKEN:`, `Authorization: Bearer|Basic`)
#        a token in a query string (`private_token=`, `access_token=`)
#        curl/wget basic auth on argv (`-u user:pass`, `--user=user:pass`)
# ALLOW: `curl -K <cfg>` (the safe wrapper), any command without one of the shapes above.
#
# Scope, stated honestly: this inspects the command STRING. A payload hidden behind
# `--data @file` / `-F @file`, or a variable that was resolved earlier, is not visible here.
# The guard is a speed bump for the observed mistake; the 0600 `-K` config is the control.
#
# `--self-test` proves the denial fires AND that ordinary commands pass — a guard only ever
# seen to allow is not a guard (plan §6.4.1). The CI real-turn witness is
# `the_shipped_credential_guard_refuses_credential_argv_in_a_real_turn`
# (`crates/jack-core/src/hooks.rs`), which replays `conformance/fixtures/hooks/credential-argv-guard.json`
# through the shipped plugin root and asserts the tool runner was never reached.
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

if [ "${1:-}" = "--self-test" ]; then
  fails=0
  check() { # name expect command
    local name="$1" expect="$2" cmd="$3" payload out got
    payload="$(python3 -c 'import json,sys; print(json.dumps({"tool_name":"Bash","tool_input":{"command":sys.argv[1]}}))' "$cmd")"
    out="$(printf '%s' "$payload" | bash "$HERE/credential-argv-guard.sh" || true)"
    if printf '%s' "$out" | grep -q '"permissionDecision": "deny"'; then got=deny; else got=allow; fi
    if [ "$got" = "$expect" ]; then
      echo "  ok   $name ($got)"
    else
      echo "  FAIL $name: expected $expect, got $got; output: ${out:-<empty>}" >&2
      fails=$((fails+1))
    fi
  }
  check "git credential fill"            deny  "git credential fill"
  check "git credential approve"         deny  "git credential approve"
  check "PRIVATE-TOKEN header"           deny  "curl -s -H 'PRIVATE-TOKEN: abc123' https://gl/x"
  check "Authorization Bearer"           deny  "curl -H 'Authorization: Bearer abc123' https://x"
  check "Authorization Basic"            deny  "curl -H 'Authorization: Basic YWxpY2U6cHc=' https://x"
  check "private_token query"            deny  "curl https://gl/x?private_token=abc123"
  check "curl -u user:pass"              deny  "curl -u alice:s3cret https://x"
  check "curl --user=user:pass"          deny  "curl --user=alice:s3cret https://x"
  check "safe curl -K config"            allow "curl -s -K /tmp/jack.cfg https://gl/x"
  check "plain git status"               allow "git status"
  check "word without the header colon"  allow "grep -c PRIVATE-TOKEN NOTES.md"
  check "sort -u on a colon path"        allow "sort -u /tmp/a:b"
  check "curl POST to the API via -K"    allow "curl -s -K /tmp/jack.cfg -X POST https://gl/x"
  if [ "$fails" = 0 ]; then
    echo "credential-argv-guard: self-test OK (denies credential argv AND allows safe argv)"
    exit 0
  fi
  echo "credential-argv-guard: SELF-TEST FAILED ($fails case(s))" >&2
  exit 1
fi

input="$(cat)"
python3 - "$input" <<'PY'
import sys, json, re

try:
    data = json.loads(sys.argv[1])
except Exception:
    sys.exit(0)
if data.get('tool_name') != 'Bash':
    sys.exit(0)
cmd = str((data.get('tool_input') or {}).get('command', '') or '')
low = cmd.lower()

def deny(reason):
    print(json.dumps({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": reason}}))
    sys.exit(0)

# 1. Resolving a credential into shell text. `fill` is the observed call; `approve`/`store`
#    write one back. All three mean a secret is about to live in a variable that can be printed.
if re.search(r'\bgit\s+credential\s+(fill|approve|store)\b', low):
    deny("credential-guard: `git credential fill` resolves a secret into shell text; the next "
         "line can put it on a command line. Do not read the credential at all — put the "
         "header in a 0600 curl -K config file and pass only the config's PATH (fleet safe "
         "wrapper). Never echo or interpolate the secret. (#401)")

# 2. A token-bearing header on argv: visible in `ps` to every local user, on every call.
if re.search(r'private-token\s*:', low) or \
   re.search(r'authorization\s*:\s*(bearer|basic|token)\b', low):
    deny("credential-guard: a token-bearing header is on the command line, so it is visible to "
         "every local user in the process list. Write the header into a 0600 curl -K config and "
         "pass only the config's PATH. Never put a GitLab token on argv. (#401)")

# 3. A token in a URL query string — same exposure, one character away from the header form.
if re.search(r'\b(private_token|access_token)\s*=', low):
    deny("credential-guard: a token is in the URL/query string on the command line (visible in "
         "the process list). Use a 0600 curl -K config with the token in a header, and pass only "
         "the config's PATH. (#401)")

# 4. curl/wget basic auth on argv (`-u user:pass`). Scoped to curl/wget so `sort -u a:b` and
#    other `-u` flags do not false-positive.
if re.search(r'\b(curl|wget)\b', low) and \
   re.search(r'(^|\s)(-u|--user)(\s+|=)[^\s:]+:[^\s]+', low):
    deny("credential-guard: HTTP basic-auth credentials are on the command line (visible in the "
         "process list). Put them in a 0600 netrc or a curl -K config and pass only its PATH. "
         "(#401)")

sys.exit(0)
PY
