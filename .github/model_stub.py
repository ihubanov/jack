#!/usr/bin/env python3
"""A loopback stand-in for the model, for the Windows turn arm (#365).

The Windows row proves that the shipped `jack.exe` starts its own SAGE node and completes a turn
that reaches a model and comes back. It must not need a real model to prove that: this stub
answers the Anthropic-shaped streaming wire on 127.0.0.1 and records two log points, so the job
can tell "the turn reached a model" from "the turn exited 0 without ever asking anyone".

The shape mirrors `ops/bundle-darwin-session-smoke.sh`'s inline stub deliberately: one first
request that asks for the `sage_recall` tool, one follow-up that answers text, so a single-step
turn completes and the transcript carries a dispatched, answered recall.

Usage:  python model_stub.py --port 0 --port-file stub.port --log stub.log
"""
import argparse
import json
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


def sse(events):
    return "".join("event: %s\ndata: %s\n\n" % (name, json.dumps(data)) for name, data in events)


def tool_turn():
    return sse([
        ("message_start", {"type": "message_start", "message": {"id": "msg-1", "type": "message",
            "role": "assistant", "content": [], "model": "smoke-model", "stop_reason": None,
            "stop_sequence": None, "usage": {"input_tokens": 1, "output_tokens": 0}}}),
        ("content_block_start", {"type": "content_block_start", "index": 0,
            "content_block": {"type": "tool_use", "id": "toolu_recall", "name": "sage_recall",
                              "input": {}}}),
        ("content_block_delta", {"type": "content_block_delta", "index": 0,
            "delta": {"type": "input_json_delta",
                      "partial_json": json.dumps({"query": "bundle session smoke"})}}),
        ("content_block_stop", {"type": "content_block_stop", "index": 0}),
        ("message_delta", {"type": "message_delta", "delta": {"stop_reason": "tool_use"},
            "usage": {"input_tokens": 1, "output_tokens": 1}}),
        ("message_stop", {"type": "message_stop"}),
    ])


def text_turn():
    return sse([
        ("message_start", {"type": "message_start", "message": {"id": "msg-2", "type": "message",
            "role": "assistant", "content": [], "model": "smoke-model", "stop_reason": None,
            "stop_sequence": None, "usage": {"input_tokens": 1, "output_tokens": 0}}}),
        ("content_block_start", {"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}}),
        ("content_block_delta", {"type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": "smoke turn complete"}}),
        ("content_block_stop", {"type": "content_block_stop", "index": 0}),
        ("message_delta", {"type": "message_delta", "delta": {"stop_reason": "end_turn"},
            "usage": {"input_tokens": 1, "output_tokens": 3}}),
        ("message_stop", {"type": "message_stop"}),
    ])


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    log_path = None

    def log_message(self, *_args):
        pass

    def _record(self, line):
        with open(self.log_path, "a", encoding="utf-8") as fh:
            fh.write(line + "\n")
            fh.flush()

    def do_GET(self):  # noqa: N802
        # The provider may probe the model list before the first turn; answer it rather than 404.
        body = json.dumps({"data": [{"id": "smoke-model", "object": "model"}]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):  # noqa: N802
        body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
        self._record("request received (%d bytes)" % len(body))
        try:
            messages = json.loads(body or b"{}").get("messages") or []
        except ValueError:
            messages = []
        # Stateless per REQUEST: the first request asks for the recall tool, its follow-up is
        # answered as text. One single-step turn, so no arm depends on a multi-step sequence.
        payload = text_turn() if any(m.get("role") == "assistant" for m in messages) else tool_turn()
        raw = payload.encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(raw)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(raw)
        self.wfile.flush()
        self._record("answered (%d bytes of SSE)" % len(raw))


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--port", type=int, default=0)
    parser.add_argument("--port-file", required=True)
    parser.add_argument("--log", required=True)
    args = parser.parse_args()

    Handler.log_path = args.log
    open(args.log, "a", encoding="utf-8").close()

    server = ThreadingHTTPServer(("127.0.0.1", args.port), Handler)
    server.daemon_threads = True
    with open(args.port_file, "w", encoding="utf-8") as fh:
        fh.write(str(server.server_address[1]))
        fh.flush()
    print("model_stub: listening on 127.0.0.1:%d" % server.server_address[1], flush=True)
    server.serve_forever()


if __name__ == "__main__":
    sys.exit(main())
