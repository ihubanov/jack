#!/usr/bin/env bash
# PreToolUse (Read|Grep|Glob|NotebookRead and Bash): keep a stored credential OFF the transcript.
#
# #430 started this; #734 widened the set of stores. `credential-argv-guard.sh` (a sibling hook)
# stops a credential being printed by a CLI *reveal* command (`glab config get token`,
# `gh auth token`) or placed on argv. This guard closes the other door: simply READING the file
# those tokens live in.
#
# DENY:  a Read/NotebookRead of a credential file;
#        a Grep/Glob whose `path` is that file or its directory;
#        a Bash command whose command position is a file READER (`cat`, `sed`, `grep`, `head`,
#        `tail`, `less`, `awk`, `strings`, `xxd`, ... or a git plumbing reader) which names one;
#        a Bash command running a `python`/`python3` program (`-c`, or a heredoc) whose TEXT opens
#        one -- the bypass #734 was filed for, where a lane read the store in-process.
#        Credential files (#430): `$HOME/.git-credentials`, `$HOME/.netrc` (`_netrc`), the `gh`
#        hosts file (`~/.config/gh/hosts.yml`), the `glab` config (`~/.config/glab-cli/config.yml`).
#        Added by #734: the docker config (`~/.docker/config.json`), an SSH private key under
#        `~/.ssh/`, and a `.env` whose NAME holds KEY or TOKEN (`API_KEY.env`, `prod_tokens.env`).
# ALLOW: an ordinary file read, `grep -c netrc docs/notes.md` (a word, not the path), a git
#        command that does not read (`git log -- .netrc`), `echo cat .netrc`, `glab mr list`,
#        a page merely NAMED `credentials.md`, `.env.example`, and `~/.ssh/id_rsa.pub`.
#
# EVERY denial ends by telling the lane to STOP and ask the supervisor. Routing around this guard
# is the thing #734 asks to prevent: a lane that finds another mechanism has still put the secret
# where it must not go.
#
# The reader is identified in COMMAND POSITION (after variable assignments and wrapper prefixes
# such as `sudo`/`env`/`timeout`, and inside a `bash -lc '...'` string), so a commit message that
# merely SPEAKS a credential path -- `git commit -m 'never cat .netrc'` -- is not refused while
# the real read, even behind `sudo`, is.
#
# Scope, stated honestly. This inspects the path/command STRING; it never opens a file. What it
# therefore cannot see: a path computed at runtime (`open(os.path.join(a, b))`), a literal built by
# concatenation (`'~/.git' + '-credentials'`), a script that opens the file indirectly
# (`./dump.sh`), a symlink, a relative spelling resolved after the guard
# (`cd ~/.config/gh && cat hosts.yml`), a `.pem` outside `.ssh/` (a TLS cert is often a `.pem`, so
# denying that suffix broadly would refuse legitimate work), and a `.env` whose KEY/TOKEN qualifier
# is not in its name. The guard is a speed bump for the common mistake; the control is procedural:
# the fleet passes the secret to curl as a `-K` config on STDIN and never reads the file at all.
#
# `--self-test` proves the denials fire AND ordinary reads pass -- a guard only ever seen to allow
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
  # pyc JSON-encodes a command for us: a python program carries quotes and newlines that must be
  # escaped to survive as one JSON string, and hand-escaping them is how a test case silently
  # becomes invalid JSON (which the guard reads as "no opinion" and ALLOWS).
  pyc() {
    python3 -c 'import json,sys
print(json.dumps({"tool_name":"Bash","tool_input":{"command":sys.argv[1]}}))' "$1"
  }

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

  # --- #734: the wider stores ---------------------------------------------------------------
  check "Read docker config"           deny  "$(rd '/home/me/.docker/config.json')"
  check "Read an ssh private key"      deny  "$(rd '/home/me/.ssh/id_rsa')"
  check "Read API_KEY.env"             deny  "$(rd '/home/me/project/API_KEY.env')"
  check "cat the ssh private key"      deny  "$(bs 'cat ~/.ssh/id_ed25519')"
  check "cat the docker config"        deny  "$(bs 'cat ~/.docker/config.json')"
  check "grep the .ssh dir"            deny  "$(bs 'grep -r PRIVATE ~/.ssh/')"
  check "sed a token env"              deny  "$(bs 'sed -n 1p config/prod_TOKENS.env')"
  check "head an api-key env"          deny  "$(bs 'head -3 app_API_KEY.env')"

  # --- #734: the in-process read (heredoc and -c), the bypass the issue was filed for ------
  py_heredoc="python3 -I - <<PY
