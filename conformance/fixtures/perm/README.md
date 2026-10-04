# conformance/fixtures/perm

Evidence for issue **#5** (`docs/spec/perm/permission-model.md`). All of it is **observed** by
running the reference entrypoint with a controlled `CLAUDE_CONFIG_DIR` + cwd and
`--output-format json`, then reading the session transcript and the result JSON — no reference
source was read.

| File | What it is |
|---|---|
| `deny-outcomes.json` | The three observed DENY outcomes (tool-unavailable / scoped-rule-denied / working-directory-containment) with byte-exact messages, the record-level `toolUseResult` shape, and the `permission_denials` element shape |
| `tool-surface-controls.json` | What each control does: `--allowedTools` (allow, not whitelist), `--disallowedTools` (disables tool), settings `permissions.deny` (bare vs scoped), and the modes that let a safe command run |

## Controlled runs (for reproduction)

All runs: `node <reference>/dist/cli.mjs … -p "<Use the Bash tool to run exactly: …>"
--session-id <uuid> --output-format json`, with `CLAUDE_CONFIG_DIR=/tmp/jperm/cfg
HOME=/tmp/jperm/home`, cwd `/tmp/jperm/cwd`.

- **P1** `--permission-mode default` — Bash runs (safe command), `permission_denials []`.
- **P4** `--settings '{"permissions":{"deny":["Bash"]}}'` — tool unavailable.
- **P5** `--allowedTools Read` — Bash still runs (allow list ≠ whitelist).
- **P6** `--permission-mode dontAsk` — Bash runs.
- **P7** `--permission-mode default`, command inspects a path outside cwd — **wd-containment deny**
  (populates `permission_denials`).
- **P8** `--settings '{"permissions":{"deny":["Bash(echo:*)"]}}'` — **scoped-rule deny**.
- **P9/P10** `--permission-mode plan` / `acceptEdits` — safe command runs in `--print`.

Captured against reference commit `77c04285d2e48c3cc1f7aa08d6bd65918097e9d8` (see `reference.lock`).
