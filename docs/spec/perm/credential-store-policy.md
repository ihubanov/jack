# Spec: Credential-store policy floor — refuse reads of stored credentials (#438)

**Area:** `area::perm` · **Issue:** #438 · **Status:** in-tree policy rule (not a reference execution)
**Seam:** `jack_perm::CredentialStoreEngine`, a `PermissionEngine` decorator
(`crates/jack-perm/src/credentials.rs`)
**Wired at:** `crates/jack-cli/src/turn.rs` (`-p` rail) and `crates/jack-cli/src/interactive.rs`
(both outermost, so sub-agents inherit it — they are built from the lead's engine)
**Witness:** `credential_store_floor_is_wired_over_the_production_engine`
(`crates/jack-cli/src/turn.rs`) and the `jack-perm` unit tests in `credentials.rs`

> A **Jack-side** policy rule, not an observation of the reference CLI. It is the policy-layer
> twin of the shipped `credential-file-guard.sh` `PreToolUse` hook (#430,
> `docs/spec/hooks/credential-file-guard.md`): the hook inspects the tool input at the hook seam;
> this denies through the ordinary `Decision::Deny` path so the tool never runs.

---

## 1. Why a policy rule

Issue #438: a lane tried to `cat` the glab config for its token because no authenticated way to
reach GitLab was at hand. The #430 hook refused it (no secret was read), but the operator ruled
that the refusal must be **policy**, not model judgement that a hook merely catches. A tool result
is re-sent to the model on every later request of the session, so one credential read leaks the
secret into the transcript for the rest of the run.

## 2. Deny contract

`CredentialStoreEngine` returns `Decision::Deny` (reason prefix `credential-store-guard`) when the
request is a read of a credential store. Every other request is deferred to the inner engine
unchanged, so mode/rule verdicts are untouched.

| Tool | Denied when |
|---|---|
| `Read`, `NotebookRead` | `file_path` names a credential store |
| `Grep`, `Glob` | `path` / `file_path` names a credential store (file or its directory) |
| `Bash` | a segment's command position is a file READER (`cat`, `head`, `sed`, `grep`, `jq`, … or a `git` plumbing reader) naming a credential store |

A **credential store** is, case-insensitively:

- `$HOME/.git-credentials`, `$HOME/.netrc` / `_netrc`;
- `~/.config/gh` (the `gh` hosts file and the whole directory);
- `~/.config/glab-cli` (the `glab` config and the whole directory);
- `~/.docker` (the `docker` config and the whole directory);
- a **token-like file under `~/.config/**`** — basename carrying `token`, `secret`, `credential`,
  `passw`, `apikey` / `api-key`, or `keyring` — and the `~/.config` tree itself, because a search
  rooted there would read whatever token-like file it holds.

Matching is on the **string** the model supplied, so an absolute path and the `~`-spelled form are
both recognised. The guard never expands or opens the path; the refusal says which rule fired and
why (a credential store), and echoes no file content.

## 3. Allow contract (the control)

| Input | Result |
|---|---|
| `Read /home/me/project/README.md` | allow — an ordinary source file |
| `Read /home/me/.gitconfig` | allow — Git config, not the credential store |
| `Read /home/me/project/tokens.md` | allow — token-named but OUTSIDE `~/.config` |
| `Grep` with `path: /home/me/project/docs` | allow |
| `cat README.md`, `glab mr list` | allow |
| `grep -c netrc docs/notes.md` | allow — the WORD, not the path |

A floor that only ever denies is not a floor; every allow case above is pinned by the
`credentials.rs` unit tests.

## 4. Mode interaction

The decorator is **outermost** and **deny-only** (it never returns `Ask`), so it refuses a
credential read in **every** mode, including `bypassPermissions` / `--no-guardrails` — matching the
unconditional #430 hook. A leaked secret in the transcript is a security event, not a permission
preference, so it is not subject to the bypass toggle.

## 5. Declared limits (not invented)

This inspects the tool-input **string** only, exactly as the #430 hook does: an indirect read
through a script (`./dump.sh`), a symlink, or a reader outside its set is not visible. It is a
policy floor over the common mistake, not a kernel boundary. The control remains procedural: the
fleet keeps its secret in a 0600 `curl -K` config and passes only its PATH.