import os
open(os.path.expanduser('~/.git-credentials'))
PY"
  check "python heredoc opens the store" deny "$(pyc "$py_heredoc")"
  check "python -c opens the store"      deny \
    "$(pyc "python3 -c \"open('/home/me/.git-credentials').read()\"")"

  # --- allow: the control. A guard that only denies is not a guard. -------------------------
  check "read an ordinary source file" allow "$(rd '/home/me/project/README.md')"
  check "read a worktree file"         allow "$(rd '/media/data/fun-noSync/tools/jack/Cargo.toml')"
  check "read .gitconfig"              allow "$(rd '/home/me/.gitconfig')"
  check "read credentials.md (prose)"  allow "$(rd '/home/me/project/credentials.md')"
  check "read .env.example"            allow "$(rd '/home/me/project/.env.example')"
  check "read ssh known_hosts"         allow "$(rd '/home/me/.ssh/known_hosts')"
  check "read the ssh public half"     allow "$(rd '/home/me/.ssh/id_rsa.pub')"
  check "grep an ordinary directory"   allow "$(gr '/home/me/project/docs')"
  check "grep the WORD netrc"          allow "$(bs 'grep -c netrc docs/notes.md')"
  check "grep the WORD credentials"    allow "$(bs 'grep -c credentials docs/notes.md')"
  check "git log names the path"       allow "$(bs 'git log -- .netrc')"
  check "echo the words cat .netrc"    allow "$(bs 'echo cat .netrc')"
  check "cat an ordinary file"         allow "$(bs 'cat README.md')"
  check "ordinary glab call"           allow "$(bs 'glab mr list')"
  check "python -c with no credential" allow "$(pyc "python3 -c \"print(1 + 1)\"")"
  if [ "$fails" = 0 ]; then
    echo "credential-file-guard: self-test OK (denies credential-store reads AND allows ordinary reads)"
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

#: Appended to EVERY denial. A lane that hits this guard must not go looking for another
#: mechanism: the rule (#734) is to stop and ask the supervisor, because routing around a guard is
#: how the secret reaches the transcript anyway.
ASK_SUPERVISOR = (" Stop here -- do not find another mechanism for it. Ask the supervisor to post "
                  "the note or perform the API call instead.")


