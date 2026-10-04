# Provenance — agents

Observation-backed provenance for the **agents** area (spec: `docs/spec/agents/`). Append-only; add a row for each behavior. Part of the split index at `docs/provenance.md`.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-04 | Skills load from managed/user/project dirs (`Loading skills from: managed=/etc/claude-code/.claude-local/skills, user=<config-home>/skills, project=[<cwd>/.claude-local/skills]`); the project layer is cwd-only | reference `--debug` log (controlled config home, project skill present) | `docs/spec/agents/skills-subagents-teams.md` §1.1 | `agents/startup-log.txt` |
| 2026-10-04 | Skills are accounted per source and as unconditional/conditional (`Loaded N unique skills (…, managed:, user:, project:, additional:, legacy commands:)`); the reference ships 14 bundled + 1 builtin plugin skill | reference `--debug` log | §1.2, §1.3 | `agents/startup-log.txt` |
| 2026-10-04 | Skills reach the model as an incremental attachment (`Sending N skills via attachment (initial, N total sent)`) — progressive disclosure; skill/command dirs are hot-reload watched | reference `--debug` log | §1.4, §1.6 | `agents/startup-log.txt` |
| 2026-10-04 | Agent definitions load from `<config-home>/agents` and `/etc/claude-code/.claude-local/agents` | reference `--debug` log (rg search paths) | §2.1 | `agents/startup-log.txt` |
| 2026-10-04 | Agents/teams/skills tools `Agent`,`TeamCreate`,`TeamDelete`,`SendMessage`,`ListPeers`,`Skill` — names, descriptions, `input_schema` (e.g. `Agent.isolation` enum `worktree`; `SendMessage.message` string-or-object; `Agent` params description/prompt/subagent_type/model/run_in_background/name/team_name/mode/isolation) | captured `POST /v1/messages` body via the capture gateway | §2.2, §3.1, §3.2 | `agents/tools-agents.json` |
| 2026-10-04 | Teammate mode is read from config and defaults to `auto` (`[TeammateModeSnapshot] Captured from config: auto`); each session binds a UDS inbox at `/tmp/claude-local-<uid>/<pid>.sock` | reference `--debug` log | §3.3, §3.4 | `agents/startup-log.txt` |
| 2026-10-04 | Skill **discovery + malformed handling** (feeds #67): one skill per `<dir>/SKILL.md`; a valid + a no-frontmatter + an unterminated SKILL.md all **loaded** (`Loaded 3 unique skills … user: 3`) — the reference **tolerates** malformed frontmatter (no skip/warn) | reference `--debug` log, controlled config home | `docs/spec/skills/skill-loader.md` §1, §3 | `skills/skill-loader.json` |
