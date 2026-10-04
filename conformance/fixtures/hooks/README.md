# conformance/fixtures/hooks

Evidence for issue **#6** (`docs/spec/hooks/hook-events.md`). All of it is **observed** by
configuring command hooks and running `-p` turns against a controlled
`CLAUDE_CONFIG_DIR`/`HOME`/cwd, then reading the payload each hook received on stdin — no
reference source was read.

| File | What it is |
|---|---|
| `hooks-config-schema.json` | The `settings.json` `hooks` schema, observed from a live settings.json (the reference's own `SessionStart`/`SessionEnd` entries) |
| `hook-payloads.json` | The exact JSON payload each event delivers on a command hook's stdin, for the six events that fired in a one-tool `-p` turn |

## Capture instrument

`dump.sh <Event>` — a command hook that reads its stdin and appends `=== <Event> ===` + the
payload to a log. Configured per event in a settings file passed with `--settings <file>`.

## Controlled run (for reproduction)

```
CLAUDE_CONFIG_DIR=/tmp/jhook/cfg HOME=/tmp/jhook/home   # cwd = /tmp/jhook/cwd
node <reference>/dist/cli.mjs -p "Use the Bash tool to run exactly: echo hook6. Then reply done." \
  --session-id <uuid> --permission-mode bypassPermissions --settings /tmp/jhook/core.json \
  --output-format json
```

Events that fired, in order: `SessionStart` → `UserPromptSubmit` → `PreToolUse` → `PostToolUse`
→ `Stop` → `SessionEnd`. `Notification`/`SubagentStop`/`PreCompact` produced no payload here.

Captured against reference commit `77c04285d2e48c3cc1f7aa08d6bd65918097e9d8` (see `reference.lock`).
