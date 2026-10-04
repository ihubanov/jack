# Provenance — perm

Observation-backed provenance for the **perm** area (spec: `docs/spec/perm/`). Append-only; add a row for each behavior. Part of the split index at `docs/provenance.md`.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-04 | `--disallowedTools <name>` / settings `permissions.deny ["Bash"]` → tool call fails as unknown tool (`<tool_use_error>Error: No such tool available: Bash</tool_use_error>`, no `permission_denials` entry) | executed with/without the flag, read transcript+result | `docs/spec/perm/permission-model.md` §3.1 | `perm/deny-outcomes.json`, `perm/tool-surface-controls.json` |
| 2026-10-04 | Scoped settings deny `permissions.deny ["Bash(echo:*)"]` → tool stays, matching call refused (`Permission to use Bash with command echo deny-scoped has been denied.`) + `permission_denials` entry | executed, read transcript+result | §3.2 | `perm/deny-outcomes.json` |
| 2026-10-04 | Bash reaching outside the session working dirs is blocked (`… was blocked. For security, Claude Code may only list files in the allowed working directories for this session: '<cwd>'.`) + `permission_denials` entry | executed `ls -la <path-outside-cwd>` | §3.3 | `perm/deny-outcomes.json` |
| 2026-10-04 | `--allowedTools Read` does NOT restrict other tools (Bash still runs) — allow list, not whitelist | executed, read result | §2 | `perm/tool-surface-controls.json` |
| 2026-10-04 | `permission_denials` result field = array of `{tool_name, tool_use_id, tool_input}`; empty when nothing denied | result JSON of P3–P8 | §4 | `perm/deny-outcomes.json` |
| 2026-10-04 | `toolUseResult` is an object on success (`{stdout,stderr,interrupted,isImage,noOutputExpected}`) and a **string** `"Error: "+content` on error/deny | read transcripts of success + deny runs | §5 | `perm/deny-outcomes.json` |
| 2026-10-04 | Workspace trust + persistent per-project allow list live in `.claude.json` `projects["<cwd>"]`: `hasTrustDialogAccepted` (bool), `allowedTools` (array) | read-only inspection of established `.claude.json` | §6 | `perm/README.md` |
| 2026-10-04 | Safe Bash runs under `default`/`bypassPermissions`/`dontAsk`/`plan`/`acceptEdits` in `--print`; trust dialog skipped with `--print` | executed each mode; `--help` text | §1 | `perm/tool-surface-controls.json` |
| 2026-10-04 | Permission-gated tool-call path (issue #31): `ToolRuntime` consults the engine before dispatch — `Deny` (and a headless `Ask`) returns a denial **without running** the tool; an unregistered name yields "No such tool available: <name>" | Reproduces the observed deny surface (a refused call does not execute and is surfaced); `deny-outcomes.json` (tool-unavailable / scoped-rule-denied) | `docs/spec/perm/permission-model.md` §3 | `perm/deny-outcomes.json` |
