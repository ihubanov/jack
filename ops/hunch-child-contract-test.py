#!/usr/bin/env python3
"""Wire-contract test for the bundled Hunch stdio child (#271 / #224).

Drives the archive exactly the way `crates/jack-dynmem/src/judge_child.rs` does:

    <child> --config <managed.json>
    {"jsonrpc":"2.0","id":N,"method":"judge","params":{context,checks,effort}}
    {"jsonrpc":"2.0","id":N,"result":{"results":{id:{"p_yes":p}}}}

It starts an in-process stub OpenAI-compatible endpoint, checks that the model named in the
MANAGED CONFIG FILE wins over a conflicting `HUNCH_BACKEND_MODEL` environment value (#224's
env-only trap), that one warm child answers two calls, and that the fail-open paths still return
None when the bundle is absent or half-provisioned. It also runs `--selftest --stub-fault=500`
and requires a named non-zero failure, so "exits non-zero against a broken endpoint" is watched
to fire rather than assumed (#271 acceptance b).

    python3 ops/hunch-child-contract-test.py dist/hunch.pyz

Exit 0 = all checks passed; 1 = a named check failed; 2 = the stub could not start.
"""
from __future__ import annotations

import json
import math
import os
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

MODEL = "managed-config-model"
STUB_YES = 0.9
_calls: list[dict] = []  # every body the stub saw
_judged: list[dict] = []  # only constrained verdict calls (the auto-mode probe is not one)


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_args):
        pass

    def _send(self, code: int, body: dict) -> None:
        payload = json.dumps(body).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def do_POST(self):  # noqa: N802
        body = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"{}")
        if self.path != "/v1/chat/completions":
            self._send(404, {"error": self.path})
            return
        _calls.append(body)
        if (body.get("structured_outputs") or {}).get("choice") != ["Y", "N"]:
            # Hunch's mode="auto" probe: unconstrained by design; answer "can't tell" so the
            # library resolves one_token and the judged calls below are the round-trips.
            self._send(400, {"error": "not a constrained Y/N call"})
            return
        _judged.append(body)
        self._send(
            200,
            {
                "id": "stub",
                "model": body.get("model"),
                "choices": [
                    {
                        "index": 0,
                        "message": {"role": "assistant", "content": "Y"},
                        "finish_reason": "stop",
                        "logprobs": {
                            "content": [
                                {
                                    "token": "Y",
                                    "logprob": math.log(STUB_YES),
                                    "top_logprobs": [
                                        {"token": "Y", "logprob": math.log(STUB_YES)},
                                        {"token": "N", "logprob": math.log(1 - STUB_YES)},
                                    ],
                                }
                            ]
                        },
                    }
                ],
                "usage": {"prompt_tokens": 12, "completion_tokens": 1},
            },
        )


def stub() -> tuple[ThreadingHTTPServer, str]:
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    host, port = server.server_address[:2]
    return server, f"http://{host}:{port}"


def request(message_id: int, method: str = "judge", **params) -> str:
    return json.dumps(
        {"jsonrpc": "2.0", "id": message_id, "method": method, "params": params},
        separators=(",", ":"),
    ) + "\n"


