#!/usr/bin/env python3
"""Observe Hunch v2.1.0's `extract` over the MCP stdio server (#457).

The `--config` child (the contract crates/jack-dynmem/src/judge_child.rs speaks) refuses
`extract` as both a method and a check kind. The SAME pinned archive's `mcp` subcommand lists
`extract` as a tool, so this pass drives THAT wire to learn the real result shape:
typed fields, source spans, per-field probability and the `ungrounded` status.

    python3 conformance/fixtures/hunch/capture-extract-mcp.py <hunch.pyz> <out.txt>

The stub backend answers each extraction call. Two runs:

  A. an honest backend: every field value the model "reads" IS in the context.
  B. a poisoning backend: it returns a value that is NOT in the context (a hallucinated fact),
     which is the case #457 exists to refuse. The status word for it is recorded.

A MOCK MODEL IS THE POINT HERE: the question is what the wire CONTRACT does with a field the
model asserts but the text does not contain, not what a particular weights file thinks.
"""
import json
import math
import os
import re
import subprocess
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PYZ = sys.argv[1]
OUT = sys.argv[2]
CALLS = []

# Which field values the stub "reads out". Run A is faithful; run B invents one.
MODE = {"poison": False}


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
            # Hunch's extraction call asks for JSON AND for logprobs (the per-field probability
            # is derived from them), so the stub must answer with both or the child errors out
            # "backend returned no logprobs" before any grounding logic runs.
            if MODE["poison"]:
                answer = {"animal": "cat", "owner": "Beatrice"}   # "Beatrice" is NOT in the text
            else:
                answer = {"animal": "cat", "colour": "blue"}
            content = json.dumps(answer, separators=(",", ":"))
            # One logprob record per JSON lexical token, concatenating back to `content` exactly.
            pieces = re.findall(r'[A-Za-z]+|[{}":,]', content)
            toks = [{"token": p, "logprob": math.log(0.95),
                     "top_logprobs": [{"token": p, "logprob": math.log(0.95)}]} for p in pieces]
            assert "".join(pieces) == content, (pieces, content)
            self._send(200, {
                "id": "stub", "object": "chat.completion",
                "model": body.get("model") or "stub",
                "choices": [{"index": 0, "message": {"role": "assistant", "content": content},
                             "finish_reason": "stop", "logprobs": {"content": toks}}],
                "usage": {"prompt_tokens": 10, "completion_tokens": len(toks),
                          "total_tokens": 10 + len(toks)}})
    return H


class S(ThreadingHTTPServer):
    daemon_threads = True


srv = S(("127.0.0.1", 0), handler_factory())
port = srv.server_address[1]
threading.Thread(target=srv.serve_forever, daemon=True).start()

CTX = "The cat sat on the mat. The mat is blue."


def drive(label, poison):
    global CALLS
    CALLS = []
    MODE["poison"] = poison
    env = dict(os.environ)
    for k in list(env):
        if k.startswith(("ANTHROPIC_", "OPENAI_", "LLM_")):
            env.pop(k, None)
    # The mcp subcommand discovers its backend from the environment (Hunch's own naming).
    env["HUNCH_BACKEND_URL"] = "http://127.0.0.1:%d/v1" % port
    env["HUNCH_BACKEND_API_KEY"] = "stub-key"
    env["HUNCH_BACKEND_MODEL"] = "stub-model"
    env["HUNCH_MODE"] = "one_token"

    reqs = [
        {"jsonrpc": "2.0", "id": 1, "method": "initialize",
         "params": {"protocolVersion": "2025-06-18", "capabilities": {},
                    "clientInfo": {"name": "probe", "version": "0"}}},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}},
        {"jsonrpc": "2.0", "id": 3, "method": "tools/call",
         "params": {"name": "extract", "arguments": {
             "context": CTX,
             "fields": {"animal": {"type": "text"},
                        ("owner" if poison else "colour"): {"type": "text"}}}}},
        # a bare string field spec, and an every-mention list spec
        {"jsonrpc": "2.0", "id": 4, "method": "tools/call",
         "params": {"name": "extract", "arguments": {
             "context": CTX, "fields": {"animal": "the animal named"}}}},
    ]
    payload = "".join(json.dumps(r, separators=(",", ":")) + "\n" for r in reqs)
    proc = subprocess.run([sys.executable, PYZ, "mcp"], input=payload, capture_output=True,
                          text=True, timeout=180, env=env)
    lines = []
    lines.append("# ---- run %s: stdin ----" % label)
    for line in payload.splitlines():
        lines.append("REQ  " + line)
    lines.append("# ---- run %s: stdout ----" % label)
    for line in proc.stdout.splitlines():
        lines.append("RESP " + line)
    lines.append("# ---- run %s: stderr (tail) ----" % label)
    for line in proc.stderr.splitlines()[-15:]:
        lines.append("ERR  " + line)
    lines.append("# run %s: exit=%d backend_calls=%d" % (label, proc.returncode, len(CALLS)))
    for i, c in enumerate(CALLS):
        lines.append("BACKEND " + str(i) + " " + json.dumps(c, separators=(",", ":")))
    return lines


sections = [
    "# Observed: the REAL pinned Hunch v2.1.0 zipapp, its `mcp` stdio server.",
    "# `extract` is NOT on the `--config` child (see extract-v210-not-a-kind.txt); it IS an MCP",
    "# tool. These are the raw bytes for the shape #457 would build on.",
]
sections += drive("a-grounded", poison=False)
sections.append("")
sections += drive("b-ungrounded", poison=True)
srv.shutdown()

with open(OUT, "w") as f:
    f.write("\n".join(sections) + "\n")
print("wrote %s" % OUT)
