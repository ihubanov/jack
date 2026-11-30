#!/usr/bin/env bash
# PreToolUse guard — `/media/data/fun-noSync/tools/jack-wt/jack-main-ro` is READ-ONLY.
#
# WHY THIS EXISTS (#712). `jack-main-ro` is the reference checkout every lane reads from: a cron
# keeps it at `origin/main`, and every lane loads its hooks/plugins from it. A lane edited files
# INSIDE it, which blocked its sync for 40 minutes — for every lane, not just that one. The cost of
# the mistake is paid by the whole fleet, so it is refused here rather than left to a note.
#
# READS STAY ALLOWED and must: `Read`/`Grep`/`Glob`/`NotebookRead`, `cat`, `head`, `grep`, `ls`,
# and `git -C <ro> log|status|diff|show` are ordinary and correct — a guard that false-denies a
# read breaks the very lanes it protects.
#
# DENY:
#   * `Write`/`Edit`/`NotebookEdit` whose target (`file_path` / `notebook_path`) resolves under the
#     read-only tree;
#   * `Bash` shapes that would WRITE there: output redirection (`>`, `>>`, `&>`), `tee`,
#     `cp`/`mv`/`install`/`rsync`/`ln` with the tree as destination, `rm`, `touch`, `mkdir`,
#     `chmod`/`chown`, `truncate`, `sed -i`/`perl -i`, `dd of=`, a git index/worktree mutation
#     aimed at it (`git -C <ro> add|commit|checkout|switch|reset|clean|restore|stash|apply|merge|
#     rebase|pull|fetch` — a bare `git -C <ro> status|log|diff` is a READ and stays allowed), and a
#     `cargo build|test|run` naming the tree as its cwd (`cd <ro> && cargo …`,
#     `cargo --manifest-path <ro>/…`). `mv` is also denied when the tree is its SOURCE, because
#     moving a file out of the reference checkout mutates it just as surely as moving one in.
#
# HOW THE PATH IS DECIDED. Every candidate is resolved with `os.path.realpath` against the shell
# directory in effect at that point in the command (the payload's `cwd`, advanced by each `cd`), so
# a relative spelling, a `../jack-main-ro` climb, and a symlink into the tree all land on the same
# absolute path. Membership is decided by PATH COMPONENT — `p == root or p.startswith(root + "/")`
# — so a SIBLING whose name merely shares the prefix, `/…/jack-main-ro-old` or `/…/jack-main-ro2`,
# is not caught.
#
# AMBIGUITY RESOLVES TO ALLOW, deliberately. A token carrying `$`, a backtick or a command
# substitution (`F=…/jack-main-ro/x; touch $F`), a `cd` whose target cannot be resolved, a command
# this file does not parse: none of these can be shown to touch the tree, so the call is let
# through. A false deny on a read breaks every lane; an unresolved write is a miss, and the control
# for that residue is review, not a guess. Same posture as `credential-file-guard.sh`.
#
# Scope, stated honestly: this inspects the path/command STRING. A write performed by a script the
# lane runs (`./sync.sh`, `python -c 'open(...)'`), or a path assembled from a variable, is not
# visible here. It is a speed bump for the common mistake; the durable control is that no lane
# needs to write to the reference checkout at all.
#
# `--self-test` proves the denials fire AND that the reads (and the lookalike siblings) pass — a
# guard only ever seen to allow is not a guard (plan §6.4.1). It is pure bash + python3: no cargo,
# no network, runnable on the operator's laptop.
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

