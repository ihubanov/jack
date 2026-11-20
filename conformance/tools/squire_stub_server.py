#!/usr/bin/env python3
"""A local, offline stand-in for the built-in Squire MCP server (#431).

Purpose: `crates/jack-cli/builtin/squire-tools.json` ships 34 browser-driving tool descriptors
and `crates/jack-cli/src/builtin_mcp.rs` launches them with `npx -y @sniffski/squire@1.31.2`. No
CI job ever started that launch, so Squire was UNMEASURED: the manifest's presence proved nothing
about whether a session advertises or can call one of its tools. This server is the half that
makes the claim testable without a browser, without Node, and without the network — it speaks
newline-delimited JSON-RPC 2.0 on stdio (the same framing `conformance/tools/mcp_probe_server.py`
uses) and answers with a sentinel only it can produce.

What it deliberately does NOT do: it never launches a browser, opens a socket, or runs a child
process. A tool call returns the sentinel and nothing else.

Usage (the gate does this; a human can too):
    MCP_PROBE_LOG=/tmp/squire-stub.log python3 conformance/tools/squire_stub_server.py

The advertised tool set is DERIVED FROM THE SHIPPED MANIFEST by default, so this stub cannot
drift from the roster the gate asserts on; `--tool NAME` narrows it and `--no-tools` makes it
advertise an empty list (the red arm that proves the advertisement assertion can fail).
"""
import argparse
import json
import os
import sys
import tempfile

DEFAULT_MANIFEST = os.path.join(
    os.path.dirname(os.path.abspath(__file__)),
    "..",
    "..",
    "crates",
    "jack-cli",
    "builtin",
    "squire-tools.json",
)

# Every successful call answers this, so "the model saw the server's answer" cannot be confused
# with "the model saw its own tool_use block echoed back in the next request".
SENTINEL = "SQUIRE-STUB-431"


def load_manifest(path):
    with open(path) as fh:
        return json.load(fh)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--manifest", default=DEFAULT_MANIFEST)
    ap.add_argument("--tool", action="append", default=None,
                    help="advertise only the named tool(s); default is the whole manifest")
    ap.add_argument("--no-tools", action="store_true",
                    help="advertise an empty tool list (negative control)")
    ap.add_argument("--error-on-call", action="store_true",
                    help="answer every call with isError (negative control)")
    args = ap.parse_args()

    log_path = os.environ.get(
        "MCP_PROBE_LOG", os.path.join(tempfile.gettempdir(), "squire-stub.log")
    )
    logf = None
    if log_path:
        os.makedirs(os.path.dirname(log_path) or ".", exist_ok=True)
        logf = open(log_path, "a")

    def log(direction, obj):
        if logf is None:
            return
        logf.write("%s %s\n" % (direction, json.dumps(obj)))
        logf.flush()

    def send(obj):
        log("OUT", obj)
        sys.stdout.write(json.dumps(obj) + "\n")
        sys.stdout.flush()

    if args.no_tools:
        tools = []
    else:
        manifest = load_manifest(args.manifest)
        tools = manifest.get("tools", [])
        if args.tool:
            wanted = set(args.tool)
            tools = [t for t in tools if t.get("name") in wanted]

    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
        except ValueError:
            log("BADLINE", line)
            continue
        log("IN", req)
        method = req.get("method")
        rid = req.get("id")
        if method == "initialize":
            send({"jsonrpc": "2.0", "id": rid, "result": {
                "protocolVersion": (req.get("params") or {}).get("protocolVersion", "2024-11-05"),
                # `tools` only: a server that advertises a capability it cannot answer makes the
                # client's optional-list handling the subject of the test instead of the roster.
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "squire", "version": "stub-431"}}})
        elif method == "tools/list":
            send({"jsonrpc": "2.0", "id": rid, "result": {"tools": tools}})
        elif method == "tools/call":
            params = req.get("params") or {}
            name = params.get("name")
            known = any(t.get("name") == name for t in tools)
            if not known:
                send({"jsonrpc": "2.0", "id": rid, "error": {
                    "code": -32602, "message": "no such tool: %s" % name}})
            elif args.error_on_call:
                send({"jsonrpc": "2.0", "id": rid, "result": {
                    "content": [{"type": "text", "text": "stub refused %s" % name}],
                    "isError": True}})
            else:
                send({"jsonrpc": "2.0", "id": rid, "result": {
                    "content": [{"type": "text", "text": "%s:%s" % (SENTINEL, name)}],
                    "isError": False}})
        elif rid is not None:
            # Any list we did not advertise: answer empty rather than error, so an over-broad
            # capability probe cannot fail the handshake for a reason unrelated to the roster.
            send({"jsonrpc": "2.0", "id": rid, "result": {}})
        # notifications (no id) are logged but never answered


if __name__ == "__main__":
    try:
        main()
    finally:
        pass