def deny(reason):
    print(json.dumps({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": reason + ASK_SUPERVISOR}}))
    sys.exit(0)


#: Names under `.ssh/` that carry NO private key material. `id_*` is deliberately absent, so
#: `id_rsa` / `id_ed25519` deny by default; a public half (`*.pub`) is excluded just below.
SSH_NOT_SECRET = {'known_hosts', 'known_hosts.old', 'config', 'authorized_keys'}

#: A `.env` counts as a credential store only when a name COMPONENT says so. Components are split
#: on `_`, `-` and `.` and compared WHOLE: `api_key.env` -> {api, key} hits, while `monkey.env`
#: -> {monkey} does not. A substring test would deny `monkey.env`, which is not a credential.
ENV_KEY_PARTS = {'key', 'keys', 'apikey', 'token', 'tokens', 'apitoken', 'secret', 'secrets'}


def env_name_holds_credential(base):
    """True when a `.env` file NAME says it holds a key or a token (#734).

    A NAME test on purpose: deciding by content would mean reading the file, which is the one
    thing this guard exists to prevent.
    """
    if not base.endswith('.env'):
        return False
    for part in re.split(r'[_\-.]', base[:-4]):
        if part in ENV_KEY_PARTS:
            return True
    return False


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
    # #734: docker registry auth -- base64 user:password for every logged-in registry. Scoped to
    # the `config.json` itself (or the `.docker` directory), NOT every path under a `.docker/`:
    # a repository legitimately keeps a `project/.docker/Dockerfile`.
    if base == 'config.json' and '/.docker/' in q:
        return True
    if q.endswith('/.docker/config.json') or q.endswith('/.docker'):
        return True
    # #734: an SSH private key. A public half (`*.pub`), `known_hosts`, `config` and
    # `authorized_keys` hold no private key material; anything else under `.ssh/` is treated as key
    # material, because a private key's filename is not guaranteed (`id_rsa`, `deploy_key`,
    # `id_ed25519`, or a bare `key`).
    if '/.ssh/' in q or q.endswith('/.ssh'):
        if q.endswith('.pub') or base in SSH_NOT_SECRET:
            return False
        return True
    # #734: a `.env` whose NAME holds KEY / TOKEN.
    if env_name_holds_credential(base):
        return True
    return False


#: Literal store spellings a PROGRAM would use to open a credential file. A heredoc body or a
#: `python -c` program is never executed here, so it cannot be resolved to a path -- but the
#: literal it would open is right there in the text. Scoped to the stores #734 names, so prose that
#: merely says the word "credentials" does not match.
STORE_MARKERS = (
    '.git-credentials', '.netrc', '_netrc',
    '.config/gh', '.config/glab-cli', '.docker/config.json',
    '/.ssh/', '.ssh/id_', '.ssh/deploy_key',
)


def mentions_cred_store(text):
    """True when free text (a heredoc body, a `python -c` program) OPENS a credential store.

    Narrower than `is_cred_path` on purpose: here the signal is a string literal that resolves to
    a store, not the presence of a word. A `.env` still needs its KEY/TOKEN component, so a
    variable named `env` does not fire.
    """
    if not isinstance(text, str) or not text:
        return False
    low = text.replace('\\', '/').lower()
    for marker in STORE_MARKERS:
        if marker in low:
            return True
    for m in re.finditer(r'[A-Za-z0-9_.\-/]*\.env\b', low):
        if env_name_holds_credential(m.group(0).rsplit('/', 1)[-1]):
            return True
    return False


def python_programs(cmd):
    """Return the program TEXT a `python`/`python3` call would execute from this command string.

    Only two forms carry the program in the command text itself, and they are exactly the two a
    lane reaches for when it wants the file without a shell reader (#734):
      * `-c '<code>'`
      * a heredoc: `python3 -I - <<'PY' ... PY`
    Anything else (`python script.py`) names a file; the shell-reader arms already see that.
    """
    progs = []
    for m in re.finditer(r'\bpython[0-9.]*\b[^\n]*?\s-c\s+(\'[^\']*\'|"[^"]*"|\S+)', cmd):
        progs.append(m.group(1).strip('"\''))
    for m in re.finditer(
            r'<<-?\s*[\'"]?([A-Za-z_][A-Za-z0-9_]*)[\'"]?[^\n]*\n(.*?)\n\1\b', cmd, re.S):
        head = cmd[:m.start()]
        if re.search(r'\bpython[0-9.]*\b[^\n]*$', head):
            progs.append(m.group(2))
    return progs


def python_reads_cred(cmd):
    """True when a python program in `cmd` opens a credential store."""
    for prog in python_programs(cmd):
        if mentions_cred_store(prog):
            return True
    return False


# --- the Read/Grep/Glob family: decide on the path field --------------------------------
if tool in ('Read', 'NotebookRead'):
    if is_cred_path(ti.get('file_path')):
        deny("credential-file-guard: this file stores a credential (a token/password in plain "
             "text). Reading it puts the secret in the transcript and every later request. Do "
             "not read it -- the fleet keeps the secret in a 0600 curl -K config and passes only "
             "the config's PATH. (#430, #734)")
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
            # git plumbing form `HEAD:.netrc` / `:path`, and any embedded marker suffix. The
            # `HEAD:` prefix keeps a leading `/` off the path, so the `.ssh/` arm needs the
            # slashless spelling too.
            if t.endswith('.netrc') or t.endswith('_netrc') or t.endswith('.git-credentials'):
                return True
            if '/.config/gh/' in t or '/.config/glab-cli/' in t:
                return True
            if '.ssh/' in t or '.docker/config.json' in t:
                return True
            if env_name_holds_credential(t.rsplit('/', 1)[-1].rstrip('"\'')):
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
        if word in ('python', 'python3') or re.match(r'^python[0-9.]+$', word):
            # the -c / heredoc arms are scanned over the WHOLE command text by python_reads_cred,
            # which sees the program body the segment split would have shredded at its newlines.
            return False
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
                 "hosts file, the glab config, `~/.docker/config.json`, an `~/.ssh` private key, "
                 "or a `*_KEY.env`/`*_TOKEN.env`). Do not read it -- keep the secret in a 0600 "
                 "curl -K config and pass only the config's PATH. (#430, #734)")

    if python_reads_cred(cmd):
        deny("credential-file-guard: this runs a python program that opens a stored credential "
             "(a heredoc or `-c` body naming `.git-credentials`, `.netrc`, the gh/glab config, "
             "`~/.docker/config.json`, an `~/.ssh` private key, or a `*_KEY.env`). Reading it "
             "in-process puts the same secret in the transcript as `cat` would. (#734)")

sys.exit(0)
PY
