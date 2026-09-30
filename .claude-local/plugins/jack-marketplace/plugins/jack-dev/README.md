# jack-dev — the Jack autonomy harness

A project-scoped claude-local plugin. Every session started inside this repo loads it, so all
team sessions share the same roles, work loop, and guards.

## What's in it
- `agents/` — the team roles as subagents: `jack-architect`, `jack-spec`, `jack-core`,
  `jack-tools`, `jack-tui` (MCP/QA/crown-jewels roles are added when they fire, per the plan).
- `skills/` — the work loop: `next`, `work-issue`, `write-spec`, `capture-fixture`,
  `clean-room-check`, `milestone-gate`, and `parallel-work`.
- `commands/` — entry points: `/next`, `/claim`, `/standup`, `/gate`.
- `hooks/` — machine-enforced guards: `clean-room-guard.sh` (denies the reference source tree),
  `main-protect.sh` (no commit/push to main), `provenance-remind.sh`.
- `tasks/` — scheduled helpers: `standup.sh`, `ci-watch.sh`.

## Install
Enabled project-wide via `.claude-local/settings.json` (a `directory`-sourced marketplace named
`jack-local` exposing the `jack-dev` plugin). As a guaranteed fallback, `run-jack-session.sh`
also passes `--plugin-dir` explicitly.

## Verify on first run
Two things depend on claude-local's exact plugin contract — confirm them the first time a
session loads this plugin, and fix here if they differ:
1. **Hook envelope** — `hooks/hooks.json` uses the `{ "hooks": { <event>: [...] } }` wrapper and
   hook commands use `${CLAUDE_PLUGIN_ROOT}`. Confirm the plugin-root variable name and the
   PreToolUse deny schema (`hookSpecificOutput.permissionDecision`) match this build.
2. **Directory marketplace path** — `source: { "source": "directory", "path": ... }` must
   resolve relative to the repo root. If it does not, switch to an absolute path or use
   `--plugin-dir`.

## Clean-room
The `clean-room-guard` hook enforces the plan's §2 by machine: a session in this repo cannot
read the reference fork's source. Implement from `docs/spec/` + `conformance/fixtures/` only.

## Behavioral oracle (read-blocked, run-allowed)
Fidelity to today's claude-local comes from **observing it, not reading it**. The guard blocks
reading the reference tree but **allows running the reference CLI** — use `tasks/probe-reference.sh`
to run the pinned revision and capture behavior as fixtures. The exact revision is pinned in
`reference.lock`; if claude-local advances, re-capture before grading. See plan §2.6.

## Verified (2026-09-30)
- **`--plugin-dir <plugin>` loads it** — `plugin list` shows `jack-dev@inline` → ✔ loaded.
  `run-jack-session.sh` and `start-team.sh` always pass `--plugin-dir`, so team sessions are
  guaranteed to get the plugin. **This is the reliable path.**
- **The `.claude-local/settings.json` marketplace route is not picked up** in a non-interactive
  `plugin list` (tried relative *and* absolute paths — no change). Project-scope settings look
  trust-gated. Treat that route as best-effort; rely on `--plugin-dir`.
- **Hook scripts verified**: `clean-room-guard.sh` denies Read/Grep/`cat` of the reference tree
  and allows running the reference CLI. Output schema matches claude-local
  (`hookSpecificOutput.permissionDecision` + `permissionDecisionReason`).
  (Note: the first version was an accidental no-op — a `python3 - <<'PY'` heredoc consumed the
  hook JSON from stdin. Fixed and retested.)
