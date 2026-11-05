#!/usr/bin/env python3
"""Observe what a real Hunch v2.1.0 stdio child answers for `extract` (#457).

This is the observation basis for the #457 spec. It starts an in-process OpenAI-compatible stub
backend that RECORDS every request body, drives the child over the documented newline-JSON-RPC
contract (`python3 hunch.pyz --config <managed.json>`), and writes every request/response byte
plus every backend request body to the fixture file named on the command line.

    python3 conformance/fixtures/hunch/capture-extract.py <hunch.pyz> <out.txt>

Two passes are captured in one run:

  A. `extract` as a top-level JSON-RPC method, and as a `judge` check kind in every plausible
     shape. The question is whether v2.1.0 answers it at all.
  B. The kinds v2.1.0 DOES accept (`yesno`, `pick`, `scale`, `tags`, `sort`), in their correct
     shapes, so the refusal in A is shown to be the child's real kind list and not a bad stub.
     Every result's COMPLETE key set is recorded: if a source span or a per-field grounding
     status existed on the wire it would appear here.

Clean-room note: this probes the SHIPPED zipapp's wire behaviour only. Nothing here reads an
upstream source tree.
"""
import json
import math
import os
import subprocess
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PYZ = sys.argv[1]
OUT = sys.argv[2]
CALLS = []


