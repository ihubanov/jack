---
name: plugin-hooks
description: Declare and write plugin hooks — the nine events, the stdin payload, `$JACK_PLUGIN_ROOT`, the 10s budget, the exit-code and JSON decision forms, and the refusal that reaches the model.
---

# Plugin hooks — intercept with a script

A hook is a program Jack runs at a named event. It reads a JSON payload on stdin and answers with an
exit code and/or JSON on stdout.

`hooks/hooks.json` is the only hook file Jack reads. Both hand-written shapes are accepted — a
`command` under a matcher's `hooks`, or directly under the event:

```json
{ "hooks": { "PreToolUse": [ { "matcher": "Bash", "hooks": [ { "type": "command", "command": "$JACK_PLUGIN_ROOT/guard.sh" } ] } ] } }
```

## The events

`SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `Stop`,
`SessionEnd`, `Notification`, `SubagentStart`, `SubagentStop`.

`PreCompact` is recognised but **unsupported** — the self map lists it under `unsupported_events`;
do not hang behaviour off it.

## Writing the script

- Read the payload as JSON on stdin. It carries `session_id`, `hook_event_name`, `cwd`, and per
  event the tool fields (`tool_name`, `tool_input`, `tool_use_id`) or `prompt` / `message`.
- A call made **inside a subagent** also carries `agent_id` and `agent_type`; the lead's own call
  carries neither. Use the pair to tell a child from the lead — a lead's call has no `agent_id` at
  all, not a `main` value (#310).
- Reference the root as `$JACK_PLUGIN_ROOT`, in `${…}` or `$…` form. The variable is set in the
  hook's own environment (`PLUGIN_ROOT_ENVS`, `crates/jack-core/src/hooks.rs`).
- Answer inside the hook's own time limit: **10 seconds** by default (`HOOK_BUDGET`), or the
  timeout the entry declares in its `"timeout"` field - the same value the runtime and
  `plugin validate` both hold it to (`crates/jack-cli/src/plugin_validate.rs`). A slower
  hook is killed and reported.

## Two ways to answer

**Exit code**, the portable form:

- `0` — carry on;
- `2` — **deny**. For `PreToolUse` the call is refused and your stderr text is handed to the model as
  the tool result, so say why in the child's own words;
- anything else — a crash a session will meet.

**JSON on stdout** when you need a verdict plus a reason:

```json
{ "hookSpecificOutput": { "permissionDecision": "deny", "permissionDecisionReason": "…" } }
```

`deny` and `allow` are the decisions parsed (`hooks.rs`, the `match` on `"deny"` / `"allow"`).

A **denied** `PreToolUse` call never reaches the tool runner — so a guard that writes a marker as
proof must expect the marker to be absent on a deny.

## Contract rules

- **Read-only by preference.** A hook that edits the tree can fight the turn it observes.
- **A hook is fire-and-forget for the normal path.** To *read* an outcome, use the synchronous
  `decide` seam, not `emit`.
- **Exit 2 covers both conventions** in one place: validate accepts exactly `0` and `2` on a sample
  event and fails anything else, so a script that always exits `0` and never denies will not be
  caught by validate and must be proven by a test of its own.

## Prove it

`jack plugin validate <dir>` runs every hook against a sample payload of its own event and requires
`0` or `2` inside the budget. It proves the script *starts and answers*; it does not prove the
decision is right. For that, also assert the deny/allow behaviour directly (see the `plugin-testing`
skill).
