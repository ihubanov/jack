#!/usr/bin/env python3
"""OpenAI-compatible wire observation instrument (Jack #206, clean-room stage 1).

Runs a REAL OpenAI-compatible server (`llama-server`, from llama.cpp) and drives five turns
through a logging forward-proxy, recording BOTH directions byte-for-byte: the exact request bytes
and the exact raw response (the OpenAI SSE frame sequence, or a single JSON body for the
non-streamed turn).

This is the OpenAI analogue of `conformance/tools/wire_capture_proxy.py` (#8). NOTHING here is
inferred from the OpenAI specification: every frame is the bytes a real server emitted. The proxy
and the case bodies live in the same file so a capture is one reproducible artifact.

Usage:
  python3 openai_observe.py \
      --server /path/llama-server --model /path/model.gguf --outdir /tmp/obs \
      [--cases plain-stream,plain-nonstream,tool-one,tool-two,token-ceiling]

Per case <c>:
  <c>.request.json     method, path, headers (auth redacted), and the EXACT request body sent
  <c>.response.http    raw status line + headers + blank line + the EXACT response body bytes
Once:
  vintage.json         which server build + which model file (sha256) produced the captures
"""

import argparse
import hashlib
import http.client
import json
import os
import subprocess
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

# ---------------------------------------------------------------------------------------------
# The five turns to capture. Bodies are the EXACT bytes sent (json.dumps of these dicts).
# ---------------------------------------------------------------------------------------------
GET_WEATHER = {
    "type": "function",
    "function": {
        "name": "get_weather",
        "description": "Get the current weather for a city.",
        "parameters": {
            "type": "object",
            "properties": {"city": {"type": "string", "description": "City name"}},
            "required": ["city"],
        },
    },
}

CASES = {
    # 1. plain streamed turn -> OpenAI SSE with choices[].delta
    "plain-stream": {
        "stream": True,
        "body": {
            "model": "local-model",
            "messages": [
                {"role": "user", "content": "Reply with exactly one word: ok"},
            ],
            "stream": True,
            "max_tokens": 16,
            "temperature": 0,
        },
    },
    # 2. non-streamed turn -> a single JSON completion object
    "plain-nonstream": {
        "stream": False,
        "body": {
            "model": "local-model",
            "messages": [
                {"role": "user", "content": "Reply with exactly one word: ok"},
            ],
            "stream": False,
            "max_tokens": 16,
            "temperature": 0,
        },
    },
    # 3. one tool call
    "tool-one": {
        "stream": True,
        "tool": True,
        "body": {
            "model": "local-model",
            "messages": [
                {
                    "role": "system",
                    "content": "You are a helpful assistant with access to functions. "
                    "When the user asks about weather, you MUST answer with a function call, "
                    "not prose.",
                },
                {"role": "user", "content": "What is the weather in Paris? Use get_weather."},
            ],
            "tools": [GET_WEATHER],
            "tool_choice": "auto",
            "stream": True,
            "max_tokens": 128,
            "temperature": 0,
        },
    },
    # 4. two tool calls in ONE assistant message (parallel tool calls)
    "tool-two": {
        "stream": True,
        "tool": True,
        "body": {
            "model": "local-model",
            "messages": [
                {
                    "role": "system",
                    "content": "You are a helpful assistant with access to functions. When the "
                    "user asks about two cities, you MUST emit two separate function calls in "
                    "this one reply - one get_weather call per city - and no prose.",
                },
                {
                    "role": "user",
                    "content": "What is the weather in Paris and in London? Call get_weather "
                    "once for each city, both in this same reply.",
                },
            ],
            "tools": [GET_WEATHER],
            "tool_choice": "auto",
            "stream": True,
            "max_tokens": 256,
            "temperature": 0,
        },
    },
    # 5. token ceiling -> finish_reason "length". A small max_tokens with a prompt the model
    #    cannot finish inside it: an EARLIER attempt ("count upward, never stop", max_tokens 24)
    #    was cut short by the model emitting EOS after one token, so no ceiling was reached.
    "token-ceiling": {
        "stream": True,
        "body": {
            "model": "local-model",
            "messages": [
                {
                    "role": "user",
                    "content": "Write a very long, detailed story about a dragon, with many "
                    "paragraphs. Do not stop.",
                },
            ],
            "stream": True,
            "max_tokens": 6,
            "temperature": 0,
        },
    },
    # 6. NON-streaming logprobs turn — the #208 judge input. `max_tokens:1` forces exactly one
    #    sampled token (the constraint BINDS if `finish_reason` is "length"), and `logprobs` +
    #    `top_logprobs` make the server return the per-token logprob array a calibrated judge reads
    #    a probability from (`choices[0].logprobs.content`). Non-streaming so the array arrives as
    #    one intact JSON body, not SSE deltas.
    "logprobs": {
        "stream": False,
        "body": {
            "model": "local-model",
            "messages": [
                {"role": "user", "content": "Answer with one word: yes or no"},
            ],
            "stream": False,
            "max_tokens": 1,
            "temperature": 0,
            "logprobs": True,
            "top_logprobs": 5,
        },
    },
}

