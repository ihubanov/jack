#!/usr/bin/env bash
# PreToolUse (Read|Grep|Glob|NotebookRead and Bash): keep a stored credential OFF the transcript.
#
# #430 continues. `credential-argv-guard.sh` (a sibling hook) stops a credential being printed by a
# CLI *reveal* command (`glab config get token`, `gh auth token`) or placed on argv. This guard
# closes the other door: simply READING the file those tokens live in.
#
# DENY:  a Read/NotebookRead of a credential file;
#        a Grep/Glob whose `path` is that file or its directory;
#        a Bash command whose command position is a file READER (`cat`, `sed`, `grep`, `head`,
#        `tail`, `less`, `awk`, `strings`, `xxd`, … or a git plumbing reader) and which names one.
#        Credential files: `$HOME/.git-credentials`, `$HOME/.netrc` (`_netrc`), the `gh` hosts file
#        (`~/.config/gh/hosts.yml`), and the `glab` config (`~/.config/glab-cli/config.yml`).
# ALLOW: an ordinary file read, `grep -c netrc docs/notes.md` (a word, not the path), a git
#        command that does not read (`git log -- .netrc`), `echo cat .netrc`, `glab mr list`.
#
# The reader is identified in COMMAND POSITION (after variable assignments and wrapper prefixes
# such as `sudo`/`env`/`timeout`, and inside a `bash -lc '…'` string), so a commit message that
# merely SPEAKS a credential path — `git commit -m 'never cat .netrc'` — is not refused while the
# real read, even behind `sudo`, is.
#
# Scope, stated honestly: this inspects the path/command STRING. An indirect read — a script that
# opens the file (`./dump.sh`, `python -c 'open(...)'`), a symlink, or `git show :.netrc` under a
# form this file does not parse — is not visible here. The guard is a speed bump for the common
# mistake; the control is that the fleet keeps the secret in a 0600 curl -K config and never reads
# the file at all.
#
# `--self-test` proves the denials fire AND ordinary reads pass — a guard only ever seen to allow
# is not a guard (plan §6.4.1). The CI witness replays
# `conformance/fixtures/hooks/credential-file-guard.json` through a real turn at the shipped
# plugin root (`crates/jack-core/src/hooks.rs`).
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

if [ "${1:-}" = "--self-test" ]; then
  fails=0
  check() { # name expect payload
    local name="$1" expect="$2" payload="$3" out got
    out="$(printf '%s' "$payload" | bash "$HERE/credential-file-guard.sh" || true)"
    if printf '%s' "$out" | grep -q '"permissionDecision": "deny"'; then got=deny; else got=allow; fi
    if [ "$got" = "$expect" ]; then
      echo "  ok   $name ($got)"
    else
      echo "  FAIL $name: expected $expect, got $got; output: ${out:-<empty>}" >&2
      fails=$((fails+1))
    fi
  }
  rd() { printf '{"tool_name":"Read","tool_input":{"file_path":"%s"}}' "$1"; }
  gr() { printf '{"tool_name":"Grep","tool_input":{"pattern":"x","path":"%s"}}' "$1"; }
  bs() { printf '{"tool_name":"Bash","tool_input":{"command":"%s"}}' "$1"; }

  check "Read .git-credentials"        deny  "$(rd '/home/me/.git-credentials')"
  check "Read .netrc"                  deny  "$(rd '/home/me/.netrc')"
  check "Read gh hosts.yml"            deny  "$(rd '/home/me/.config/gh/hosts.yml')"
  check "Read glab config"             deny  "$(rd '/home/me/.config/glab-cli/config.yml')"
  check "Grep the credential file"     deny  "$(gr '/home/me/.git-credentials')"
  check "Grep the gh config dir"       deny  "$(gr '/home/me/.config/gh')"
  check "cat .git-credentials"         deny  "$(bs 'cat ~/.git-credentials')"
  check "head .netrc"                  deny  "$(bs 'head -5 ~/.netrc')"
  check "grep the glab config"         deny  "$(bs 'grep -c token ~/.config/glab-cli/config.yml')"
  check "sed the credential file"      deny  "$(bs 'sed -n 1p $HOME/.git-credentials')"
  check "cat .netrc behind sudo"       deny  "$(bs 'sudo cat /home/x/.netrc')"
  check "nested bash -lc cat"          deny  "$(bs "bash -lc 'cat ~/.git-credentials'")"
  check "git show :.netrc"             deny  "$(bs 'git show HEAD:.netrc')"
  check "read an ordinary source file" allow "$(rd '/home/me/project/README.md')"
  check "read .gitconfig"              allow "$(rd '/home/me/.gitconfig')"
  check "grep an ordinary directory"   allow "$(gr '/home/me/project/docs')"
  check "grep the WORD netrc"          allow "$(bs 'grep -c netrc docs/notes.md')"
  check "git log names the path"       allow "$(bs 'git log -- .netrc')"
  check "echo the words cat .netrc"    allow "$(bs 'echo cat .netrc')"
  check "cat an ordinary file"         allow "$(bs 'cat README.md')"
  check "ordinary glab call"           allow "$(bs 'glab mr list')"
  if [ "$fails" = 0 ]; then
    echo "credential-file-guard: self-test OK (denies credential-file reads AND allows ordinary reads)"
    exit 0
  fi
  echo "credential-file-guard: SELF-TEST FAILED ($fails case(s))" >&2
  exit 1
