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
#        reading a stored credential back out: `glab config get token`, `gh auth token`,
#        `glab|gh auth status --show-token` (or `-t`) — matched through chains/wrappers
#        turning on shell xtrace: `bash|sh|zsh|dash|ksh -x` (a short-flag cluster containing x),
#        `set -x`, `set -o xtrace` — xtrace prints each EXPANDED command, so any helper that
#        holds a secret in a variable leaks it to the transcript/stderr (#430)
# ALLOW: `curl -K <cfg>` (the safe wrapper), ordinary `glab`/`gh` calls, any command without
#        one of the shapes above.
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
  # #430: reading a stored credential back out prints it into the transcript. Deny the exact
  # subcommands (and the same text behind a wrapper), keep ordinary glab/gh calls allowed.
  check "glab config get token"          deny  "glab config get token"
  check "glab config get token wrapped"  deny  "bash -lc 'glab config get token'"
  check "glab config get token env/timeout" deny "env GITLAB_HOST=gl timeout 10 glab config get token"
  check "glab auth status --show-token"  deny  "glab auth status --show-token"
  check "gh auth token"                  deny  "gh auth token"
  check "gh auth token under sudo"       deny  "sudo -E gh auth token"
  check "gh auth status -t"              deny  "gh auth status -t"
  check "ordinary glab mr list"          allow "glab mr list"
  check "ordinary gh pr view"            allow "gh pr view 123"
  check "glab auth status (masked)"      allow "glab auth status"
  check "gh auth status (masked)"        allow "gh auth status"
  check "glab config get ordinary key"   allow "glab config get editor"
  # #430: xtrace prints every EXPANDED command, so a helper holding a secret in a variable leaks
  # it. Deny xtrace at command position (following wrappers and a nested `-c` string), and keep
  # the disable form and ordinary shell invocations allowed.
  check "bash -x helper"                 deny  "bash -x ops/helper.sh"
  check "bash -ex helper"                deny  "bash -ex ops/helper.sh"
  check "sh -x helper"                   deny  "sh -x ops/helper.sh"
  check "set -x then helper"             deny  "set -x; ops/helper.sh"
  check "set -o xtrace"                  deny  "set -o xtrace; ops/helper.sh"
  check "set -euxo pipefail"             deny  "set -euxo pipefail; ops/helper.sh"
  check "nested bash -c set -x"          deny  "bash -lc 'set -x; ops/helper.sh'"
  check "xtrace behind sudo"             deny  "sudo bash -x ops/helper.sh"
  check "bash without xtrace"            allow "bash ops/helper.sh"
  check "bash -lc ordinary"              allow "bash -lc 'glab mr list'"
  check "set +x disables xtrace"         allow "set +x; ops/helper.sh"
  check "set -euo pipefail"              allow "set -euo pipefail; ops/helper.sh"
  check "a note mentioning set -x"       allow "git commit -m 'do not use set -x here'"
  check "echoing the words bash -x"      allow "echo bash -x"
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

SHELLS = {'bash', 'sh', 'zsh', 'dash', 'ksh'}
WRAPPERS = {'env', 'sudo', 'time', 'nohup', 'command', 'exec', 'builtin', 'nice', 'stdbuf', 'timeout'}

def _strip(tok):
    return tok.strip('"\'')

def _command_position(tokens):
    """Index of the command word after variable assignments and wrapper prefixes, or None."""
    i = 0
    n = len(tokens)
    while i < n:
        tok = _strip(tokens[i])
        if re.match(r'^[A-Za-z_][A-Za-z0-9_]*=', tok):
            i += 1
            continue
        if tok in WRAPPERS:
            i += 1
            while i < n and _strip(tokens[i]).startswith('-'):
                i += 1
            if tok == 'timeout' and i < n:
                i += 1  # the timeout operand
            continue
        return i
    return None

def xtrace_enabled(cmd):
    """True when a shell in COMMAND POSITION is asked to trace, or `set` enables xtrace.

    Command-position parsing (not a whole-string search) is what keeps a commit message that
    merely SPEAKS the words `set -x` or `bash -x` from being refused, while the real xtrace — even
    behind `sudo`/`env`/`timeout` or inside a `bash -lc '…'` string — is caught.
    """
    for seg in re.split(r'[;&|\n]+', cmd):
        tokens = seg.split()
        i = _command_position(tokens)
        if i is None or i >= len(tokens):
            continue
        word = _strip(tokens[i])
        args = [_strip(a) for a in tokens[i + 1:]]
        if word in SHELLS:
            for a in args:
                # a short-flag cluster that contains x: -x, -ex, -xe, -eux, -lxc
                if re.match(r'^-[A-Za-z]+$', a) and 'x' in a:
                    return True
            for k, a in enumerate(args):
                if a == '-o' and k + 1 < len(args) and args[k + 1] == 'xtrace':
                    return True
                # a nested command string after -c (or a cluster ending in c): re-scan it
                if re.match(r'^-[A-Za-z]*c$', a):
                    inner = ' '.join(args[k + 1:])
                    if xtrace_enabled(inner):
                        return True
        elif word == 'set':
            for k, a in enumerate(args):
                if re.match(r'^-[A-Za-z]*x', a):
                    return True
                if a == '-o' and k + 1 < len(args) and args[k + 1] == 'xtrace':
                    return True
    return False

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

# 5. Reading a stored credential back out of a CLI's own store — it lands in the transcript.
#    `glab config get token` prints the token value; `gh auth token` prints it; both
#    `auth status --show-token` (or its `-t` short form) print it. Each pattern is anchored to
#    the tool + subcommand + key/flag — NEVER a bare `\bglab\b`/`\bgh\b`, which would swallow
#    ordinary calls (`glab mr list`, `gh pr view`). The match runs over the whole command string,
#    so a wrapper (`bash -lc '…'`, `env X=1 …`, `timeout 10 …`, `sudo …`) is covered without
#    tokenizing: the inner subcommand text is still a substring of the string.
if re.search(r'\bglab\s+config\s+get\b[^\n]*?\btoken\b', low) or \
   re.search(r'\bgh\s+auth\s+token\b', low) or \
   re.search(r'\b(?:glab|gh)\s+auth\s+status\b[^\n]*?(?:--show-token|\s-t\b)', low):
    deny("credential-guard: this command prints a stored credential into the transcript "
         "(`glab config get token`, `gh auth token`, `auth status --show-token`). Do not read "
         "the secret — the fleet wrapper keeps it in a 0600 curl -K config and passes only the "
         "config's PATH. Never echo or print it. (#430)")

# 6. Shell xtrace. `bash -x` / `set -x` / `set -o xtrace` print EVERY expanded command, so a
#    helper that holds a secret in a variable prints the secret itself instead of `$var`. This is
#    matched at command position (following wrappers and a nested `-c` string) so a commit message
#    that merely speaks the words is not refused. `set +x` (disabling) is allowed.
if xtrace_enabled(cmd):
    deny("credential-guard: shell xtrace (`bash -x`, `set -x`, `set -o xtrace`) prints every "
         "EXPANDED command, so a secret held in a variable — e.g. the token a helper resolved — "
         "is written to the transcript and stderr. Do not trace a secret-holding helper; keep the "
         "secret in a 0600 curl -K config and pass only the config's PATH. (#430)")

sys.exit(0)
PY
