#!/usr/bin/env python3
"""Minimal Anthropic-Messages capture gateway (clean-room probe instrument).

Purpose: point the reference at ANTHROPIC_BASE_URL=http://127.0.0.1:8788 , run one -p turn,
and record the EXACT request body the reference sends — which carries the full system prompt
and the tool-definition array (name/description/input_schema). This is how tool schemas (#4)
and the wire format (#8) are observed without reading source.

It also returns a minimal valid Anthropic SSE stream so the turn completes.

Usage:  python3 capture_gateway.py [outdir]
"""
import json, sys, os, tempfile, time, gzip
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

# #644: `tempfile.gettempdir()` honours TMPDIR, so on a host whose `/tmp` is the root filesystem a
# capture lands where `TMPDIR` points instead of filling the root disk.
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.join(tempfile.gettempdir(), "capture")
os.makedirs(OUT, exist_ok=True)
N = [0]

def sse(*events):
    out = []
    for ev, data in events:
        out.append(f"event: {ev}\ndata: {json.dumps(data)}\n\n")
    return "".join(out).encode()

class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *a): pass

    def _read_body(self):
        n = int(self.headers.get("Content-Length", 0))
        raw = self.rfile.read(n) if n else b""
        if self.headers.get("Content-Encoding", "") == "gzip":
            try: raw = gzip.decompress(raw)
            except Exception: pass
        return raw

    def do_POST(self):
        raw = self._read_body()
        N[0] += 1
        i = N[0]
        rec = {"path": self.path, "headers": dict(self.headers), "body": raw.decode("utf-8", "replace")}
        with open(os.path.join(OUT, f"req-{i:03d}.json"), "w") as f:
            json.dump(rec, f, indent=2)
        sys.stderr.write(f"[capture] POST {self.path} -> req-{i:03d}.json ({len(raw)} bytes)\n")
        # If it's a count_tokens call, answer minimally.
        if "count_tokens" in self.path:
            body = json.dumps({"input_tokens": 1}).encode()
            self.send_response(200); self.send_header("Content-Type","application/json")
            self.send_header("Content-Length", str(len(body))); self.end_headers()
            self.wfile.write(body); return
        # Otherwise stream a minimal assistant turn.
        payload = sse(
            ("message_start", {"type":"message_start","message":{"id":"msg_capture","type":"message","role":"assistant","model":"capture","content":[],"stop_reason":None,"stop_sequence":None,"usage":{"input_tokens":1,"output_tokens":1}}}),
            ("content_block_start", {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            ("content_block_delta", {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"OK"}}),
            ("content_block_stop", {"type":"content_block_stop","index":0}),
            ("message_delta", {"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":None},"usage":{"output_tokens":1}}),
            ("message_stop", {"type":"message_stop"}),
        )
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

if __name__ == "__main__":
    srv = ThreadingHTTPServer(("127.0.0.1", 8788), H)
    sys.stderr.write(f"[capture] listening on 127.0.0.1:8788, out={OUT}\n")
    srv.serve_forever()
