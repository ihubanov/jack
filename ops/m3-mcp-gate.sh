#!/usr/bin/env bash
# M3 gate (#55) — a REAL, pre-existing third-party MCP server, driven through config, with the
# model invoking one of its tools in a real turn against the live gateway.
#
# The server is `@modelcontextprotocol/server-everything` (the official MCP "Everything Server"),
# fetched by npx — NOT written for this test. Jack connects it over stdio (config-driven), the
# model calls `mcp__everything__echo`, and the result is fed back.
#
# Requires: ANTHROPIC_BASE_URL + ANTHROPIC_MODEL (the live gateway), `npx`, and a rustc >= 1.88
# (the toolchain that builds jack-mcp). Run it: `bash ops/m3-mcp-gate.sh`.
set -euo pipefail
cd "$(dirname "$0")/.."

: "${ANTHROPIC_BASE_URL:?set ANTHROPIC_BASE_URL to the live gateway}"
: "${ANTHROPIC_MODEL:?set ANTHROPIC_MODEL}"

CARGO="${CARGO:-cargo +1.96.1}"
$CARGO build -q -p jack-cli --features live-transport

MCP='{"mcpServers":{"everything":{"command":"npx","args":["-y","@modelcontextprotocol/server-everything"]}}}'

exec target/debug/jack -p \
  "Use the MCP tool mcp__everything__echo to echo exactly this text: hello-from-mcp" \
  --mcp-config "$MCP" --output-format json
