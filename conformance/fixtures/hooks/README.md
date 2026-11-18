# conformance/fixtures/hooks

Evidence for issue **#6** (`docs/spec/hooks/hook-events.md`). All of it is **observed** by
configuring command hooks and running `-p` turns against a controlled
`CLAUDE_CONFIG_DIR`/`HOME`/cwd, then reading the payload each hook received on stdin — no
reference source was read.

| File | What it is |
|---|---|
| `hooks-config-schema.json` | The `settings.json` `hooks` schema, observed from a live settings.json (the reference's own `SessionStart`/`SessionEnd` entries) |
| `hook-payloads.json` | The exact JSON payload each event delivers on a command hook's stdin, for the six events that fired in a one-tool `-p` turn |
| `hook-control.json` | The `PreToolUse` decision contract — a hook's stdout JSON can **block** (`{"decision":"block","reason":…}`) or allow (`{"decision":"approve"}`) a tool call (`hook-events.md` §8) |
| `stream-hook-events.json` | The `hook_started`/`hook_response` `type:"system"` records `--include-hook-events` interleaves into the stream (`hook-events.md` §4) |
| `subagent-start.json` | The `SubagentStart`/`SubagentStop` payloads a real subagent spawn fires (`hook-events.md` §3.1, #174). Captured by EXECUTING the reference (`Agent` call); no reference source read |
| `dump-hooks.meta.json` | **Active** case (`kind: cli`): `jack --dump-hooks --json` reports a configured `PreToolUse` hook |
| `dump-hooks-via-config.meta.json` | **Active** case (`kind: cli`): the same via a config-home `settings.json` |
| `subagent-start.meta.json` | **Pending** case (`kind: cli`, source `reference`): the firing contract above, tracked here because Jack's bus does not yet FIRE `SubagentStart` on a real spawn — the residual is #174 (jack-core). Listed and counted by the runner, never dropped |
| `child-seam-sequence.json` | **Jack-side** observation, not a reference capture: the `PreToolUse`/`PostToolUse` sequence Jack's dispatch seam fires at the child process boundary, plus the control arm's absence (`docs/spec/hooks/dispatch-seam.md`). **Generated**, not hand-written: `ops/capture-child-seam-fixture.py` builds it from the `test` job's `artifacts/child-seam/` (`firing.log` = the raw child lines, `control.log` = the control arm's evidence). Tagged with the Jack sha it was observed at (`e30a4362`); provenance in `docs/provenance/hooks/256-turn-events.md` |
| `hook-kinds-prompt.json` + `.meta.json` | **Pending** case (`kind: cli`, source `reference`): what a `type:"prompt"` hook does — the ONE model request it issues (no tools, `output_config.format` JSON schema `{ok,reason,impossible?}`), the system text, the `ok` verdict semantics, the `Operation stopped by hook: <reason>` block strings, and the fail-open defaults (`hook-kinds.md` §2, #572 §5) |
| `hook-kinds-agent.json` + `.meta.json` | **Pending** case (`kind: cli`, source `reference`): what a `type:"agent"` hook does — the tool-using sub-run (10 tools) whose verdict must arrive as a `StructuredOutput` tool call, the distinct `Agent hook condition was not met:` block text, and the fail-open default when no structured output arrives (`hook-kinds.md` §3, #572 §5) |
| `hook-kinds-http.json` + `.meta.json` | **Pending** case (`kind: cli`, source `reference`): what a `type:"http"` hook does — the `POST` the CLI itself makes to an absolute `url` (headers, verbatim event body), the `decision`/`permissionDecision` verdict vocabulary (NOT `ok`), the status gate, and the fail-open defaults (`hook-kinds.md` §4, #572 §5) |
| `credential-argv-guard.json` | **Jack-side contract**, not a reference capture: the shipped `credential-argv-guard.sh` deny/allow matrix (`docs/spec/hooks/credential-argv-guard.md`, #401). Replayed through the shipped `jack-dev` plugin root by `the_shipped_credential_guard_refuses_credential_argv_in_a_real_turn` (`crates/jack-core/src/hooks.rs`); tokens in the cases are obvious fakes |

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
