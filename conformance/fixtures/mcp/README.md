# conformance/fixtures/mcp

Evidence for issue **#7** (`docs/spec/mcp/mcp-client.md`). All of it is **observed** by pointing
the reference at a tiny stdio MCP server that logs every JSON-RPC line it receives
(`conformance/tools/mcp_probe_server.py`), plus a capture gateway at `ANTHROPIC_BASE_URL` to see
the model-facing tool surface — no reference source was read.

| File | What it is |
|---|---|
| `handshake.json` | The `initialize` request (protocolVersion, clientInfo, capabilities) + the `notifications/initialized` + `tools/list`/`prompts/list`/`resources/list` call order and ids |
| `discovery.json` | Transport config shapes (stdio/sse/http), the `mcp_servers` status field in the stream init, and the discovery result shapes |
| `bridging.json` | Naming `mcp__<server>__<tool>`, deferred loading via `find_tools`, and the `tools/call` translation (`_meta`) |
| `probe-server-traffic.log` | Raw server-side log (both directions) for the stdio handshake run |

## Instrument

`../../tools/mcp_probe_server.py` — minimal stdio MCP server (initialize / tools.list /
resources.list / prompts.list / tools.call). Logs both directions to `$MCP_PROBE_LOG`.

## Controlled runs (for reproduction)

```
# A) handshake + discovery (capture gateway, no real model)
python3 conformance/tools/capture_gateway.py /tmp/cap &
MCP_PROBE_LOG=/tmp/mcp/probe.log ANTHROPIC_BASE_URL=http://127.0.0.1:8788 \
  CLAUDE_CONFIG_DIR=/tmp/jmcp/cfg HOME=/tmp/jmcp/home \
  node <reference>/dist/cli.mjs -p "say hi" \
  --mcp-config '{"mcpServers":{"probe":{"command":"python3","args":["<mcp_probe_server.py>"]}}}' \
  --output-format stream-json --verbose

# B) bridging (real gateway) — ask the model to use probe_echo via find_tools
```

Captured against reference commit `77c04285d2e48c3cc1f7aa08d6bd65918097e9d8` (see `reference.lock`).
