#!/usr/bin/env python3
"""Prove the bundled Hunch zipapp serves `POST /v1/judge` over plain HTTP (#436 S3).

The archive deliberately carries no ASGI stack (#269/A3), but SAGE's memory gate speaks HTTP to
a Hunch service. `scripts/hunch-zipapp-main.py serve` therefore falls back to a stdlib server over
the same `hunch` library and `HUNCH_CONFIG` file. This drives that path end-to-end with an
in-process stub backend: no model, no network, no GPU.

    python3 ops/hunch-http-selftest.py <hunch.pyz>

Exit 0 when `/health` reports the configured model served and one judgement returns the stub's
probability; any failure is named on stderr.
"""
from __future__ import annotations

import json
import math
import os
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

STUB_MODEL = "hunch-selftest-stub"
STUB_P = 0.9


class Stub(BaseHTTPRequestHandler):
    """An OpenAI-compatible backend: `/v1/models` for health, one logprob Y answer."""

    protocol_version = "HTTP/1.1"

    def log_message(self, *_args) -> None:
        pass

    def _send(self, code: int, body: dict) -> None:
        payload = json.dumps(body).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def do_GET(self) -> None:  # noqa: N802 (http.server API)
        if self.path.startswith("/v1/models"):
            self._send(200, {"data": [{"id": STUB_MODEL}]})
        else:
            self._send(404, {"error": "not found"})

    def do_POST(self) -> None:  # noqa: N802 (http.server API)
        length = int(self.headers.get("Content-Length") or 0)
        self.rfile.read(length)
        token = {
            "token": "Y",
            "logprob": math.log(STUB_P),
            "top_logprobs": [
                {"token": "Y", "logprob": math.log(STUB_P)},
                {"token": "N", "logprob": math.log(1 - STUB_P)},
            ],
        }
        self._send(
            200,
            {
                "id": "stub",
                "object": "chat.completion",
                "model": STUB_MODEL,
                "choices": [
                    {
                        "index": 0,
                        "message": {"role": "assistant", "content": "Y"},
                        "finish_reason": "stop",
                        "logprobs": {"content": [token]},
                    }
                ],
                "usage": {"prompt_tokens": 5, "completion_tokens": 1, "total_tokens": 6},
            },
        )


def free_port() -> int:
    import socket

    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def main() -> int:
    if len(sys.argv) != 2:
        print("usage: hunch-http-selftest.py <hunch.pyz>", file=sys.stderr)
        return 2
    zipapp = sys.argv[1]
    if not os.path.isfile(zipapp):
        print(f"hunch-http-selftest: no archive at {zipapp}", file=sys.stderr)
        return 2

    stub = ThreadingHTTPServer(("127.0.0.1", 0), Stub)
    stub.daemon_threads = True
    threading.Thread(target=stub.serve_forever, daemon=True).start()
    backend = f"http://127.0.0.1:{stub.server_address[1]}"

    fd, config = tempfile.mkstemp(suffix=".toml")
    with os.fdopen(fd, "w") as handle:
        handle.write(
            f'[backend]\nurl = "{backend}"\n\n[service]\ndefault_model = "judge"\n'
            'max_concurrency = 1\ntimeout_s = 30\nretries = 1\n\n'
            f'[models.judge]\nbackend_model = "{STUB_MODEL}"\nmode = "one_token"\n'
        )

    port = free_port()
    env = dict(
        os.environ,
        HUNCH_CONFIG=config,
        HUNCH_HOST="127.0.0.1",
        HUNCH_PORT=str(port),
        HUNCH_LOG="warning",
    )
    process = subprocess.Popen(
        [sys.executable, zipapp, "serve"],
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
    )
    base = f"http://127.0.0.1:{port}"
    failures = []
    try:
        health = None
        for _ in range(100):
            try:
                with urllib.request.urlopen(base + "/health", timeout=2) as response:
                    health = json.loads(response.read())
                if health.get("ok"):
                    break
            except Exception:  # noqa: BLE001 - not-yet-ready is the normal state
                pass
            if process.poll() is not None:
                failures.append(
                    "the zipapp exited before answering /health: "
                    + process.stderr.read().decode(errors="replace")[:500]
                )
                break
            time.sleep(0.1)
        if not health or not health.get("ok"):
            failures.append(f"/health never reported the model served (last: {health!r})")
        if not failures:
            payload = json.dumps(
                {
                    "context": {"memory": "The staging database listens on port 6432."},
                    "checks": {
                        "lasting": {
                            "kind": "yesno",
                            "question": "Should this be stored as lasting memory?",
                            "yes_if": "a fact about the world",
                            "no_if": "a remark about this session",
                        }
                    },
                }
            ).encode()
            request = urllib.request.Request(
                base + "/v1/judge",
                data=payload,
                headers={"content-type": "application/json"},
                method="POST",
            )
            with urllib.request.urlopen(request, timeout=30) as response:
                out = json.loads(response.read())
            got = out["results"]["lasting"]["p_yes"]
            if abs(got - STUB_P) > 1e-6:
                failures.append(f"p_yes was {got!r}, expected {STUB_P}")
            if out.get("model") != STUB_MODEL:
                failures.append(f"model was {out.get('model')!r}, expected {STUB_MODEL!r}")
    finally:
        process.terminate()
        try:
            process.wait(timeout=5)
        except Exception:  # noqa: BLE001
            process.kill()
        stub.shutdown()
        os.unlink(config)

    if failures:
        for failure in failures:
            print(f"hunch-http-selftest: FAIL: {failure}", file=sys.stderr)
        return 1
    print("HUNCH HTTP SELFTEST PASSED: stdlib /health and /v1/judge answered")
    return 0


if __name__ == "__main__":
    sys.exit(main())
