# Provenance — mcp

Observation-backed provenance for the **mcp** area (spec: `docs/spec/mcp/`). Append-only; add a row for each behavior. Part of the split index at `docs/provenance.md`.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-04 | MCP transport config shapes: stdio `{command,args}`, sse `{type:"sse",url}`, http `{type:"http",url}` | configured each via `--mcp-config`, read stream init | `docs/spec/mcp/mcp-client.md` §1 | `mcp/discovery.json` |
| 2026-10-04 | MCP stdio handshake: `initialize`(id 0, protocolVersion 2025-11-25, clientInfo name `claude-code`, caps `roots`+`elicitation`) → `notifications/initialized` → `tools/list`(1) → `prompts/list`(2) → `resources/list`(3) | probe stdio server logging every JSON-RPC line | §2, §3 | `mcp/handshake.json`, `mcp/probe-server-traffic.log` |
| 2026-10-04 | `system/init` stream record carries `mcp_servers:[{name,status}]` (`connected`/`failed`) | run with a live + two unreachable servers | §4 | `mcp/discovery.json` |
| 2026-10-04 | MCP tools are named `mcp__<server>__<tool>` and are DEFERRED (not in the top-level `tools` array; loaded via `find_tools`) | captured model request (29 tools, no mcp__); real-gateway run loaded via find_tools | §5 | `mcp/bridging.json` |
| 2026-10-04 | `mcp__<server>__<tool>` call → MCP `tools/call {name:<tool>,arguments:<input>,_meta:{claudecode/toolUseId,progressToken}}`; result content passes back verbatim | probe server logged the tools/call it received | §6 | `mcp/bridging.json` |
| 2026-10-04 | Agent turn loop (`Agent::run`: stream → assemble → run tools → feed results → repeat) over `dyn Provider`, plus the `ToolRunner` seam and `StubProvider` test double — **no behavior**, Jack's own design (plan §5) | Design, not observed — loop policy is Jack's; the wire behavior it drives is captured per request/response against the running reference at M1 | — | — |
| 2026-10-04 | Stop-gates (§3): `StopCondition::StreamedToolCallLost` (a streamed ToolUse stop with no tool call) and `StopCondition::NarratedToolCall` (narrate-and-stop caught directly, not via a second model call) | Derived from the observed vLLM no-tool-use-in-stream and narrate-and-stop landmines (plan §3); the canonical wire observations + fixtures are owed by #8 (jack-spec) | `docs/spec/provider-*.md` (#8, pending) | `conformance/fixtures/provider/*` (#13, pending) |
