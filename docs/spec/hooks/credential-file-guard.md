# Spec: Credential-file guard — keep a stored credential out of the transcript (#430, #734)

**Area:** `area::hooks` · **Issue:** #430 (widened by #734) · **Status:** in-tree guard (not a reference execution)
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

#734 added a third door and closed it: a lane that found `cat` blocked opened the file **in
process** with `python3 -I - <<PY` and posted through `urllib`. The secret never touched argv or a
reader, so every arm above was blind to it, and the same tool-result problem applied. The guard now
also refuses a `python`/`python3` program (`-c`, or a heredoc) whose text names a store.

This guard reads the `PreToolUse` payload and refuses those reads. It adds no new enforcement path:
the same `permissionDecision: deny` mechanism made synchronous by #388
(`docs/provenance/hooks/388-pre-tool-use-enforcement.md`) is what makes the refusal stick.

## 2. Deny contract

| Tool | Denied when | Reason prefix |
|---|---|---|
| `Read`, `NotebookRead` | `file_path` names a credential file | `credential-file-guard:` |
| `Grep`, `Glob` | `path`/`file_path` is the file or its directory | `credential-file-guard:` |
| `Bash` | a READER sits in command position and a later token names a credential file | `credential-file-guard:` |
| `Bash` | a `python`/`python3` `-c` or heredoc **body** names a credential store | `credential-file-guard:` |

**Credential files recognized**