HOP = {"host", "content-length", "connection", "transfer-encoding", "accept-encoding"}


def _redact(headers):
    out = {}
    for k, v in headers.items():
        if k.lower() in ("authorization", "x-api-key"):
            out[k] = "<redacted>"
        else:
            out[k] = v
    return out


class _Recorder:
    """One capture slot: the proxy writes the request and the raw response here."""

    def __init__(self, outdir, case):
        self.outdir = outdir
        self.case = case
        self.req = None
        self.resp = None


# The proxy runs ONCE for the whole run; requests are sequential, so a single global "current
# capture slot" is switched between cases. (Starting one proxy per case and rebinding the same
# port failed with EADDRINUSE — the previous listener was never closed.)
CURRENT = {"rec": None}


class _Proxy(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    upstream = ("127.0.0.1", 8080)

    def log_message(self, *a):
        pass

    def _handle(self):
        n = int(self.headers.get("Content-Length", 0)) or 0
        body = self.rfile.read(n) if n else b""
        rec = CURRENT["rec"]
        rec.req = {
            "method": self.command,
            "path": self.path,
            "headers": _redact(dict(self.headers.items())),
            "body": body.decode("utf-8", "replace"),
        }
        sys.stderr.write(f"[obs] {rec.case}: {self.command} {self.path} ({len(body)}B)\n")

        # forward verbatim (keep auth; keep every header except hop-by-hop)
        fwd = {k: v for k, v in self.headers.items() if k.lower() not in HOP}
        conn = http.client.HTTPConnection(self.upstream[0], self.upstream[1], timeout=600)
        conn.request(self.command, self.path, body=body, headers=fwd)
        resp = conn.getresponse()
        raw = resp.read()
        rec.resp = {
            "status": resp.status,
            "reason": resp.reason,
            "headers": resp.getheaders(),
            "raw": raw,
        }
        # echo the raw response back to the client (single write; small captures)
        self.send_response(resp.status)
        for k, v in resp.getheaders():
            if k.lower() in ("content-length", "transfer-encoding", "connection"):
                continue
            self.send_header(k, v)
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)
        conn.close()

    do_POST = _handle
    do_GET = _handle


def _start_proxy(port, upstream):
    cls = type("Proxy", (_Proxy,), {"upstream": upstream})
    srv = ThreadingHTTPServer(("127.0.0.1", port), cls)
    t = threading.Thread(target=srv.serve_forever, daemon=True)
    t.start()
    return srv


def _wait_health(port, timeout=180):
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            c = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
            c.request("GET", "/health")
            r = c.getresponse()
            r.read()
            if r.status == 200:
                return True
        except Exception:
            pass
        time.sleep(1)
    return False


def _server_version(server):
    try:
        out = subprocess.run([server, "--version"], capture_output=True, text=True, timeout=30)
        return (out.stdout + out.stderr).strip()
    except Exception as e:  # noqa: BLE001
        return f"<version probe failed: {e}>"