def handler_factory():
    class H(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *a):
            pass

        def _send(self, code, body):
            p = json.dumps(body).encode()
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(p)))
            self.end_headers()
            self.wfile.write(p)

        def do_POST(self):
            raw = self.rfile.read(int(self.headers.get("Content-Length") or 0) or b"{}")
            body = json.loads(raw or b"{}")
            CALLS.append(body)
            if self.path != "/v1/chat/completions":
                self._send(404, {"error": self.path})
                return
            choice = (body.get("structured_outputs") or {}).get("choice")
            if choice:
                # Answer the first label with a calibrated high probability. This is what the
                # constrained one-token call asks for, for EVERY kind (Y/N, A/B, 0-9, ...), so
                # an accepted kind returns a real result rather than a stub-induced error.
                tok = {"token": choice[0], "logprob": math.log(0.9),
                       "top_logprobs": [{"token": choice[0], "logprob": math.log(0.9)}]}
                self._send(200, {
                    "id": "stub", "object": "chat.completion",
                    "model": body.get("model") or "stub",
                    "choices": [{"index": 0, "message": {"role": "assistant", "content": choice[0]},
                                 "finish_reason": "stop", "logprobs": {"content": [tok]}}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 1, "total_tokens": 11}})
                return
            self._send(200, {
                "id": "stub", "object": "chat.completion",
                "model": body.get("model") or "stub",
                "choices": [{"index": 0, "message": {"role": "assistant", "content": "cat"},
                             "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}})
    return H


class S(ThreadingHTTPServer):
    daemon_threads = True


srv = S(("127.0.0.1", 0), handler_factory())
port = srv.server_address[1]
threading.Thread(target=srv.serve_forever, daemon=True).start()

CTX = "The cat sat on the mat. The mat is blue."

# --- A. extract, every entry point and shape ------------------------------------------------
A = [
    {"jsonrpc": "2.0", "id": 1, "method": "extract",
     "params": {"context": CTX, "fields": {"animal": "cat"}}},
    {"jsonrpc": "2.0", "id": 2, "method": "hunch.extract", "params": {"context": CTX}},
    {"jsonrpc": "2.0", "id": 3, "method": "Extract", "params": {"context": CTX}},
    {"jsonrpc": "2.0", "id": 4, "method": "judge",
     "params": {"context": CTX, "checks": {"f1": {"kind": "extract", "field": "animal", "value": "cat"}}}},
    {"jsonrpc": "2.0", "id": 5, "method": "judge",
     "params": {"context": CTX, "checks": {"f2": {"kind": "extract"}}}},
    {"jsonrpc": "2.0", "id": 6, "method": "judge",
     "params": {"context": CTX, "checks": {"f3": {"kind": "extract",
       "question": "Which animal is named?", "fields": {"animal": None},
       "field": "animal", "value": "cat", "source": CTX, "spans": True}}}},
    # extract as a SIBLING of `checks`: ignored, or a second kind surface?
    {"jsonrpc": "2.0", "id": 7, "method": "judge",
     "params": {"context": CTX, "extract": {"fields": {"animal": "cat"}},
                "checks": {"ok": {"kind": "yesno", "question": "Is a cat named?",
                                  "yes_if": "a cat is named", "no_if": "no cat"}}}},
    # Every other entry-point name a client might try, so the refusal is exhaustive and not a
    # lucky guess at one spelling.
    {"jsonrpc": "2.0", "id": 8, "method": "extract_fields",
     "params": {"context": CTX, "fields": {"animal": None}}},
    {"jsonrpc": "2.0", "id": 9, "method": "fields",
     "params": {"context": CTX, "fields": {"animal": None}}},
    {"jsonrpc": "2.0", "id": 10, "method": "ground",
     "params": {"context": CTX, "fields": {"animal": None}}},
    # the MCP styles, which the SAME archive answers on its `mcp` subcommand but not here
    {"jsonrpc": "2.0", "id": 11, "method": "tools/list", "params": {}},
    {"jsonrpc": "2.0", "id": 12, "method": "tools/call",
     "params": {"name": "extract", "arguments": {"context": CTX, "fields": {"animal": None}}}},
    # `fields` alongside `checks`: does judge read a fields block at all?
    {"jsonrpc": "2.0", "id": 13, "method": "judge",
     "params": {"context": CTX, "checks": {}, "fields": {"animal": None}}},
]

# --- B. the kinds that DO answer, in their accepted shapes ----------------------------------
B = [
    {"jsonrpc": "2.0", "id": 10, "method": "judge",
     "params": {"context": CTX, "checks": {"yesno": {"kind": "yesno",
       "question": "Is a cat named?", "yes_if": "a cat is named", "no_if": "no cat"}}}},
    {"jsonrpc": "2.0", "id": 11, "method": "judge",
     "params": {"context": CTX, "checks": {"pick": {"kind": "pick",
       "question": "Which animal is named?", "options": {"cat": None, "dog": None}}}}},
    {"jsonrpc": "2.0", "id": 12, "method": "judge",
     "params": {"context": CTX, "checks": {"scale": {"kind": "scale",
       "question": "How certain that a cat is named?", "levels": ["none", "some", "certain"]}}}},
    {"jsonrpc": "2.0", "id": 13, "method": "judge",
     "params": {"context": CTX, "checks": {"tags": {"kind": "tags",
       "question": "Which animals are named?", "tags": {"cat": None, "dog": None}}}}},
    {"jsonrpc": "2.0", "id": 14, "method": "judge",
     "params": {"context": CTX, "checks": {"sort": {"kind": "sort",
       "question": "Order by size, smallest first", "items": ["mat", "cat"]}}}},
    # the contract's other two methods, for completeness
    {"jsonrpc": "2.0", "id": 15, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}},
    {"jsonrpc": "2.0", "id": 16, "method": "ping", "params": {}},
]


def drive(requests, label):
    global CALLS
    CALLS = []
    cfg = {"model": "stub-model", "base_url": "http://127.0.0.1:%d/v1" % port,
           "api_key": "stub-key", "mode": "one_token", "reasoning": "off"}
    cfg_path = os.path.join(os.path.dirname(OUT), "managed-%s.json" % label)
    with open(cfg_path, "w") as f:
        json.dump(cfg, f, indent=2)
    payload = "".join(json.dumps(r, separators=(",", ":")) + "\n" for r in requests)
    proc = subprocess.run([sys.executable, PYZ, "--config", cfg_path], input=payload,
                          capture_output=True, text=True, timeout=180)
    lines = []
    lines.append("# ---- pass %s: stdin (one JSON-RPC request per line) ----" % label)
    for line in payload.splitlines():
        lines.append("REQ  " + line)
    lines.append("# ---- pass %s: stdout (one response per line, in request order) ----" % label)
    for line in proc.stdout.splitlines():
        lines.append("RESP " + line)
    lines.append("# ---- pass %s: stderr ----" % label)
    for line in proc.stderr.splitlines():
        lines.append("ERR  " + line)
    lines.append("# pass %s: exit=%d backend_calls=%d" % (label, proc.returncode, len(CALLS)))
    lines.append("# ---- pass %s: backend request bodies the child sent (in order) ----" % label)
    for i, c in enumerate(CALLS):
        lines.append("BACKEND " + str(i) + " " + json.dumps(c, separators=(",", ":")))
    return lines


sections = []
sections.append("# Observed: a REAL Hunch v2.1.0 zipapp, built by CI's `hunch-zipapp` job from the")
sections.append("# bundle.lock pin, driven exactly the way crates/jack-dynmem/src/judge_child.rs does.")
sections.append("# Question (#457): does v2.1.0 answer an `extract` check kind over this contract?")
sections += drive(A, "a-extract")
sections.append("")
sections += drive(B, "b-accepted-kinds")
srv.shutdown()

with open(OUT, "w") as f:
    f.write("\n".join(sections) + "\n")
print("wrote %s" % OUT)
