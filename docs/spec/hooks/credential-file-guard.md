# Spec: Credential-file guard — keep a stored credential out of the transcript (#430)

**Area:** `area::hooks` · **Issue:** #430 · **Status:** in-tree guard (not a reference execution)
**Seam:** shipped `PreToolUse` hook, `.claude-local/plugins/jack-marketplace/plugins/jack-dev/hooks/credential-file-guard.sh`
**Fixture:** `conformance/fixtures/hooks/credential-file-guard.json`
**Witness:** `the_shipped_credential_file_guard_refuses_credential_file_reads_in_a_real_turn`
(`crates/jack-core/src/hooks.rs`) — required `test` stage

> This page records a **Jack-side** guard, not an observation of the reference CLI. It is the
> sibling of `docs/spec/hooks/credential-argv-guard.md`: #401 keeps a secret from being *printed
> back out* through a CLI; this guard keeps the *stored file itself* from being read.

---

## 1. The two doors, and which one this closes

`credential-argv-guard.sh` denies a command that reveals a stored credential
(`glab config get token`, `gh auth token`, `auth status --show-token`) or puts one on argv. It does
not stop the simpler mistake: `cat ~/.git-credentials`, a `Read` of `~/.netrc`, or a `Grep` over
the `gh` config directory. Those put the secret into a tool result, and a tool result is re-sent to
the model on every later request of the session.

This guard reads the `PreToolUse` payload and refuses those reads. It adds no new enforcement path:
the same `permissionDecision: deny` mechanism made synchronous by #388
(`docs/provenance/hooks/388-pre-tool-use-enforcement.md`) is what makes the refusal stick.

## 2. Deny contract

| Tool | Denied when | Reason prefix |
|---|---|---|
| `Read`, `NotebookRead` | `file_path` names a credential file | `credential-file-guard:` |
| `Grep`, `Glob` | `path`/`file_path` is the file or its directory | `credential-file-guard:` |
| `Bash` | a READER sits in command position and a later token names a credential file | `credential-file-guard:` |

Credential files recognized: `$HOME/.git-credentials`, `$HOME/.netrc` (`_netrc`), the `gh` hosts
file (`~/.config/gh/hosts.yml`, and the `~/.config/gh` directory), and the `glab` config
(`~/.config/glab-cli/config.yml`, and the `~/.config/glab-cli` directory).

READERS include `cat`, `head`, `tail`, `sed`, `awk`, `grep`/`rg`, `less`, `strings`, `xxd`,
`base64`, `jq`, `cp`/`scp`/`rsync`, and `git` plumbing readers (`show`, `cat-file`, `blame`,
`grep`, `diff`, `archive`, `ls-files`). The reader is located in **command position**: leading
`VAR=value` assignments are skipped, wrapper prefixes (`env`, `sudo`, `time`, `nohup`, `command`,
`exec`, `nice`, `stdbuf`, `timeout`) are skipped with their flags (and `timeout`'s operand), and a
`bash`/`sh`/`zsh`/`dash`/`ksh` `-c`-style string is re-scanned. A `git show HEAD:.netrc` is caught
through the `HEAD:` prefix; an `_netrc`/`.git-credentials` suffix is caught wherever it appears.

Matching is case-insensitive. The guard lower-cases for matching only; it never expands the path.

## 3. Allow contract (the control)

| Input | Result |
|---|---|
| `Read /home/me/project/README.md` | allow — an ordinary source file |
| `Read /home/me/.gitconfig` | allow — Git config, not the credential store |
| `Grep` with `path: /home/me/project/docs` | allow |
| `grep -c netrc docs/notes.md` | allow — the WORD, not the path |
| `git log -- .netrc` | allow — names the path, does not read it |
| `echo cat .netrc` | allow — the words after a non-reader |
| `cat README.md` | allow |
| `glab mr list` | allow — an ordinary CLI call |

A guard that only ever denies is not a guard; every allow case above is pinned by the fixture and
by the script's own `--self-test`.

## 4. What proves it

- **Its own `--self-test`** runs the script by absolute path over 21 cases — 13 deny, 8 allow — and
  reports each. Measured 2026-10-30 in the lane worktree: all 21 `ok`, exit 0.
- **The CI witness** replays every case in
  `conformance/fixtures/hooks/credential-file-guard.json` through a real one-tool turn at the
  session seam (`open_session_seam` → `session_hooks` → `merge_plugin_hooks`, the shipped
  `jack-dev` root), once per tool (`Read`, `Grep`, `Bash`). For a `deny` case it asserts the tool
  runner was **never reached** and the model-visible `tool_result` carries
  `credential-file-guard:`; for an `allow` case it asserts the runner **was** reached. A blanket
  refusal therefore cannot pass.
- **Shipped executable:** the `clean-room-guard-selftest` job asserts hook scripts are mode
  `100755` in git, so a new script cannot ship inert.

## 5. Declared limits (not invented)

This inspects the `PreToolUse` **path/command STRING**. It cannot see:

- an indirect read — a script that opens the file (`./dump.sh`, `python -c 'open(...)'`), a
  symlink, or a `git show` form whose path prefix it does not parse;
- a relative spelling resolved by the shell after the guard (`cd ~/.config/gh && cat hosts.yml`);
- a reader not in its reader set.

The guard is a speed bump for the common mistake. The control is procedural: the fleet passes the
secret to curl as a `-K` config on STDIN (`-K -`), so it is never on the command line and never in
a temp file (#486).

## 6. Wiring

The guard is registered in the shipped `hooks.json` twice — under `matcher:
"Read|Grep|Glob|NotebookRead"` (after `clean-room-guard.sh`) and under `matcher: "Bash"` (after
`credential-argv-guard.sh`). Its behavioural proof runs in the existing required `test` stage via
the real-turn test above; no `.gitlab-ci.yml` change is needed, and the file is architect-owned.
