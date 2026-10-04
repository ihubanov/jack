#!/usr/bin/env python3
"""Minimal MCP **HTTP + SSE** probe server (clean-room instrument for issue #52).

A tiny, separate-process MCP server that serves BOTH remote transports so Jack's client can be
exercised for real (an HTTP/SSE counterpart to `mcp_probe_server.py`):

  - **streamable HTTP**: `POST /mcp` -> a JSON-RPC response (`application/json`).
  - **classic SSE**:     `GET /sse` -> `text/event-stream` whose first event is `endpoint`
                         (`data: /messages`); a `POST /messages` is answered by a `message`
                         SSE event on the open stream (the MCP SSE transport shape).

Advertises the same `probe_echo` tool as the stdio probe. No reference source is read.

Usage: python3 mcp_http_probe_server.py [port]   (prints the bound port on stdout, then serves)
"""
import json
import queue
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

TOOLS = [{
    "name": "probe_echo",
    "description": "Echo the given text back.",
    "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]},
}]

# SSE subscribers (one per open GET /sse connection).
SSE_QUEUES = []
SSE_LOCK = threading.Lock()


def handle(req):
    method = req.get("method")
    rid = req.get("id")
    if method == "initialize":
        return {"jsonrpc": "2.0", "id": rid, "result": {
            "protocolVersion": req.get("params", {}).get("protocolVersion", "2025-11-25"),
            "capabilities": {"tools": {}, "resources": {}, "prompts": {}},
            "serverInfo": {"name": "http-probe", "version": "0.1.0"}}}
    if method == "tools/list":
        return {"jsonrpc": "2.0", "id": rid, "result": {"tools": TOOLS}}
    if method == "resources/list":
        return {"jsonrpc": "2.0", "id": rid, "result": {"resources": []}}
    if method == "prompts/list":
        return {"jsonrpc": "2.0", "id": rid, "result": {"prompts": []}}
    if method == "tools/call":
        args = (req.get("params") or {}).get("arguments", {})
        return {"jsonrpc": "2.0", "id": rid, "result": {
            "content": [{"type": "text", "text": "echo:" + str(args.get("text", ""))}],
            "isError": False}}
    if rid is not None:
        return {"jsonrpc": "2.0", "id": rid, "result": {}}
    return None  # notification: logged, not answered


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def do_POST(self):
        length = int(self.headers.get("Content-Length", 0))
        body = self.rfile.read(length)
        try:
            req = json.loads(body)
        except Exception:
            self.send_error(400)
            return
        resp = handle(req)
        if resp is None:
            self.send_response(202)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        data = json.dumps(resp).encode()
        if self.path.startswith("/messages"):
            # Deliver over the open SSE stream(s); ack the POST.
            with SSE_LOCK:
                for q in SSE_QUEUES:
                    q.put(resp)
            self.send_response(202)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if not self.path.startswith("/sse"):
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Connection", "keep-alive")
        self.end_headers()
        q = queue.Queue()
        with SSE_LOCK:
            SSE_QUEUES.append(q)
        try:
            self.wfile.write(b"event: endpoint\ndata: /messages\n\n")
            self.wfile.flush()
            while True:
                try:
                    msg = q.get(timeout=30)
                except queue.Empty:
                    break
                payload = ("event: message\ndata: " + json.dumps(msg) + "\n\n").encode()
                self.wfile.write(payload)
                self.wfile.flush()
        except Exception:
            pass
        finally:
            with SSE_LOCK:
                if q in SSE_QUEUES:
                    SSE_QUEUES.remove(q)


def main():
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 0
    srv = ThreadingHTTPServer(("127.0.0.1", port), Handler)
    print(srv.server_address[1], flush=True)  # the test reads the bound port from stdout
    srv.serve_forever()


if __name__ == "__main__":
    main()
