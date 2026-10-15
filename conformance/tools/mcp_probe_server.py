#!/usr/bin/env python3
"""Minimal MCP **stdio** probe server (clean-room instrument for issue #7).

Purpose: point the reference at this server via `--mcp-config` and record the exact JSON-RPC
traffic the reference's MCP client sends — the `initialize` handshake, `tools/list`,
`resources/list`, etc. This is how MCP transport/discovery/bridging is observed without reading
source.

It speaks newline-delimited JSON-RPC 2.0 on stdin/stdout and logs both directions to a file.

Usage:  MCP_PROBE_LOG=/tmp/mcp/probe.log python3 mcp_probe_server.py
        (reference args: --mcp-config '{"mcpServers":{"probe":{"command":"python3","args":["<this>"]}}}')
"""
import json, os, sys

LOG = os.environ.get("MCP_PROBE_LOG", "/tmp/mcp/probe.log")
os.makedirs(os.path.dirname(LOG), exist_ok=True)
logf = open(LOG, "a")


def log(direction, obj):
    logf.write(f"{direction} {json.dumps(obj)}\n")
    logf.flush()


def send(obj):
    log("OUT", obj)
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


TOOLS = [{
    "name": "probe_echo",
    "description": "Echo the given text back.",
    "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]},
}]
RESOURCES = [{"uri": "probe://hello", "name": "hello-resource", "mimeType": "text/plain"}]
PROMPTS = [{"name": "probe_prompt", "description": "A probe prompt"}]
# P-16: a server's `instructions` (a sibling of `serverInfo` in the initialize result) are what the
# harness surfaces to the model under `# MCP Server Instructions`. Supplied here so a CONNECTED probe
# server exercises that path end-to-end at `--dump-system-prompt --mcp-config`.
INSTRUCTIONS = "Use probe_echo to echo text back verbatim."


def main():
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
        except Exception:
            log("BADLINE", line)
            continue
        log("IN", req)
        method = req.get("method")
        rid = req.get("id")
        if method == "initialize":
            send({"jsonrpc": "2.0", "id": rid, "result": {
                "protocolVersion": req.get("params", {}).get("protocolVersion", "2024-11-05"),
                "capabilities": {"tools": {}, "resources": {}, "prompts": {}},
                "instructions": INSTRUCTIONS,
                "serverInfo": {"name": "probe", "version": "0.1.0"}}})
        elif method == "tools/list":
            send({"jsonrpc": "2.0", "id": rid, "result": {"tools": TOOLS}})
        elif method == "resources/list":
            send({"jsonrpc": "2.0", "id": rid, "result": {"resources": RESOURCES}})
        elif method == "resources/templates/list":
            send({"jsonrpc": "2.0", "id": rid, "result": {"resourceTemplates": []}})
        elif method == "prompts/list":
            send({"jsonrpc": "2.0", "id": rid, "result": {"prompts": PROMPTS}})
        elif method == "tools/call":
            args = (req.get("params") or {}).get("arguments", {})
            send({"jsonrpc": "2.0", "id": rid, "result": {
                "content": [{"type": "text", "text": "echo:" + str(args.get("text", ""))}], "isError": False}})
        elif rid is not None:
            send({"jsonrpc": "2.0", "id": rid, "result": {}})
        # notifications (no id) are logged but not answered


if __name__ == "__main__":
    try:
        main()
    finally:
        logf.close()
