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
| 2026-10-04 | Hook **control contract — PreToolUse deny** (feeds #66): a hook printing `{"decision":"block","reason":"<text>"}` on stdout **blocks** the tool call — it does not run; `tool_result{is_error:true, content:<reason>}`. PreToolUse stdin payload confirmed | reference run with a PreToolUse command hook emitting a decision JSON | `docs/spec/hooks/hook-events.md` §8 | `hooks/hook-control.json` |
