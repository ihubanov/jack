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

## Keep the loaded copy fresh (#477)

The marketplace source is THIS tree, but a session loads the installed copy under
`~/.claude-local/plugins/cache/jack-local/jack-dev/<version>/`. That cache is keyed by the
`version` in `.claude-plugin/plugin.json`; while the version does not move, a version-keyed refresh
cannot notice that the content did. This actually happened: the cache served a 2026-09-30 snapshot
for weeks after `ops/ci-watch.py` and the #477 work loop landed, so lanes kept watching the pipeline
`status` and missed early blocking reds.

```
python3 ops/jack-plugin-freshness.py --check     # non-zero on source/stamp/cache drift
python3 ops/jack-plugin-freshness.py --install   # replace the registered cache from this tree
python3 ops/jack-plugin-freshness.py --stamp     # only as part of a deliberate plugin change
```

`--check` recomputes a sha256 over this plugin's files and compares it to the checked-in
`ops/jack-plugin.stamp`; where a claude-local registry exists it also compares the installed cache
byte-for-byte and names every differing, missing or extra file. `--install` is the refresh path and
never edits the repo — run it from a plain terminal after merging a plugin change. A running session
keeps the copy it loaded at startup, so the refresh takes effect on the NEXT session.

CI runs `--check --no-cache`: the runner has no plugin install, so that job proves the source
matches its stamp and version, not that any particular host's cache is fresh.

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

## Behavioral oracle (captured fixtures only)
Lanes consume **captured fixtures only** (#439). The guard now REFUSES both reading the reference
source tree **and running the reference CLI** in every shape (direct `run.sh` / `dist/cli`,
`probe-reference.sh`, `bash -c`, heredoc, `$(...)`, `exec`/`nohup`/`xargs`/`find -exec`,
env-sourced or variable-assembled paths). If a capture is missing, **ask the supervisor**.

Capture is a supervisor/operator step, not a lane step: run
`.claude-local/capture/probe-reference.sh` from a plain terminal (it is outside `--plugin-dir`,
and the guard denies its name from any Claude session), then hand the fixture to the lane. The
exact reference revision is pinned in `reference.lock`; re-capture before grading if it advances.

## Verified (2026-09-30)
- **`--plugin-dir <plugin>` loads it** — `plugin list` shows `jack-dev@inline` → ✔ loaded.
  `run-jack-session.sh` always passes `--plugin-dir`, so team sessions are
  guaranteed to get the plugin. **This is the reliable path.**
- **The `.claude-local/settings.json` marketplace route is not picked up** in a non-interactive
  `plugin list` (tried relative *and* absolute paths — no change). Project-scope settings look
  trust-gated. Treat that route as best-effort; rely on `--plugin-dir`.
- **Hook scripts verified**: `clean-room-guard.sh` denies Read/Grep/`cat` of the reference tree
  AND denies every probed way of running the reference CLI (see `--self-test`). Output schema
  matches claude-local (`hookSpecificOutput.permissionDecision` + `permissionDecisionReason`).
  (Note: the first version was an accidental no-op — a `python3 - <<'PY'` heredoc consumed the
  hook JSON from stdin. Fixed and retested.)
