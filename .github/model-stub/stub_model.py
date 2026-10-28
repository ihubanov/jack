"""Canned Anthropic-Messages SSE server for the Windows CI turn.

argv: <port-file> <rounds-file> [tool]

Without "tool" every request is answered with text, so the turn needs no SAGE node.
With "tool" the first request asks for a `sage_recall` call and the follow-up answers
text, which is how the node arm proves Jack's own node answered (the model only sends
a second request after the tool result comes back).

Two log points the CI step keys on:
  1. the rounds file gains a line `ROUND <n> SENT <bytes>` (a request reached the model);
  2. the assistant text `smoke turn complete` reaches Jack's printed output.
"""

import json
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

port_file, rounds_file = sys.argv[1], sys.argv[2]
tool_mode = len(sys.argv) > 3 and sys.argv[3] == "tool"
rounds = 0


def sse(events):
    return "".join("event: %s\ndata: %s\n\n" % (n, json.dumps(d)) for n, d in events)


def message_start(mid):
    return ("message_start", {"type": "message_start", "message": {
        "id": mid, "type": "message", "role": "assistant", "content": [],
        "model": "smoke-model", "stop_reason": None, "stop_sequence": None,
        "usage": {"input_tokens": 1, "output_tokens": 0}}})


def tool_turn():
    return sse([
        message_start("msg-1"),
        ("content_block_start", {"type": "content_block_start", "index": 0,
            "content_block": {"type": "tool_use", "id": "toolu_recall", "name": "sage_recall",
                              "input": {}}}),
        ("content_block_delta", {"type": "content_block_delta", "index": 0,
            "delta": {"type": "input_json_delta",
                      "partial_json": json.dumps({"query": "windows smoke"})}}),
        ("content_block_stop", {"type": "content_block_stop", "index": 0}),
        ("message_delta", {"type": "message_delta", "delta": {"stop_reason": "tool_use"},
            "usage": {"input_tokens": 1, "output_tokens": 1}}),
        ("message_stop", {"type": "message_stop"}),
    ])


def text_turn():
    return sse([
        message_start("msg-2"),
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

    def log_message(self, *_a):
        pass

    def do_POST(self):  # noqa: N802
        global rounds
        body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
        rounds += 1
        try:
            msgs = json.loads(body or b"{}").get("messages") or []
        except ValueError:
            msgs = []
        followup = any(m.get("role") == "assistant" for m in msgs)
        payload = tool_turn() if (tool_mode and not followup) else text_turn()
        raw = payload.encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(raw)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(raw)
        self.wfile.flush()
        with open(rounds_file, "a", encoding="utf-8") as fh:
            fh.write("ROUND %d SENT %d\n" % (rounds, len(raw)))


def main():
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.daemon_threads = True
    with open(port_file, "w", encoding="utf-8") as fh:
        fh.write(str(server.server_address[1]))
    server.serve_forever()


if __name__ == "__main__":
    main()