if [ "${1:-}" = "--self-test" ]; then
  FAM="/media/data/fun-noSync/tools/jack-wt"
  RO="$FAM/jack-main-ro"
  LANE="$FAM/jack-tools"
  TMP="$(mktemp -d)"; trap 'rm -rf "$TMP"' EXIT
  # A symlink pointing INTO the read-only tree: a path spelled through it must still be refused.
  ln -s "$RO" "$TMP/alias"

  fails=0
  check() { # name expect payload
    local name="$1" expect="$2" payload="$3" out got
    out="$(printf '%s' "$payload" | bash "$HERE/main-ro-guard.sh" || true)"
    if printf '%s' "$out" | grep -q '"permissionDecision": "deny"'; then got=deny; else got=allow; fi
    if [ "$got" = "$expect" ]; then
      echo "  ok   $name ($got)"
    else
      echo "  FAIL $name: expected $expect, got $got; output: ${out:-<empty>}" >&2
      fails=$((fails+1))
    fi
  }
  # payload builders: the file tools, and Bash with the family dir as the shell's cwd so a
  # RELATIVE spelling is exercised the way a lane would really type it.
  wr() { printf '{"tool_name":"Write","tool_input":{"file_path":"%s"}}' "$1"; }
  ed() { printf '{"tool_name":"Edit","tool_input":{"file_path":"%s"}}' "$1"; }
  nb() { printf '{"tool_name":"NotebookEdit","tool_input":{"notebook_path":"%s"}}' "$1"; }
  rd() { printf '{"tool_name":"Read","tool_input":{"file_path":"%s"}}' "$1"; }
  gr() { printf '{"tool_name":"Grep","tool_input":{"pattern":"x","path":"%s"}}' "$1"; }
  gl() { printf '{"tool_name":"Glob","tool_input":{"pattern":"*.rs","path":"%s"}}' "$1"; }
  # bs <command> [cwd]  — cwd defaults to the family dir (so `jack-main-ro/x` resolves there).
  bs() {
    local cmd="$1" cwd="${2:-$FAM}"
    printf '{"tool_name":"Bash","tool_input":{"command":"%s"},"cwd":"%s"}' "$cmd" "$cwd"
  }

  # --- file tools: a write inside the reference checkout is refused, in every spelling ---
  check "Write into jack-main-ro"            deny  "$(wr "$RO/README.md")"
  check "Edit into jack-main-ro"             deny  "$(ed "$RO/crates/jack-core/src/hooks.rs")"
  check "NotebookEdit into jack-main-ro"     deny  "$(nb "$RO/notes/nb.ipynb")"
  check "Write via a ../ climb"              deny  "$(printf '{"tool_name":"Write","tool_input":{"file_path":"../jack-main-ro/README.md"},"cwd":"%s"}' "$LANE")"
  check "Write via a symlink into the tree"  deny  "$(wr "$TMP/alias/README.md")"
  # --- the lane's OWN worktree is exactly where the edit belongs ---
  check "Write into the lane worktree"       allow "$(wr "$LANE/src/main.rs")"
  check "Edit an ordinary absolute path"     allow "$(ed "/tmp/scratch/notes.md")"
  # --- reads: ordinary, and they must stay green ---
  check "Read a jack-main-ro file"           allow "$(rd "$RO/README.md")"
  check "Grep jack-main-ro"                  allow "$(gr "$RO")"
  check "Glob jack-main-ro"                  allow "$(gl "$RO")"
  # --- Bash reads: allowed even though they name the tree ---
  check "cat a jack-main-ro file"            allow "$(bs "cat $RO/README.md")"
  check "cat relative jack-main-ro"          allow "$(bs 'cat jack-main-ro/README.md')"
  check "grep -rn jack-main-ro"              allow "$(bs 'grep -rn foo jack-main-ro')"
  check "ls jack-main-ro"                    allow "$(bs 'ls -la jack-main-ro')"
  check "git -C jack-main-ro log"            allow "$(bs "git -C $RO log --oneline")"
  check "git -C jack-main-ro status"         allow "$(bs 'git -C jack-main-ro status --short')"
  check "git -C jack-main-ro diff"           allow "$(bs 'git -C jack-main-ro diff HEAD~1')"
  # --- Bash writes: refused ---
  check "echo x > jack-main-ro/f"            deny  "$(bs 'echo x > jack-main-ro/f')"
  check "append >> jack-main-ro/f"           deny  "$(bs 'echo x >> jack-main-ro/f')"
  check "&> jack-main-ro/f"                  deny  "$(bs 'make -s &> jack-main-ro/f')"
  check "tee into jack-main-ro"              deny  "$(bs 'echo x | tee -a jack-main-ro/f')"
  check "cp into jack-main-ro"               deny  "$(bs 'cp f jack-main-ro/')"
  check "cp absolute dest"                   deny  "$(bs "cp /tmp/f $RO/")"
  check "mv into jack-main-ro"               deny  "$(bs 'mv /tmp/x jack-main-ro/x')"
  check "mv OUT of jack-main-ro"             deny  "$(bs 'mv jack-main-ro/x /tmp/x')"
  check "cp OUT of jack-main-ro (a READ)"    allow "$(bs 'cp jack-main-ro/README.md /tmp/')"
  check "rsync into jack-main-ro"            deny  "$(bs 'rsync -a build/ jack-main-ro/build/')"
  check "ln into jack-main-ro"               deny  "$(bs 'ln -s /tmp/x jack-main-ro/x')"
  check "rm -rf jack-main-ro/x"              deny  "$(bs 'rm -rf jack-main-ro/x')"
  check "touch jack-main-ro/new"             deny  "$(bs 'touch jack-main-ro/new')"
  check "mkdir inside jack-main-ro"          deny  "$(bs 'mkdir -p jack-main-ro/newdir')"
  check "chmod inside jack-main-ro"          deny  "$(bs 'chmod 644 jack-main-ro/f')"
  check "truncate inside jack-main-ro"       deny  "$(bs 'truncate -s 0 jack-main-ro/f')"
  check "sed -i inside jack-main-ro"         deny  "$(bs 'sed -i s/a/b/ jack-main-ro/f')"
  check "perl -pi inside jack-main-ro"       deny  "$(bs 'perl -pi -e s/a/b/ jack-main-ro/f')"
  check "dd of= inside jack-main-ro"         deny  "$(bs 'dd if=/dev/zero of=jack-main-ro/f')"
  # --- git aimed at the reference checkout: mutations refused, reads kept above ---
  check "git -C jack-main-ro commit"         deny  "$(bs 'git -C jack-main-ro commit -am x')"
  check "git -C jack-main-ro add"            deny  "$(bs 'git -C jack-main-ro add -A')"
  check "git -C jack-main-ro checkout"       deny  "$(bs 'git -C jack-main-ro checkout -- .')"
  check "git -C jack-main-ro reset --hard"   deny  "$(bs 'git -C jack-main-ro reset --hard')"
  check "git -C jack-main-ro fetch"          deny  "$(bs 'git -C jack-main-ro fetch origin')"
  check "cd jack-main-ro && git commit"      deny  "$(bs 'cd jack-main-ro && git commit -am x')"
  # --- a cargo build/test/run that takes the reference checkout as its cwd ---
  check "cd jack-main-ro && cargo build"     deny  "$(bs 'cd jack-main-ro && cargo build')"
  check "cd jack-main-ro && cargo test"      deny  "$(bs 'cd jack-main-ro && cargo test')"
  check "cargo --manifest-path jack-main-ro" deny  "$(bs 'cargo build --manifest-path jack-main-ro/Cargo.toml')"
  # --- cd is tracked: a write with NO path only resolves because the cwd has moved ---
  check "cd jack-main-ro && touch f"         deny  "$(bs 'cd jack-main-ro && touch newfile')"
  # --- the shell shapes that hide a write from a naive parser ---
  check "subshell cd then rm"                deny  "$(bs '(cd jack-main-ro && rm -rf x)')"
  check "nested bash -c"                     deny  "$(bs "bash -c 'cd jack-main-ro && touch x'")"
  check "nested bash -lc rm"                 deny  "$(bs "bash -lc 'rm -rf jack-main-ro/x'")"
  check "nested bash -c on a READ"           allow "$(bs "bash -c 'git -C jack-main-ro status'")"
  check "GIT_DIR env prefix, git commit"     deny  "$(bs "GIT_DIR=$RO/.git git commit -am x")"
  check "cp -t target-directory"             deny  "$(bs 'cp -t jack-main-ro/ f g')"
  check "no-space redirect"                  deny  "$(bs 'echo x >jack-main-ro/f')"
  check "fd-prefixed redirect"               deny  "$(bs 'echo x 1> jack-main-ro/f')"
  check "a > after an fd dup"                deny  "$(bs 'cmd 2>&1 > jack-main-ro/f')"
  check "a quoted > is DATA, not a write"    allow "$(bs "grep -n '>' jack-main-ro/README.md")"
  # --- lookalike siblings share the prefix but are NOT the tree ---
  check "touch jack-main-ro-old/f"           allow "$(bs 'touch jack-main-ro-old/f')"
  check "touch jack-main-ro2/f"              allow "$(bs 'touch jack-main-ro2/f')"
  check "Write into jack-main-ro-old"        allow "$(wr "$FAM/jack-main-ro-old/README.md")"
  check "Write into jack-main-ro2"           allow "$(wr "$FAM/jack-main-ro2/README.md")"
  # --- ordinary writes elsewhere keep working ---
  check "Write in the lane worktree (rel)"   allow "$(bs 'touch jack-tools/newfile')"
  check "git -C the lane commit"             allow "$(bs 'git -C jack-tools commit -am x')"
  check "cargo test in the lane"             allow "$(bs 'cargo test --manifest-path jack-tools/Cargo.toml')"
  check "an unrelated redirect"              allow "$(bs 'echo ok > /tmp/out.txt')"

  # The refusal must NAME the lane's own worktree and the reason (the cron that keeps every lane's
  # sync moving). A deny a lane cannot act on is only half a guard.
  _msg_out="$(printf '%s' "$(bs 'touch jack-main-ro/x')" | bash "$HERE/main-ro-guard.sh" || true)"
  if printf '%s' "$_msg_out" | grep -q 'jack-main-ro is the read-only reference checkout' \
     && printf '%s' "$_msg_out" | grep -q 'YOUR OWN worktree' \
     && printf '%s' "$_msg_out" | grep -q 'origin/main' \
     && printf '%s' "$_msg_out" | grep -q 'every lane'; then
    echo "  ok   refusal names the lane's own worktree and the cron"
  else
    echo "  FAIL refusal message does not name the lane's own worktree + the cron; output: ${_msg_out:-<empty>}" >&2
    fails=$((fails+1))
  fi

  if [ "$fails" = 0 ]; then
    echo "main-ro-guard: self-test OK (denies writes to jack-main-ro in every probed shape, keeps reads and lookalike siblings green)"
    exit 0
  fi
  echo "main-ro-guard: SELF-TEST FAILED ($fails case(s))" >&2
  exit 1
