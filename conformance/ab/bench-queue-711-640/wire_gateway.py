"""A scripted Anthropic-Messages gateway that RECORDS the request bodies Jack sends.

WHY THIS EXISTS. The two #680 lever cells (`680-maxout`, `680-think`) are the only sets in this
queue whose switch has no reading in the frame, the surface or the debug sink:

  * `JACK_MAX_OUTPUT_TOKENS` decides the `max_tokens` field of every request
    (crates/jack-core/src/agent.rs, `call_max_tokens`), and that number reaches the sink ONLY on
    the empty-capped RETRY line — a normal call writes `model-call ttfb_ms=... output_tokens=...`
    and never the cap.
  * `JACK_THINK_POLICY=adaptive` decides whether a round carries `thinking:{"type":"disabled"}`
    (crates/jack-core/src/think_policy.rs -> crates/jack-provider/src/wire.rs,
    `body.insert("thinking" ...)`), and NO line anywhere records the round's mode.

So the only witness for either switch is the bytes on the wire. This module is that witness: a
real HTTP server the shipped binary talks to, which answers a SCRIPTED sequence of turns and
writes every request body it receives to a directory the judge reads.

WHY A SCRIPT, NOT A MODEL. Two reasons, both of which are the point rather than a shortcut:

  1. **Determinism.** The `680-think` switch fires only on a plain continuation round — a round
     whose trailing message is exactly one successful `ToolResult`, whose issuing assistant turn
     called exactly one tool, with no error and no accompanying text (`wants_thinking`'s four
     conditions). A live model decides for itself when to call a tool, so a gate built on one
     would read "no disabled round" on a perfectly armed arm whenever the model chose to answer
     instead. A scripted server guarantees round 2 IS that shape, every trial.
  2. **Cost.** An activation gate answers "did the switch reach the process". A scripted gateway
     spends no model tokens doing it, which is what lets these two cells be gated at all.

The script is `tool_use` then `text`, so the run has a first round (arming) and a continuation.
The frames are shaped like the captured turns in `conformance/fixtures/provider/sse-tool-turn.sse`
and `sse-text-turn.sse`; only the load-bearing fields are kept (the decoder ignores the rest).
"""

from __future__ import annotations

import gzip
import json
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


def _sse(*events: tuple[str, dict]) -> bytes:
    """An SSE body from `(event, data)` pairs, framed exactly as the captured fixtures are."""
    out = []
    for event, data in events:
        out.append(f"event: {event}\ndata: {json.dumps(data)}\n\n")
    return "".join(out).encode()


def _message_start(input_tokens: int, model: str = "scripted") -> tuple[str, dict]:
    return (
        "message_start",
        {
            "type": "message_start",
            "message": {
                "id": "msg_scripted",
                "type": "message",
                "role": "assistant",
                "content": [],
                "model": model,
                "stop_reason": None,
                "stop_sequence": None,
                "usage": {"input_tokens": input_tokens, "output_tokens": 0},
            },
        },
    )


