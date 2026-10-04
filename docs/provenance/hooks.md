# Provenance — hooks

Observation-backed provenance for the **hooks** area (spec: `docs/spec/hooks/`). Append-only; add a row for each behavior. Part of the split index at `docs/provenance.md`.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-04 | Hook config schema: settings `hooks: {"<Event>":[{"hooks":[{"type":"command","command","timeout"}]}]}`; events in use `SessionStart`/`SessionEnd` | read-only inspection of a live settings.json | `docs/spec/hooks/hook-events.md` §1 | `hooks/hooks-config-schema.json` |
| 2026-10-04 | Command hooks receive event JSON on stdin; six events fire in order `SessionStart→UserPromptSubmit→PreToolUse→PostToolUse→Stop→SessionEnd` | configured dump hooks, ran one tool-using `-p` turn | §2, §3 | `hooks/hook-payloads.json` |
| 2026-10-04 | Per-event payload fields: common `{session_id,transcript_path,cwd,hook_event_name}` + `source` / `prompt` / `{tool_name,tool_input,tool_use_id}` / `{tool_response}` / `{stop_hook_active,last_assistant_message}` / `reason` | captured each hook's stdin | §3 | `hooks/hook-payloads.json` |
| 2026-10-04 | `--include-hook-events` emits `system`/`hook_started` + `system`/`hook_response` stream records (`hook_id`,`hook_name`,`hook_event`,`exit_code`,`outcome`,…) | ran with `--output-format stream-json --include-hook-events --verbose` | §4 | `hooks/stream-hook-events.json` |
| 2026-10-04 | `--print` + `--output-format stream-json` requires `--verbose` (else exit 1, `Error: … requires --verbose`) | executed without `--verbose` | §4 | `hooks/stream-hook-events.json` (`cli_error_recorded`) |
| 2026-10-04 | SessionStart hook is the session-registration step producing `sessions/<pid>.json` | live settings maps SessionStart→register.sh; registry entries exist (#3 §8) | §5 | `hooks/hooks-config-schema.json` |
| 2026-10-04 | **PreToolUse hook control**: a command hook printing `{"decision":"block","reason":"<text>"}` on **stdout** **blocks** the tool call — it does not run, and the model's `tool_result` is `is_error:true` with **content = the `reason`** | ran the reference with a PreToolUse hook emitting the decision; read the transcript | `docs/spec/hooks/hook-events.md` §8 | `hooks/hook-control.json` |
| 2026-10-04 | PreToolUse hook **approve**: `{"decision":"approve"}` on stdout → the tool **runs** (no block) | ran the reference with an approving PreToolUse hook | §8.1 | `hooks/hook-control.json` |
| 2026-10-04 | Hook **fail-open**: a PreToolUse hook that **exits non-zero** does **not** block — the tool ran and the turn proceeded (matches plan §5) | ran the reference with a failing PreToolUse hook | §8.1 | `hooks/hook-control.json` |
| 2026-10-04 | Hook **`matcher`** is a **tool-name filter**: `{"matcher":"Read","hooks":[…]}`, then a **Bash** call → the hook **did not fire** (log empty) | ran the reference with a matcher-restricted hook | §8.1 | `hooks/hook-control.json` |
