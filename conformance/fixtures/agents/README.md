# conformance/fixtures/agents

Reference-side captures for issue **#12** (`docs/spec/agents/skills-subagents-teams.md`) —
the Skills / subagents / teams surface.

| File | What it is |
|---|---|
| `tools-agents.json` | The agents/teams/skills tool **definitions** (`Agent`, `TeamCreate`, `TeamDelete`, `SendMessage`, `ListPeers`, `Skill`) with full `description` + `input_schema`, extracted from a captured `POST /v1/messages` body. |
| `startup-log.txt` | Curated extract of the reference's own `--debug` startup log: skill/agent load paths, counts, teammate mode, inbox socket, hot-reload watch. |
| `tools-agents.meta.json` | Runner manifest (pending) for `tools-agents.json`. |
| `177-bundled-command-behaviour.txt` | **#177** — what the four operator-approved bundled commands DO when invoked (execution capture, no source read): `remember`/`verify`/`loop` return `Unknown skill: <name>` with no model request; `/orchestrate` injects a usage template (no args) or a `# Orchestrated Analysis:` block (with args). Manifest: `177-bundled-command-behaviour.meta.json`. |
| `177-bundled-command-behaviour.meta.json` | Manifest for the above — records the capture conditions and the declared non-coverage (unreached three; empty-cwd step results; the `Synthesis failed` line is an instrument artifact). |

## How they were captured

Oracle = the reference entrypoint run directly (not `run.sh`, which suppresses stderr):

```
node <reference-tree>/dist/cli.mjs --debug -p "hello"     # with a controlled CLAUDE_CONFIG_DIR + cwd
```

with `ANTHROPIC_BASE_URL` pointed at [`conformance/tools/capture_gateway.py`](../../tools/capture_gateway.py),
which records the request body (→ the `tools` array) and returns a minimal SSE turn so the run completes.

`--debug` writes to `<config-home>/debug/<session>.txt` (and `/debug/latest`) — **not** to stderr.

Captured against `claude-local` @ `77c04285d2e48c3cc1f7aa08d6bd65918097e9d8`.

## Conformance intent

These are **reference-side** observations: Jack's agent/team/skill runtime lands later (jack-agents,
`/parallel-work`), so the manifests are `pending` until Jack reproduces the surface. The tool
definitions in `tools-agents.json` are the grading target for the model-facing `Agent`/`Team*`/
`SendMessage`/`Skill` schemas.