| Store | Spellings |
|---|---|
| git | `$HOME/.git-credentials` |
| netrc | `$HOME/.netrc`, `_netrc` |
| `gh` | `~/.config/gh/hosts.yml`, and the `~/.config/gh` directory |
| `glab` | `~/.config/glab-cli/config.yml`, and the `~/.config/glab-cli` directory |
| docker (#734) | `~/.docker/config.json`, and the `~/.docker` directory |
| SSH (#734) | a private key under `~/.ssh/` — `id_rsa`, `id_ed25519`, `deploy_key`, a bare `key` |
| `.env` (#734) | a `.env` whose **name component** is `key(s)`/`token(s)`/`secret(s)` |

The `.env` rule is a **NAME test**, not a content scan: deciding by content would mean reading the
file, which is the one thing this guard exists to prevent. Components are split on `_`, `-` and
`.`, so `APP_API_KEY.env` and `prod_TOKENS.env` deny while `monkey.env` does not.

**READERS** include `cat`, `head`, `tail`, `sed`, `awk`, `grep`/`rg`, `less`, `strings`, `xxd`,
`base64`, `jq`, `cp`/`scp`/`rsync`, and `git` plumbing readers (`show`, `cat-file`, `blame`,
`grep`, `diff`, `archive`, `ls-files`). The reader is located in **command position**: leading
`VAR=value` assignments are skipped, wrapper prefixes (`env`, `sudo`, `time`, `nohup`, `command`,
`exec`, `nice`, `stdbuf`, `timeout`) are skipped with their flags (and `timeout`'s operand), and a
`bash`/`sh`/`zsh`/`dash`/`ksh` `-c`-style string is re-scanned. A `git show HEAD:.netrc` is caught
through the `HEAD:` prefix; an `_netrc`/`.git-credentials` suffix is caught wherever it appears.

**The in-process arm (#734).** The program text is extracted from `-c '<code>'` and from a
`<<'PY' … PY` heredoc whose command word is `python`/`python3`, then matched against the literal
store spellings a program would open. That text is never executed by the guard — it is read as a
string — so the arm covers the literal `open('~/.git-credentials')` shape that #734 was filed for.

**Every denial ends the same way:** *"Stop here — do not find another mechanism for it. Ask the
supervisor to post the note or perform the API call instead."* A lane that routes around this guard
has still put the secret where it must not go, so the message closes that door explicitly rather
than only refusing the one command.

Matching is case-insensitive. The guard lower-cases for matching only; it never expands the path.

## 3. Allow contract (the control)

| Input | Result |
|---|---|
| `Read /home/me/project/README.md` | allow — an ordinary source file |
| `Read /home/me/.gitconfig` | allow — Git config, not the credential store |
| `Read …/docs/credentials.md` | allow (#734) — the WORD in prose, not a store |
| `Read …/.env.example` | allow (#734) — not a `.env` file |
| `Read ~/.ssh/id_rsa.pub` | allow (#734) — the public half |
| `Read ~/.ssh/known_hosts` | allow (#734) — no private key material |
| `Grep` with `path: /home/me/project/docs` | allow |
| `grep -c netrc docs/notes.md` | allow — the WORD, not the path |
| `grep -c credentials docs/notes.md` | allow (#734) — prose that names no store |
| `git log -- .netrc` | allow — names the path, does not read it |
| `echo cat .netrc` | allow — the words after a non-reader |
| `cat README.md` | allow |
| `glab mr list` | allow — an ordinary CLI call |
| `python3 -c "print(1 + 1)"` | allow (#734) — a program with no store in it |

A guard that only ever denies is not a guard; every allow case above is pinned by the fixture and
by the script's own `--self-test`.

## 4. What proves it

- **Its own `--self-test`** runs the script by absolute path over 38 cases — 23 deny, 15 allow — and
  reports each. Measured 2026-12-02 in the `jack-trial/734-credential-stores` worktree: all 38
  `ok`, exit 0. (Before #734 the set was 21 cases — 13 deny, 8 allow.)
- **The CI witness** replays every case in
  `conformance/fixtures/hooks/credential-file-guard.json` through a real one-tool turn at the
  session seam (`open_session_seam` → `session_hooks` → `merge_plugin_hooks`, the shipped
  `jack-dev` root), once per tool (`Read`, `Grep`, `Bash`). For a `deny` case it asserts the tool
  runner was **never reached** and the model-visible `tool_result` carries
  `credential-file-guard:`; for an `allow` case it asserts the runner **was** reached. A blanket
  refusal therefore cannot pass. The fixture holds 36 cases after #734 (22 deny, 14 allow); the
  self-test carries two extra deny cases (nested `bash -lc`, ssh `grep -r`) that are not in the
  fixture because the real-turn witness exercises the same code path through `Read`/`Grep`/`Bash`.
- **Shipped executable:** the `clean-room-guard-selftest` job asserts hook scripts are mode
  `100755` in git, so a new script cannot ship inert.

## 5. Declared limits (not invented)

This inspects the `PreToolUse` **path/command STRING**; it never opens a file. It cannot see:

- a path **computed at runtime** — `open(os.path.join(a, b))`, or a literal built by concatenation
  (`'~/.git' + '-credentials'`);
- an indirect read — a script that opens the file (`./dump.sh`), a symlink, or a `git show` form
  whose path prefix it does not parse;
- a relative spelling resolved by the shell after the guard (`cd ~/.config/gh && cat hosts.yml`);
- a `.pem` outside `.ssh/`. #734 did **not** deny the `.pem` suffix: a TLS certificate is commonly
  a `.pem`, and a broad deny would refuse legitimate work. A `.pem` **inside** `.ssh/` denies with
  the rest of the directory;
- a `.env` whose KEY/TOKEN qualifier is not in its name;
- a reader not in its reader set.

The guard is a speed bump for the common mistake. The control is procedural: the fleet passes the
secret to curl as a `-K` config on STDIN (`-K -`), so it is never on the command line and never in
a temp file (#486), and a lane needing a note posted asks the supervisor rather than reading the
store itself (#734).

## 6. Wiring

The guard is registered in the shipped `hooks.json` twice — under `matcher:
"Read|Grep|Glob|NotebookRead"` (after `clean-room-guard.sh`) and under `matcher: "Bash"` (after
`credential-argv-guard.sh`). Its behavioural proof runs in the existing required `test` stage via
the real-turn test above; no `.gitlab-ci.yml` change is needed, and the file is architect-owned.

Because the live behaviour comes from the **running copy** in `jack-main-ro`, the #734 fix is only
in force once that tree carries the merged hook. That is the sequencing the issue names, and §7
records the procedure for the real-lane-turn proof.

## 7. The real-lane-turn proof (#734)

Requested by the issue: *"Prove it with one real lane turn, since a merged guard is only live once
the running copy has it (jack-main-ro)."* A merged guard is inert until the lane's own tree has it.

**Procedure, post-merge only.** Before merge the running lane copy still has the old hook, so a
real turn proves the *old* behaviour, not this one.

1. Merge the `by-jack` MR, then confirm the merge sha is on `jack-main-ro`:
   `git -C <jack-main-ro> log --oneline -1 -- .claude-local/plugins/.../credential-file-guard.sh`.
2. In a **lane** session running from `jack-main-ro`, issue one tool call that would read a planted
   fake store — e.g. `cat $SCRATCH/.git-credentials` with a fake token in it — and one ordinary
   read as the control (`cat README.md`).
3. **Pass:** the first call returns a tool error carrying `credential-file-guard:` and the "ask the
   supervisor" sentence, and the tool runner was never reached; the second succeeds. **Fail:** the
   first call returns file contents (the lane's copy is stale — check step 1), or the second is
   refused too (the guard over-fired).
4. Record the transcript excerpt with the fake token still fake.

Never plant a *real* credential for this proof; the scratch HOME holds an obvious fake.