fi

input="$(cat)"
python3 - "$input" <<'PY'
import sys, json, re

try:
    data = json.loads(sys.argv[1])
except Exception:
    sys.exit(0)
tool = str(data.get('tool_name', '') or '')
ti = data.get('tool_input') or {}

def deny(reason):
    print(json.dumps({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": reason}}))
    sys.exit(0)

def is_cred_path(raw):
    """True when `raw` names a stored-credential FILE (or the directory holding one)."""
    if not isinstance(raw, str) or not raw:
        return False
    q = raw.replace('\\', '/').lower()
    base = q.rsplit('/', 1)[-1]
    if base in ('.git-credentials', '.netrc', '_netrc'):
        return True
    # gh hosts file and glab config: match the directory even when the argument is the dir.
    if '/.config/gh/' in q or q.endswith('/.config/gh') or '/gh/hosts.yml' in q:
        return True
    if '/.config/glab-cli/' in q or q.endswith('/.config/glab-cli') or '/glab-cli/config' in q:
        return True
    return False

# --- the Read/Grep/Glob family: decide on the path field --------------------------------
if tool in ('Read', 'NotebookRead'):
    if is_cred_path(ti.get('file_path')):
        deny("credential-file-guard: this file stores a credential (a token/password in plain "
             "text). Reading it puts the secret in the transcript and every later request. Do "
             "not read it — the fleet keeps the secret in a 0600 curl -K config and passes only "
             "the config's PATH. (#430)")
if tool in ('Grep', 'Glob'):
    p = ti.get('path') or ti.get('file_path') or ''
    if is_cred_path(p):
        deny("credential-file-guard: searching a credential file prints matching secret lines "
             "into the transcript. Search elsewhere; never grep a stored credential. (#430)")

# --- Bash: a READER in command position naming a credential path ------------------------
if tool == 'Bash':
    cmd = str(ti.get('command', '') or '')

    READERS = {'cat', 'bat', 'less', 'more', 'head', 'tail', 'sed', 'awk', 'grep', 'egrep',
               'fgrep', 'rg', 'ripgrep', 'cut', 'sort', 'uniq', 'xxd', 'od', 'strings', 'base64',
               'tac', 'nl', 'cp', 'scp', 'rsync', 'install', 'tee', 'dd', 'diff', 'cmp', 'wc',
               'jq', 'vi', 'vim', 'nano', 'emacs', 'code', 'open'}
    GIT_READERS = {'show', 'cat-file', 'blame', 'grep', 'diff', 'archive', 'ls-files'}
    WRAPPERS = {'env', 'sudo', 'time', 'nohup', 'command', 'exec', 'builtin', 'nice', 'stdbuf',
                'timeout'}

    def strip_tok(tok):
        return tok.strip('"\'')

    def command_position(tokens):
        i, n = 0, len(tokens)
        while i < n:
            tok = strip_tok(tokens[i])
            if re.match(r'^[A-Za-z_][A-Za-z0-9_]*=', tok):
                i += 1
                continue
            if tok in WRAPPERS:
                i += 1
                while i < n and strip_tok(tokens[i]).startswith('-'):
                    i += 1
                if tok == 'timeout' and i < n:
                    i += 1  # the timeout operand
                continue
            return i
        return None

    def names_cred(tokens):
        for tok in tokens:
            t = strip_tok(tok)
            if is_cred_path(t):
                return True
            # git plumbing form `HEAD:.netrc` / `:path`, and any embedded marker suffix
            if t.endswith('.netrc') or t.endswith('_netrc') or t.endswith('.git-credentials'):
                return True
            if '/.config/gh/' in t or '/.config/glab-cli/' in t:
                return True
        return False

    def reads_cred(seg):
        tokens = seg.split()
        i = command_position(tokens)
        if i is None or i >= len(tokens):
            return False
        word = strip_tok(tokens[i])
        args = tokens[i + 1:]
        if word in READERS:
            return names_cred(args)
        if word == 'git':
            # the git subcommand is the first non-flag argument
            for a in args:
                s = strip_tok(a)
                if s.startswith('-'):
                    continue
                return s in GIT_READERS and names_cred(args)
            return False
        if word in ('bash', 'sh', 'zsh', 'dash', 'ksh'):
            # a nested command string after -c (e.g. `bash -lc 'cat ~/.netrc'`): re-scan it
            for k, a in enumerate(args):
                if re.match(r'^-[A-Za-z]*c$', strip_tok(a)):
                    inner = ' '.join(strip_tok(x) for x in args[k + 1:])
                    return any(reads_cred(s) for s in re.split(r'[;&|\n]+', inner))
            return False
        return False

    for segment in re.split(r'[;&|\n]+', cmd):
        if reads_cred(segment):
            deny("credential-file-guard: this command reads a stored credential into the "
                 "transcript (`cat`/`head`/`grep`/`sed` of `.git-credentials`, `.netrc`, the gh "
                 "hosts file, or the glab config). Do not read it — keep the secret in a 0600 "
                 "curl -K config and pass only the config's PATH. (#430)")

sys.exit(0)
PY