def tool_use_turn(command: str = "echo smoke", input_tokens: int = 100) -> bytes:
    """Round 1: one `Bash` tool call and `stop_reason: tool_use`.

    ONE `ToolUse` block and nothing beside it is deliberate: that is the assistant shape
    `wants_thinking` requires before a continuation can be classified as plain (a round that
    planned two calls, or that also wrote text, keeps thinking ON by design).
    """
    partial = json.dumps({"command": command, "description": "smoke"})
    return _sse(
        _message_start(input_tokens),
        ("content_block_start",
         {"type": "content_block_start",
          "content_block": {"type": "tool_use", "id": "tool_scripted", "name": "Bash",
                            "input": {}},
          "index": 0}),
        ("content_block_delta",
         {"type": "content_block_delta",
          "delta": {"type": "input_json_delta", "partial_json": partial},
          "index": 0}),
        ("content_block_stop", {"type": "content_block_stop", "index": 0}),
        ("message_delta",
         {"type": "message_delta",
          "delta": {"stop_reason": "tool_use"},
          "usage": {"input_tokens": input_tokens, "output_tokens": 20,
                    "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0}}),
        ("message_stop", {"type": "message_stop"}),
    )


def text_turn(text: str = "DONE", input_tokens: int = 120) -> bytes:
    """Round 2: one text block and `end_turn` — the run finishes here."""
    return _sse(
        _message_start(input_tokens),
        ("content_block_start",
         {"type": "content_block_start",
          "content_block": {"type": "text", "text": ""},
          "index": 0}),
        ("content_block_delta",
         {"type": "content_block_delta",
          "delta": {"type": "text_delta", "text": text},
          "index": 0}),
        ("content_block_stop", {"type": "content_block_stop", "index": 0}),
        ("message_delta",
         {"type": "message_delta",
          "delta": {"stop_reason": "end_turn"},
          "usage": {"input_tokens": input_tokens, "output_tokens": 3,
                    "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0}}),
        ("message_stop", {"type": "message_stop"}),
    )


class Recorder:
    """Every request body this gateway received, in request order.

    The bodies are what the JUDGE reads: `max_tokens` from each, and the `thinking` mode from the
    ones that carry it. Kept as parsed dicts rather than raw text so the judge asserts fields and
    not a byte-for-byte fingerprint of a JSON serializer.
    """

    def __init__(self) -> None:
        self.bodies: list[dict] = []
        self.lock = threading.Lock()

    def add(self, body: dict) -> None:
        with self.lock:
            self.bodies.append(body)

    def snapshot(self) -> list[dict]:
        with self.lock:
            return list(self.bodies)


def _read_body(handler: BaseHTTPRequestHandler) -> bytes:
    length = int(handler.headers.get("Content-Length", 0) or 0)
    raw = handler.rfile.read(length) if length else b""
    if handler.headers.get("Content-Encoding", "") == "gzip":
        try:
            raw = gzip.decompress(raw)
        except OSError:
            pass
    return raw


def serve(script: tuple[bytes, ...], host: str = "127.0.0.1") -> tuple[str, Recorder, "Server"]:
    """Start the gateway on a free loopback port. Returns `(base_url, recorder, server)`.

    One body per call, answered with `script[i]`, and the LAST scripted turn repeats for any
    further call. Repeating the closing turn rather than erroring is what keeps a run that takes
    one more round than expected from failing the gate for a reason that is not the switch.
    """
    recorder = Recorder()
    state = {"n": 0}
    lock = threading.Lock()

    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *args) -> None:  # noqa: D401 - silence the default access log
            return

        def do_POST(self) -> None:  # noqa: N802 - BaseHTTPRequestHandler's spelling
            raw = _read_body(self)
            try:
                body = json.loads(raw) if raw else {}
            except json.JSONDecodeError:
                body = {"_unparsable": raw.decode("utf-8", "replace")[:4000]}
            recorder.add(body)
            with lock:
                index = min(state["n"], len(script) - 1)
                state["n"] += 1
            payload = script[index]
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(payload)))
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(payload)
            self.wfile.flush()

    server = ThreadingHTTPServer((host, 0), Handler)
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    host, port = server.server_address[:2]
    return f"http://{host}:{port}", recorder, server


def _self_test() -> int:
    """Prove the gateway answers a scripted sequence and records each body. No binary, no model."""
    import urllib.request

    failures: list[str] = []

    def eq(label: str, got, want) -> None:
        if got != want:
            failures.append(f"{label}: got {got!r}, want {want!r}")
        else:
            print(f"ok   {label}")

    base, recorder, server = serve((tool_use_turn(), text_turn()))
    try:
        replies = []
        for body in (
            {"max_tokens": 28672, "thinking": {"type": "disabled"}},
            {"max_tokens": 28672},
        ):
            req = urllib.request.Request(
                f"{base}/v1/messages",
                data=json.dumps(body).encode(),
                headers={"Content-Type": "application/json"},
            )
            with urllib.request.urlopen(req, timeout=10) as resp:  # noqa: S310 - loopback only
                replies.append(resp.read().decode())
        # The Nth call gets the Nth scripted turn: round 1 is the tool call, round 2 closes the run.
        eq("the first call is answered with the tool_use script",
           '"name": "Bash"' in replies[0], True)
        eq("the second call is answered with the closing text turn",
           "end_turn" in replies[1], True)
        eq("both request bodies were recorded", len(recorder.snapshot()), 2)
        eq("the recorded body carries the cap", recorder.snapshot()[0].get("max_tokens"), 28672)
        eq("the recorded body carries the thinking mode",
           recorder.snapshot()[0].get("thinking"), {"type": "disabled"})
        # A third call past the end of the script repeats the LAST turn rather than erroring.
        req = urllib.request.Request(f"{base}/v1/messages", data=b"{}",
                                    headers={"Content-Type": "application/json"})
        with urllib.request.urlopen(req, timeout=10) as resp:  # noqa: S310 - loopback only
            third = resp.read().decode()
        eq("a call past the script repeats the closing turn", "end_turn" in third, True)
    finally:
        server.shutdown()
        server.server_close()

    if failures:
        for f in failures:
            print(f"FAIL {f}")
        return 1
    print("all wire-gateway selftests passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(_self_test())