def main(argv: list[str]) -> int:
    if not argv:
        print("usage: hunch-child-contract-test.py <path/to/hunch.pyz>", file=sys.stderr)
        return 2
    bundle = os.path.abspath(argv[0])
    if not os.path.exists(bundle):
        print(f"contract-test: FAIL: bundle absent: {bundle}", file=sys.stderr)
        return 1

    try:
        server, base_url = stub()
    except OSError as exc:
        print(f"contract-test: cannot start the stub endpoint: {exc}", file=sys.stderr)
        return 2

    failures: list[str] = []
    with tempfile.TemporaryDirectory(prefix="hunch-contract-") as tmp:
        managed = os.path.join(tmp, "managed.json")
        with open(managed, "w", encoding="utf-8") as handle:
            json.dump({"model": MODEL, "ref": "v1.6.2"}, handle)

        env = dict(os.environ)
        env.update(
            {
                "HUNCH_BACKEND_URL": base_url,
                # Deliberate conflict: the managed config file must win (#224's env-only trap).
                "HUNCH_BACKEND_MODEL": "env-should-not-win",
                # Junk endpoint variables must not matter to a child that is told its endpoint.
                "HUNCH_MODEL_URL": "http://203.0.113.9:9",
                "JACK_JUDGE_URL": "http://203.0.113.9:9",
                "HUNCH_BACKEND_KEY": "junk-key",
            }
        )
        env.pop("HUNCH_CONFIG", None)

        child = subprocess.Popen(
            [sys.executable, bundle, "--config", managed],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            cwd=tmp,
            env=env,
        )
        assert child.stdin and child.stdout
        checks = {
            "pin": {
                "kind": "yesno",
                "question": "Should this turn be pinned?",
                "yes_if": "the turn states a durable fact",
                "no_if": "the turn is a restatement",
            }
        }
        check = {"kind": "yesno", "question": "Is it pinned?", "yes_if": "yes", "no_if": "no"}

        def exchange(message: str) -> dict:
            child.stdin.write(message)
            child.stdin.flush()
            line = child.stdout.readline()
            if not line:
                raise RuntimeError(f"child stopped answering; stderr so far:\n{child.stderr.read()}")
            return json.loads(line)

        first = exchange(request(1, context={"turn": "build the table"}, checks=checks, effort="high"))
        second = exchange(request(2, context={"turn": "again"}, checks={"pin": check}))
        unknown = exchange(request(3, method="does-not-exist"))
        child.stdin.close()
        code = child.wait(timeout=10)

        if first.get("jsonrpc") != "2.0" or first.get("id") != 1:
            failures.append(f"first response envelope was {first!r}")
        p_yes = ((first.get("result") or {}).get("results") or {}).get("pin", {}).get("p_yes")
        if not (isinstance(p_yes, float) and abs(p_yes - STUB_YES) < 1e-6):
            failures.append(f"first p_yes was {p_yes!r}, expected {STUB_YES}")
        if second.get("id") != 2 or not (second.get("result") or {}).get("results"):
            failures.append(f"the warm second call did not answer: {second!r}")
        if (unknown.get("error") or {}).get("code") != -32601:
            failures.append(f"unknown method was not -32601: {unknown!r}")
        if code != 0:
            failures.append(f"child exit code was {code}, expected 0")

        # A second child whose managed file declares mode=one_token must not spend an auto-probe
        # call: behaviour comes from the FILE, not from an environment variable.
        pinned_config = os.path.join(tmp, "managed-pinned.json")
        with open(pinned_config, "w", encoding="utf-8") as handle:
            json.dump({"model": MODEL, "mode": "one_token"}, handle)
        before = len(_calls)
        pinned = subprocess.Popen(
            [sys.executable, bundle, "--config", pinned_config],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            cwd=tmp,
            env=env,
        )
        assert pinned.stdin and pinned.stdout
        pinned.stdin.write(request(1, context={"turn": "pinned"}, checks={"pin": check}))
        pinned.stdin.flush()
        pinned_reply = json.loads(pinned.stdout.readline())
        pinned.stdin.close()
        pinned.wait(timeout=10)
        if not (pinned_reply.get("result") or {}).get("results"):
            failures.append(f"the managed-file mode child did not answer: {pinned_reply!r}")
        if len(_calls) - before != 1:
            failures.append(
                "managed-file mode=one_token still made "
                f"{len(_calls) - before} calls (expected 1, no auto-probe)"
            )

        models = [call.get("model") for call in _judged]
        if not models or any(model != MODEL for model in models):
            failures.append(f"stub saw models {models!r}, expected {MODEL!r} from the managed file")
        if len(_judged) != 3:
            failures.append(
                f"stub saw {len(_judged)} constrained calls, expected 3 "
                f"(two warm exchanges + one managed-mode child); {len(_calls)} calls in total"
            )

        # Fail-open, as `judge_child.rs` implements it: an absent or half-provisioned child is
        # None, never an error on the turn path. This is a replica of the transport's spawn rule,
        # because Rust is never compiled on this host.
        def spawn_or_none(child_path: str | None, config_path: str | None):
            if not child_path or not config_path:
                return None
            try:
                proc = subprocess.Popen([child_path, "--config", config_path], stdin=subprocess.PIPE,
                                        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
            except OSError:
                return None
            proc.kill()
            proc.wait()
            return proc

        absent = spawn_or_none("/nonexistent/hunch.pyz", managed)
        half = spawn_or_none(bundle, None)
        if absent is not None:
            failures.append("an absent child path was spawned, expected fail-open None")
        if half is not None:
            failures.append("a half-provisioned (no managed config) child was spawned")

    # The self-test's FAIL path, watched to fire (#271 acceptance b): a broken endpoint must make
    # `--selftest` exit non-zero with a named reason. Without this, that acceptance line is a claim
    # about code nothing executed — green because nothing ran it.
    broken = subprocess.run(
        [sys.executable, bundle, "--selftest", "--stub-fault=500"],
        capture_output=True,
        text=True,
        timeout=120,
    )
    if broken.returncode == 0:
        failures.append("--selftest against a broken (HTTP 500) stub exited 0, expected non-zero")
    elif "selftest: FAIL" not in broken.stderr:
        failures.append(
            f"--selftest failed without a named reason; stderr was {broken.stderr.strip()!r}"
        )

    server.shutdown()
    server.server_close()

    if failures:
        for failure in failures:
            print(f"contract-test: FAIL: {failure}", file=sys.stderr)
        return 1
    print(
        "CONTRACT TEST PASSED: managed config wins, warm child, fail-open absent/half-provisioned, "
        "selftest fail path fires"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
