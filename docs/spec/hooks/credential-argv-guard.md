# Spec: Credential-argv guard — keep a secret off the command line (#401)

**Area:** `area::hooks` · **Issue:** #401 · **Status:** in-tree guard (not a reference execution)
**Seam:** shipped `PreToolUse` (Bash) hook, `.claude-local/plugins/jack-marketplace/plugins/jack-dev/hooks/credential-argv-guard.sh`
**Fixture:** `conformance/fixtures/hooks/credential-argv-guard.json`
**Witness:** `the_shipped_credential_guard_refuses_credential_argv_in_a_real_turn`
(`crates/jack-core/src/hooks.rs`) — required `test` stage

> This page records a **Jack-side** guard, not an observation of the reference CLI. It exists
> because a real lane put a live token on a command line (#389, filed as #401); the contract it
> pins is the guard's own deny/allow behaviour, proven at the turn seam built from the shipped
> plugin root.

---

## 1. Why a hook can enforce this now

Before #388 the `PreToolUse` seam was notification-only: a hook's `permissionDecision: deny` was
parsed and dropped, so a guard could *print* a refusal while the command ran anyway
(`docs/provenance/hooks/388-pre-tool-use-enforcement.md`). #388 made the seam **synchronous on the
turn path** — a `PreToolUse` deny returns an `is_error` `tool_result` carrying the hook's reason
**without running the tool**. That is the capability this guard uses; it adds no new enforcement
path.

## 2. The observed incident this closes

Observed 2026-10-30 11:14Z in lane J2 (#389): a worker's poll script ran `git credential fill`,
kept the password in a shell variable, and passed it as `curl -H "PRIVATE-TOKEN: …"`. The header
is argv, so the secret was visible in the process list on every call. The safe wrapper — a 0600
`curl -K <cfg>` whose header lives in the file — was available and unused. Killing the script did
not reach the worker; it re-created and re-ran it.

## 3. Deny contract

The guard reads the `PreToolUse` payload's `tool_input.command`, lower-cases it for matching, and
emits the nested deny form:

```json
{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny",
 "permissionDecisionReason":"credential-guard: … (#401)"}}
```

| Arm | Matches | Reason |
|---|---|---|
| resolve | `git credential fill`, `git credential approve`, `git credential store` | a secret is about to become shell text |
| header | `PRIVATE-TOKEN:` anywhere, or `Authorization: Bearer\|Basic\|Token` | a token-bearing header is on argv (visible in `ps`) |
| query | `private_token=`, `access_token=` | a token in the URL query string on argv |
| basic auth | `curl`/`wget` with `-u user:pass` or `--user=user:pass` | basic-auth credentials on argv |
| reveal (#430) | `glab config get token`, `gh auth token`, `glab`/`gh` `auth status --show-token` (or `-t`) | a stored credential is about to be printed into the transcript |

The basic-auth arm is **scoped to `curl`/`wget`** so an unrelated `-u` flag with a colon later in
its argument (e.g. `sort -u /tmp/a:b`) does not false-positive.

The reveal arm is **scoped to those exact subcommands + key/flag**, never a bare `\bglab\b`/
`\bgh\b`: an ordinary call (`glab mr list`, `gh pr view`, an unmasked `auth status`, `glab config
get editor`) passes. Because matching runs over the whole command string, the same text behind a
wrapper (`bash -lc '…'`, `env X=1 …`, `timeout 10 …`, `sudo …`) is caught without tokenizing — the
inner subcommand is still a substring of the string.

## 4. Allow contract (the control)

Ordinary commands pass, including the safe wrapper:

| Command | Result |
|---|---|
| `curl -s -K /tmp/jack-gl-abc.cfg https://…/api/v4/user` | allow — the config carries the header, argv carries only the path |
| `curl -s -K /tmp/jack-gl-abc.cfg -X POST --data 'x=1' https://…` | allow |
| `git status` | allow |
| `grep -c PRIVATE-TOKEN NOTES.md` | allow — the word without a header colon |
| `sort -u /tmp/a:b` | allow — the `-u` false-positive guard |
| `glab mr list`, `gh pr view 123` | allow — ordinary CLI calls |
| `glab auth status`, `gh auth status` | allow — masked (no `--show-token`/`-t`) |
| `glab config get editor` | allow — a non-secret key |

## 5. What proves it

- **Its own `--self-test`** runs the script by absolute path over both arms (15 deny shapes, 10
  allow shapes) and reports each. It is negative-controlled: perturbing the header arm in a copy
  makes exactly the `PRIVATE-TOKEN header` case FAIL and the self-test exit 1 (measured
  2026-10-30 in this worktree). The #430 reveal arm is negative-controlled the same way: with
  `if False:` substituted for its `re.search(...)` condition in a same-named copy, exactly the 7
  reveal deny cases print `FAIL: expected deny, got allow` and the self-test exits 1 while the
  other 18 stay `ok` (measured 2026-10-30 in this worktree).
- **The CI witness** replays every case in
  `conformance/fixtures/hooks/credential-argv-guard.json` through a real one-tool turn at the
  session seam (`open_session_seam` → `session_hooks` → `merge_plugin_hooks`, the shipped
  `jack-dev` root). For a `deny` case it asserts the tool runner was **never reached** and the
  model-visible `tool_result` carries `credential-guard:`; for an `allow` case it asserts the
  runner **was** reached. A blanket refusal therefore cannot pass.
- **Shipped executable:** the `clean-room-guard-selftest` job asserts every
  `.claude-local/.../hooks/*.sh` is mode `100755` in git, so the new script cannot ship inert.

## 6. Declared limits (not invented)

The guard inspects the **command string only**. It cannot see:

- a payload hidden behind `--data @file` or `-F file` (the bytes are in the file, not argv);
- a variable resolved earlier (`T=$(…); curl -H "PRIVATE-TOKEN: $T"` — this **is** caught by the
  header arm because the literal `PRIVATE-TOKEN:` appears, but a fully indirect form that never
  spells the header is not);
- an encoded or split spelling of a header name.

The guard is a speed bump for the observed mistake. The control is procedural: use the 0600
`-K` config, pass only its path, never echo or interpolate the secret.

## 7. Wiring and CI proposal

The guard is added to the `PreToolUse` / `matcher: "Bash"` list in the shipped `hooks.json` after
`no-local-build.sh`. Its behavioural proof runs in the existing required `test` stage via the
real-turn test above. A dedicated lint row that runs `credential-argv-guard.sh --self-test` is
**proposed** in the MR comment as an exact job block: `.gitlab-ci.yml` is architect-owned, so this
lane does not edit it.