fi

input="$(cat)"
python3 - "$input" <<'PY'
import sys, json, re, os

try:
    data = json.loads(sys.argv[1])
except Exception:
    sys.exit(0)

tool = str(data.get('tool_name', '') or '')
ti = data.get('tool_input') or {}

# The read-only reference checkout. Overridable so the guard can be driven against a scratch tree;
# the default is the one every lane in this fleet shares.
ROOT = os.path.realpath(
    (os.environ.get('JACK_MAIN_RO')
     or '/media/data/fun-noSync/tools/jack-wt/jack-main-ro').rstrip('/'))
FAMILY = os.path.dirname(ROOT)


def deny(reason):
    print(json.dumps({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": reason}}))
    sys.exit(0)


MSG = (
    "main-ro-guard: jack-main-ro is the read-only reference checkout; edit files in YOUR OWN "
    "worktree under " + FAMILY + "/<your-lane> instead (this lane's is "
    + FAMILY + "/jack-tools). A cron keeps jack-main-ro at origin/main and every lane loads its "
    "hooks and plugins from there, so a write inside it blocks the sync for every lane — which is "
    "exactly what happened before this guard existed. Reads of jack-main-ro (Read, Grep, Glob, "
    "cat, git log/status/diff) are fine and stay allowed.")


def resolve(p, base):
    """The absolute real path `p` names, or None when that cannot be decided.

    `base` is the shell directory in effect (None once a `cd` went somewhere unreadable). A token
    carrying `$` or a backtick is computed, so it is NOT guessed at — an unresolvable path must
    fall through to ALLOW rather than become a false deny on a read.
    """
    if not isinstance(p, str):
        return None
    t = p.strip()
    if not t or '$' in t or '`' in t:
        return None
    if t == '~' or t.startswith('~/'):
        t = os.path.expanduser(t)
    if not os.path.isabs(t):
        if base is None:
            return None
        t = os.path.join(base, t)
    try:
        return os.path.realpath(t)
    except Exception:
        return None


def under(p):
    """PATH-COMPONENT membership: `/…/jack-main-ro-old` and `/…/jack-main-ro2` are NOT the tree."""
    return p is not None and (p == ROOT or p.startswith(ROOT + '/'))


def hits_ro(p, base):
    return under(resolve(p, base))


CWD = data.get('cwd')
BASE = CWD if isinstance(CWD, str) and os.path.isdir(CWD) else os.getcwd()

# --- the file tools: decide on the target path -------------------------------------------
if tool in ('Write', 'Edit', 'MultiEdit', 'NotebookEdit'):
    for key in ('file_path', 'notebook_path', 'path'):
        if hits_ro(ti.get(key), BASE):
            deny(MSG)

# --- Bash: decide on the write shapes ----------------------------------------------------
# `>`, `>>` and the clobber form `>|`; a `>&N` target is a file-descriptor duplication (`2>&1`),
# never a file.
WRAPPERS = {'sudo', 'env', 'time', 'nohup', 'command', 'exec', 'builtin', 'nice', 'stdbuf',
            'timeout', 'doas'}
# Destination-is-last-argument writers; the tree as destination is a write INTO it.
DEST_WRITERS = {'cp', 'mv', 'install', 'rsync', 'ln'}
# Every operand is a filesystem target.
ARG_WRITERS = {'rm', 'touch', 'mkdir', 'chmod', 'chown', 'truncate', 'tee', 'rmdir'}
SED_LIKE = {'sed', 'perl'}
GIT_MUTATING = {'add', 'commit', 'checkout', 'switch', 'reset', 'clean', 'restore', 'stash',
                'apply', 'merge', 'rebase', 'pull', 'fetch', 'cherry-pick', 'revert', 'rm', 'mv',
                'gc', 'init', 'update-ref', 'update-index', 'symbolic-ref', 'commit-tree'}
CARGO_WRITE_SUBS = {'build', 'test', 'run'}


def tokens_of(seg):
    """Split a shell segment into words AND unquoted redirection operators.

    `shlex` is not used for the split: it discards the operator, and the operator is the whole
    point of this guard. A `>` inside QUOTES is data — `grep -n '>' f`, `echo "a > b" as a
    doc string — and is not a write, so quotes are tracked here rather than stripped. A token that
    cannot be parsed as shell still falls back to a plain split, never to a deny.
    """
    out, buf, i, n = [], [], 0, len(seg)
    quote = None
    while i < n:
        c = seg[i]
        if quote:
            buf.append(c)
            if c == quote:
                quote = None
            elif c == '\\' and quote == '"' and i + 1 < n:
                buf.append(seg[i + 1])
                i += 1
            i += 1
            continue
        if c in '\'"':
            quote = c
            buf.append(c)
            i += 1
            continue
        if c == '\\' and i + 1 < n:
            buf.append(seg[i + 1])
            i += 2
            continue
        if c in '><':
            op = c
            if i + 1 < n and seg[i + 1] == c:
                op += c
                i += 1
            if i + 1 < n and seg[i + 1] == '&':      # `>&2`, `>>&2` — an fd, not a file
                while i + 1 < n and (seg[i + 1].isdigit() or seg[i + 1] == '&'):
                    i += 1
                i += 1
                continue
            if i + 1 < n and seg[i + 1] == '|':      # the clobber form `>|`
                op += '|'
                i += 1
            if buf:
                out.append(''.join(buf))
                buf = []
            out.append(op)
            i += 1
            continue
        if c in ' \t\r':
            if buf:
                out.append(''.join(buf))
                buf = []
            i += 1
            continue
        buf.append(c)
        i += 1
    if buf:
        out.append(''.join(buf))
    return out


REDIRS = {'>', '>>', '>|'}


def unq(tok):
    """Remove ONE layer of shell quoting from a word, keeping the rest verbatim.

    `tokens_of` keeps the quote characters (it must — a quoted `>` is data, not a redirect), so
    every token that is then INTERPRETED as a word or a path is unquoted here: `cd
    'jack-main-ro'`, `bash -c 'cd <ro> && touch x'`, `touch "…/f"`. Only the outer layer is
    removed, so the inner command string reaches `analyse` as shell source, not as one blob.
    """
    if not isinstance(tok, str) or len(tok) < 2:
        return tok
    if tok[0] == "'" and tok[-1] == "'":
        return tok[1:-1]
    if tok[0] == '"' and tok[-1] == '"':
        body, out, i = tok[1:-1], [], 0
        while i < len(body):
            if body[i] == '\\' and i + 1 < len(body) and body[i + 1] in '"\\$`':
                out.append(body[i + 1])
                i += 2
                continue
            out.append(body[i])
            i += 1
        return ''.join(out)
    return tok


def split_redirs(tokens):
    """The files a redirection WRITES, and the words left once the operators are removed."""
    targets, rest, i = [], [], 0
    while i < len(tokens):
        tok = tokens[i]
        if tok in REDIRS:
            if i + 1 < len(tokens):
                targets.append(tokens[i + 1])
                i += 2
            else:
                i += 1
            continue
        rest.append(tok)
        i += 1
    return targets, rest


def non_flags(args):
    return [a for a in args if not a.startswith('-')]


def dest_writers_hit(word, args, base):
    """True when the tree is the DESTINATION of this copy/link — or, for `mv`, either end.

    `cp`/`rsync`/`install`/`ln` READ their source, so a source inside the tree is an ordinary
    read (`cp <ro>/f /tmp/` must stay allowed). `mv` does not read: it unlinks from the source, so
    moving a file OUT of the reference checkout mutates it just as surely as moving one in.
    """
    targets = []
    k = 0
    while k < len(args):
        a = args[k]
        if a in ('-t', '--target-directory') and k + 1 < len(args):
            targets.append(args[k + 1])
            k += 2
            continue
        if a.startswith('--target-directory='):
            targets.append(a.split('=', 1)[1])
        k += 1
    plain = non_flags(args)
    if plain:
        targets.append(plain[-1])
    if word == 'mv':
        targets.extend(plain)
    return any(hits_ro(t, base) for t in targets)


def arg_writers_hit(word, args, base):
    plain = non_flags(args)
    if word in ('chmod', 'chown'):
        plain = plain[1:]  # the first operand is the mode / owner, not a path
    return any(hits_ro(a, base) for a in plain)


def sed_inline_hit(args, base):
    inline = any(a.startswith('-') and not a.startswith('--') and 'i' in a.lstrip('-')
                 for a in args)
    if not inline:
        return False
    return any(hits_ro(a, base) for a in non_flags(args))


def dd_hit(args, base):
    return any(hits_ro(a[3:], base) for a in args if a.startswith('of='))


def git_hit(args, base, env):
    """A git mutation aimed at the reference checkout. A bare log/status/diff is a READ.

    `git -C <dir> …` is the shape the fleet uses; `-C` is applied in order, so the last one wins
    exactly as git applies it. A `--git-dir`/`--work-tree` naming the tree counts too, and so does
    a `GIT_DIR=`/`GIT_WORK_TREE=` prefix (`GIT_DIR=<ro>/.git git commit -am x`), which is how the
    specification's own tests drive a repository without `-C`.
    """
    repo, extra, sub, k = base, None, None, 0
    for var in ('GIT_DIR', 'GIT_WORK_TREE'):
        if var in env and extra is None:
            extra = env[var]
    while k < len(args):
        a = args[k]
        if a == '-C' and k + 1 < len(args):
            repo = resolve(args[k + 1], repo)
            k += 2
            continue
        if a in ('--git-dir', '--work-tree') and k + 1 < len(args):
            extra = args[k + 1]
            k += 2
            continue
        if a.startswith('--git-dir=') or a.startswith('--work-tree='):
            extra = a.split('=', 1)[1]
            k += 1
            continue
        if a in ('-c', '--namespace', '--exec-path') and k + 1 < len(args):
            k += 2
            continue
        if a.startswith('-'):
            k += 1
            continue
        sub = a
        break
    if sub not in GIT_MUTATING:
        return False
    if under(repo):
        return True
    if extra is not None:
        p = resolve(extra, repo)
        # `GIT_DIR` points AT the git dir; the tree it mutates is the worktree beside it.
        if under(p):
            return True
        return under(os.path.dirname(p)) if p else False
    return False


def cargo_hit(args, base):
    """A `cargo build|test|run` that would compile/run INSIDE the reference checkout.

    `cd <ro> && cargo build` is caught by the tracked cwd (no flag names the tree);
    `cargo build --manifest-path <ro>/Cargo.toml` by the flag. Read-only cargo
    (`metadata`, `tree`, `locate-project`, `--version`) is not in the set and stays allowed.
    """
    sub = None
    manifest = None
    k = 0
    while k < len(args):
        a = args[k]
        if a == '--manifest-path' and k + 1 < len(args):
            manifest = args[k + 1]
            k += 2
            continue
        if a.startswith('--manifest-path='):
            manifest = a.split('=', 1)[1]
            k += 1
            continue
        if a.startswith('-'):
            k += 1
            continue
        if sub is None:
            sub = a
        k += 1
    if sub not in CARGO_WRITE_SUBS:
        return False
    if manifest is not None:
        return hits_ro(manifest, base)
    return under(base)


def command_and_env(tokens):
    """Index of the command word (past assignments and wrappers), plus the leading assignments."""
    env, i, n = {}, 0, len(tokens)
    while i < n:
        tok = tokens[i]
        m = re.match(r'^([A-Za-z_][A-Za-z0-9_]*)=(.*)$', tok)
        if m:
            env[m.group(1)] = m.group(2)
            i += 1
            continue
        if tok in WRAPPERS:
            i += 1
            while i < n and tokens[i].startswith('-'):
                i += 1
            if tok in ('timeout', 'nice', 'stdbuf') and i < n:
                i += 1  # the wrapper's own operand
            continue
        return i, env
    return None, env


def split_segments(cmd):
    """Split a command line into shell segments AND grouping delimiters.

    `&&`, `||`, `;`, `|`, a newline, and a subshell's `(`/`)` each end a segment. The grouping
    delimiters are returned as their own items so the caller can scope a `cd` to a subshell —
    `(cd <ro> && rm x)` refuses, while the same `cd` cannot leak out and false-deny a later
    write that is genuinely elsewhere.
    """
    out, buf, i, n, quote = [], [], 0, len(cmd), None
    while i < n:
        c = cmd[i]
        if quote:
            buf.append(c)
            if c == quote:
                quote = None
            elif c == '\\' and quote == '"' and i + 1 < n:
                buf.append(cmd[i + 1])
                i += 1
            i += 1
            continue
        if c in '\'"':
            quote = c
            buf.append(c)
            i += 1
            continue
        if c == '\\' and i + 1 < n:
            buf.append(cmd[i + 1])
            i += 2
            continue
        if cmd.startswith('&&', i) or cmd.startswith('||', i):
            out.append(''.join(buf)); buf = []; i += 2; continue
        if c in ';|\n':
            out.append(''.join(buf)); buf = []; i += 1; continue
        if c in '()':
            out.append(''.join(buf)); buf = []
            out.append(c)
            i += 1
            continue
        buf.append(c)
        i += 1
    out.append(''.join(buf))
    return out


SHELLS = {'bash', 'sh', 'zsh', 'dash', 'ksh'}
MAX_DEPTH = 4


def analyse(cmd, cwd, depth=0):
    """Walk the command; return the cwd in effect at the end. Denies by raising SystemExit.

    `depth` bounds the recursion through `bash -c '…'`, so a self-referential command cannot spin.
    """
    stack = []
    for seg in split_segments(cmd):
        if seg == '(':
            stack.append(cwd)
            continue
        if seg == ')':
            cwd = stack.pop() if stack else None
            continue
        redir, rest = split_redirs(tokens_of(seg))
        for t in redir:
            if hits_ro(unq(t), cwd):
                deny(MSG)
        # The redirection operators are OUT of the token list by now, so a quoted `>` inside a
        # word has already been kept as data. Unquoting the remaining words here means every
        # downstream arm sees what the shell would see.
        rest = [unq(t) for t in rest]
        if not rest:
            continue
        i, env = command_and_env(rest)
        if i is None or i >= len(rest):
            continue
        word = rest[i]
        args = rest[i + 1:]
        if word in ('cd', 'pushd'):
            tgt = (non_flags(args) or [''])[0]
            cwd = resolve(tgt, cwd) if tgt and tgt != '-' else None
            continue
        if word == 'popd':
            cwd = stack.pop() if stack else None
            continue
        if word in DEST_WRITERS and dest_writers_hit(word, args, cwd):
            deny(MSG)
        if word in ARG_WRITERS and arg_writers_hit(word, args, cwd):
            deny(MSG)
        if word in SED_LIKE and sed_inline_hit(args, cwd):
            deny(MSG)
        if word == 'dd' and dd_hit(args, cwd):
            deny(MSG)
        if word == 'git' and git_hit(args, cwd, env):
            deny(MSG)
        if word == 'cargo' and cargo_hit(args, cwd):
            deny(MSG)
        if word in SHELLS and depth < MAX_DEPTH:
            # `bash -c '…'` runs its string as a command: scan it, at the SAME cwd.
            for k, a in enumerate(args):
                if re.match(r'^-[A-Za-z]*c$', a) and k + 1 < len(args):
                    analyse(args[k + 1], cwd, depth + 1)
                    break
    return cwd


if tool == 'Bash':
    analyse(str(ti.get('command', '') or ''), BASE)

sys.exit(0)
PY