def _sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--server", required=True)
    ap.add_argument("--model", required=True)
    ap.add_argument("--outdir", required=True)
    ap.add_argument("--port", type=int, default=8080)
    ap.add_argument("--proxy-port", type=int, default=8789)
    ap.add_argument("--ctx", type=int, default=4096)
    ap.add_argument("--threads", type=int, default=os.cpu_count() or 2)
    ap.add_argument("--cases", default="plain-stream,plain-nonstream,tool-one,tool-two,token-ceiling,logprobs")
    ap.add_argument("--tool-choice-override", default="")
    args = ap.parse_args()

    os.makedirs(args.outdir, exist_ok=True)
    libdir = os.path.dirname(os.path.abspath(args.server))
    env = dict(os.environ)
    env["LD_LIBRARY_PATH"] = libdir + ":" + env.get("LD_LIBRARY_PATH", "")

    version = _server_version(args.server)
    cmd = [
        args.server, "-m", args.model, "--host", "127.0.0.1", "--port", str(args.port),
        "-c", str(args.ctx), "-t", str(args.threads), "--jinja",
    ]
    sys.stderr.write("[obs] starting: " + " ".join(cmd) + "\n")
    logf = open(os.path.join(args.outdir, "server.log"), "wb")
    proc = subprocess.Popen(cmd, stdout=logf, stderr=subprocess.STDOUT, env=env)
    try:
        if not _wait_health(args.port):
            sys.stderr.write("[obs] server did not become healthy\n")
            return 2

        cases = [c for c in args.cases.split(",") if c]
        proxy = _start_proxy(args.proxy_port, ("127.0.0.1", args.port))
        case_meta = {}
        try:
            for case in cases:
                spec = CASES[case]
                # A tool turn may not fire with `auto` on a 0.5B model; the OpenAI `tool_choice`
                # value `required` forces it. Try `auto` first; if the reply carries no tool_calls,
                # retry with `required`. The request file records the body that ACTUALLY produced
                # the captured reply, so the capture stays honest.
                bodies = [dict(spec["body"])]
                if spec.get("tool"):
                    alt = dict(spec["body"])
                    alt["tool_choice"] = "required"
                    bodies.append(alt)
                rec = None
                used = bodies[0]
                for body in bodies:
                    if args.tool_choice_override and "tools" in body:
                        body["tool_choice"] = args.tool_choice_override
                    payload = json.dumps(body, separators=(",", ":")).encode()
                    rec = _Recorder(args.outdir, case)
                    CURRENT["rec"] = rec
                    used = body
                    try:
                        c = http.client.HTTPConnection("127.0.0.1", args.proxy_port, timeout=600)
                        headers = {
                            "Content-Type": "application/json",
                            "Authorization": "Bearer jack-local",
                            "Accept": "text/event-stream" if spec["stream"] else "application/json",
                        }
                        c.request("POST", "/v1/chat/completions", body=payload, headers=headers)
                        resp = c.getresponse()
                        resp.read()
                    except Exception as e:  # noqa: BLE001
                        sys.stderr.write(f"[obs] {case}: REQUEST FAILED: {e!r}\n")
                        if rec.req is None:
                            continue
                    text = rec.resp["raw"].decode("utf-8", "replace")
                    if (not spec.get("tool")) or ("tool_calls" in text):
                        break

                if rec is None or rec.resp is None:
                    sys.stderr.write(f"[obs] {case}: no response captured\n")
                    continue

                with open(os.path.join(args.outdir, case + ".request.json"), "w") as f:
                    json.dump(rec.req, f, indent=2)
                    f.write("\n")
                with open(os.path.join(args.outdir, case + ".response.http"), "wb") as f:
                    f.write(f"HTTP/1.1 {rec.resp['status']} {rec.resp['reason']}\n".encode())
                    for k, v in rec.resp["headers"]:
                        f.write(f"{k}: {v}\n".encode())
                    f.write(b"\n")
                    f.write(rec.resp["raw"])
                text = rec.resp["raw"].decode("utf-8", "replace")
                ntool = text.count('"tool_calls"')
                case_meta[case] = {
                    "tool_choice_sent": used.get("tool_choice"),
                    "has_tool_calls": "tool_calls" in text,
                    "finish_length": '"length"' in text,
                    "has_logprobs": '"logprobs"' in text,
                }
                sys.stderr.write(
                    f"[obs] {case}: {rec.resp['status']} ({len(rec.resp['raw'])}B) "
                    f"tool_choice={used.get('tool_choice')} tool_calls={ntool}\n")
        finally:
            proxy.shutdown()
            proxy.server_close()

        vintage = {
            "observed_at_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            "server": {
                "kind": "llama.cpp llama-server (OpenAI-compatible: /v1/chat/completions)",
                "binary_sha256": _sha256(args.server),
                "version_output": version,
                "launch_cmd": cmd,
            },
            "model": {
                "path_basename": os.path.basename(args.model),
                "sha256": _sha256(args.model),
                "size_bytes": os.path.getsize(args.model),
            },
            "runtime": {"ctx": args.ctx, "threads": args.threads, "cpu_only": True},
            "cases": cases,
            "case_meta": case_meta,
        }
        with open(os.path.join(args.outdir, "vintage.json"), "w") as f:
            json.dump(vintage, f, indent=2)
            f.write("\n")
        sys.stderr.write("[obs] wrote vintage.json\n")
        return 0
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=20)
        except Exception:
            proc.kill()
        logf.close()


if __name__ == "__main__":
    sys.exit(main())
