#!/usr/bin/env python3
"""#277 witness: does the SHIPPED binary bound its resident tool-result payload across prompts?

WHAT IS MEASURED.  The release (`jack_dynmem::evict_resident_payloads`, wired at the top of
`Agent::run_with`) runs once per RUN — one user prompt in the REPL, one `-p` turn — over the
history the session carried in. This harness drives N PROMPTS of one session with the shipped
binary and a local stub model, and reads the `RESIDENT-STATS` line the binary prints at each run
entry, on BOTH sides of the release: `pre` (carried in) and `post` (left after eviction). A
large text Read and a large image Read alternate, so both payload kinds are covered.

WHY BOTH SIDES.  A `post`-only series cannot distinguish "eviction worked" from "nothing ever
accumulated" — it would report a bound that was never under pressure. PASS therefore requires at
least one observed DROP (`pre > post`) AND every post-drop sample under the limit. No drop is
INCONCLUSIVE, not PASS: a harness that cannot reach the informative branch must not go green.

THE GROWTH-WITH-NO-RELEASE FAIL (#277 R1).  "No drop" has a second cause that must NOT be waved
through as inconclusive: the payload grows but nothing is ever released, because the class is not
counted (the pre-#277 `Write`/`Edit` input body: retained, counted zero — the gate could read green
while memory grew) or because every counted byte is unevictable. Growth with no release is FAIL.

THE TWO ARMS.  `read` alternates a large text Read and a large image Read (tool-RESULT payload);
`write` asks for a `Write` whose `content` is the payload (tool-USE input body, R1's class). Both
run by default; the verdict is the worst arm. `--scenario read|write` runs one.

WHY A REDUCED BUDGET.  The shipped budget is 64 MiB, which a CI run cannot cross in a bounded
number of prompts. `--budget-kib` lowers it so the pass is REACHABLE here; the mechanism and the
bound are what this witnesses, not the default's value. The line says `budget_kib=` on its face.

WHY `-p --resume` AND NOT A PTY.  Each `-p --resume` invocation restores the session history and
starts one `run_with`, which is exactly the per-run cadence under test — no TUI needed, and the
release is the same production call site. (A single `-p` run cannot witness it: `max_turns` is 8,
so at most 17 messages exist and `keep_recent` is 16 — nothing is ever evictable.)

USAGE
  ops/dynmem-resident-budget.sh --binary ./bin/jack [--turns 12] [--budget-kib 20480]
  ops/dynmem-resident-budget.sh --binary ./bin/jack --scenario write [--turns 10]
  ops/dynmem-resident-budget.sh --self-test      # analyzer only: proves the FAIL path can fire

EXIT  0 PASS · 1 FAIL · 2 INCONCLUSIVE · 3 harness error (bad binary, no samples, stub down)
"""

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import uuid
import zlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

TEXT_BYTES = 1_200_000
WRITE_BYTES = 1_200_000
PNG_SIDE = 600
PREFIX = "RESIDENT-STATS"
# A `Write` body is one message per prompt (not a tool result), so the write arm needs fewer
# prompts to cross the same budget; 10 still clears `keep_recent=16` (~4 prompts) twice over.
WRITE_TURNS_DEFAULT = 10


# --------------------------------------------------------------------------- payload generation
def make_text_file(path: str) -> None:
    # ONE line: Read's 2000-line cap must not truncate the payload.
    with open(path, "w", encoding="utf-8") as fh:
        fh.write("x" * TEXT_BYTES)


def make_png(path: str, side: int = PNG_SIDE) -> None:
    """A valid, large PNG built with stdlib only (zlib level 0: stored, so the file stays big)."""
    raw = bytearray()
    for y in range(side):
        raw.append(0)  # filter type: none
        raw.extend(((x * 7 + y * 13) & 0xFF) for x in range(side * 3))

    def chunk(kind: bytes, data: bytes) -> bytes:
        return (
            len(data).to_bytes(4, "big")
            + kind
            + data
            + zlib.crc32(kind + data).to_bytes(4, "big")
        )

    ihdr = (
        side.to_bytes(4, "big")
        + side.to_bytes(4, "big")
        + bytes([8, 2, 0, 0, 0])  # 8-bit RGB
    )
    body = (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(bytes(raw), 0))
        + chunk(b"IEND", b"")
    )
    with open(path, "wb") as fh:
        fh.write(body)


# --------------------------------------------------------------------------- stub model server
class Stub:
    """Serves `tool_use` then `end_turn` per prompt.

    `read` alternates a large text Read and a large image Read (tool-RESULT payload); `write`
    asks for a `Write` whose `content` is the payload (tool-USE **input body** — the class #277 R1
    found retained-for-the-session, counted zero, never evicted).
    """

    def __init__(self, scenario: str, text_path: str, png_path: str, write_dir: str):
        self.scenario = scenario
        self.text_path = text_path
        self.png_path = png_path
        self.write_dir = write_dir
        self.served = 0
        self.lock = threading.Lock()

    def next_response(self):
        with self.lock:
            idx = self.served
            self.served += 1
        turn = idx // 2  # two model calls per prompt: one tool turn, one text turn
        if idx % 2 == 0:
            if self.scenario == "write":
                # A NEW path each turn: Write's §1 read-before-write applies only to an existing file.
                path = os.path.join(self.write_dir, f"out-{turn}.txt")
                return _sse_tool_use(
                    f"toolu_{idx}",
                    path,
                    name="Write",
                    input_obj={"file_path": path, "content": "w" * WRITE_BYTES},
                )
            path = self.text_path if turn % 2 == 0 else self.png_path
            return _sse_tool_use(f"toolu_{idx}", path)
        return _sse_text("read it" if self.scenario == "read" else "wrote it")

    @property
    def prompts_served(self) -> int:
        return self.served // 2


def _sse(events) -> bytes:
    out = []
    for name, payload in events:
        out.append(f"event: {name}\ndata: {json.dumps(payload)}\n\n")
    return "".join(out).encode()


def _start(model="stub-model"):
    return (
        "message_start",
        {
            "type": "message_start",
            "message": {
                "id": "msg_stub",
                "type": "message",
                "role": "assistant",
                "content": [],
                "model": model,
                "stop_reason": None,
                "stop_sequence": None,
                "usage": {"input_tokens": 10, "output_tokens": 0},
            },
        },
    )


def _sse_tool_use(tool_id: str, path: str, name: str = "Read", input_obj=None) -> bytes:
    partial = json.dumps(input_obj if input_obj is not None else {"file_path": path})
    return _sse(
        [
            _start(),
            (
                "content_block_start",
                {
                    "type": "content_block_start",
                    "content_block": {
                        "type": "tool_use",
                        "id": tool_id,
                        "name": name,
                        "input": {},
                    },
                    "index": 0,
                },
            ),
            (
                "content_block_delta",
                {
                    "type": "content_block_delta",
                    "delta": {"type": "input_json_delta", "partial_json": partial},
                    "index": 0,
                },
            ),
            ("content_block_stop", {"type": "content_block_stop", "index": 0}),
            (
                "message_delta",
                {
                    "type": "message_delta",
                    "delta": {"stop_reason": "tool_use"},
                    "usage": {"input_tokens": 10, "output_tokens": 5},
                },
            ),
            ("message_stop", {"type": "message_stop"}),
        ]
    )


def _sse_text(text: str) -> bytes:
    return _sse(
        [
            _start(),
            (
                "content_block_start",
                {
                    "type": "content_block_start",
                    "content_block": {"type": "text", "text": ""},
                    "index": 0,
                },
            ),
            (
                "content_block_delta",
                {
                    "type": "content_block_delta",
                    "delta": {"type": "text_delta", "text": text},
                    "index": 0,
                },
            ),
            ("content_block_stop", {"type": "content_block_stop", "index": 0}),
            (
                "message_delta",
                {
                    "type": "message_delta",
                    "delta": {"stop_reason": "end_turn"},
                    "usage": {"input_tokens": 10, "output_tokens": 2},
                },
            ),
            ("message_stop", {"type": "message_stop"}),
        ]
    )


def serve(stub: Stub):
    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def do_POST(self):  # noqa: N802 (http.server contract)
            length = int(self.headers.get("Content-Length") or 0)
            if length:
                self.rfile.read(length)
            # The judge rides the session's own base URL, so its `POST /v1/judge` lands here too.
            # It must NOT take a `next_response()` slot: that index counts two model calls per
            # prompt, so a judge call would shift the ToolUse/text pairing for every later turn and
            # the arm would stop writing at all (measured: a flat `pre=0 post=0` on every turn,
            # against 4.8 MB per turn when the judge is not in the way). Answer it as JSON with no
            # `results` — no verdict, so the caller fails open — and leave the index alone.
            if self.path.rstrip("/").endswith("/v1/judge"):
                body = b"{}"
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(body)
                self.wfile.flush()
                return
            body = stub.next_response()
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(body)
            self.wfile.flush()

        def log_message(self, *_args):  # silence per-request logging
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


# --------------------------------------------------------------------------- parsing + verdict
def parse_sample(stderr: str):
    """Every `RESIDENT-STATS` line, as dicts of ints. Ignores all other output, anchored on PREFIX."""
    rows = []
    for line in stderr.splitlines():
        line = line.strip()
        if not line.startswith(PREFIX + " "):
            continue
        row = {}
        for token in line[len(PREFIX) + 1 :].split():
            key, _, value = token.partition("=")
            if key and value.isdigit():
                row[key] = int(value)
        if {"pre", "post"} <= row.keys():
            rows.append(row)
    return rows


def classify(rows, turns: int, limit: int):
    """The verdict. `limit` is the resident budget in BYTES (the same quantity as pre/post)."""
    if len(rows) < turns:
        return "INCONCLUSIVE", {"reason": "fewer prompts observed than requested"}
    drop_at = next((i for i, r in enumerate(rows) if r["pre"] > r["post"]), None)
    if drop_at is None:
        # #277 R1: growth with no release is a leak, not "nothing to see". Scope, stated exactly:
        # growth is read off `pre`, the binary's net ledger, so this branch sees COUNTED bytes that
        # never come back. An UNCOUNTED class cannot move `pre` at all — it reads flat and lands in
        # the INCONCLUSIVE branch below; that axis is caught by the Rust control arm
        # (`write_bodies_are_bounded_and_the_count_is_non_vacuous`, `ResidentLimits::disabled()`),
        # not here. Do not let this reason string claim a detector this function does not have.
        growth = rows[-1]["pre"] - rows[0]["pre"]
        if growth > 0:
            return "FAIL", {
                "reason": "counted bytes grew with no release (counted but unevictable)",
                "growth": growth,
            }
        return "INCONCLUSIVE", {"reason": "no drop observed: the release never had pressure"}
    post = [r["post"] for r in rows[drop_at:]]
    max_post = max(post)
    if max_post > limit:
        return "FAIL", {"reason": "post-release payload exceeded the limit", "max_post": max_post}
    return "PASS", {"max_post": max_post}


def report(rows, verdict, detail, limit, budget_kib, arm: str) -> str:
    max_delta = max((r["pre"] - r["post"]) for r in rows) if rows else 0
    max_post = detail.get("max_post", max((r["post"] for r in rows), default=0))
    return (
        f"BOUND: arm={arm} max_delta={max_delta} max_post={max_post} limit={limit} "
        f"prompts={len(rows)} budget_kib={budget_kib} {verdict}"
        + (f" ({detail['reason']})" if detail.get("reason") else "")
    )


def worst(verdicts) -> str:
    """The aggregate verdict over arms: FAIL beats INCONCLUSIVE beats PASS."""
    for level in ("FAIL", "INCONCLUSIVE"):
        if level in verdicts:
            return level
    return "PASS"


def aggregate_exit(verdicts) -> int:
    """Aggregate verdict -> process exit: 0 PASS · 1 FAIL · 2 INCONCLUSIVE.

    Derived from the SAME `worst()` that prints the verdict, never from a numeric max of per-arm
    codes: FAIL=1 < INCONCLUSIVE=2, so `max()` would report FAIL as exit 2 whenever another arm
    was INCONCLUSIVE while still printing FAIL. Word and code must agree; a self-test row pins the
    FAIL+INCONCLUSIVE pair because it is the only pair where the two orderings disagree.
    """
    return {"PASS": 0, "FAIL": 1}.get(worst(verdicts), 2)


# --------------------------------------------------------------------------- self-test
def self_test() -> int:
    limit = 20 * 1024 * 1024
    ok = True

    # pre grows with every prompt; post tracks pre until the untouched recent window fills, then
    # plateaus (that window is bounded) — one observed drop, every later post under the limit.
    bounded = [
        {
            "pre": 3_000_000 * i,
            "post": 3_000_000 * i if 3_000_000 * i <= 16_000_000 else 15_000_000,
        }
        for i in range(1, 13)
    ]
    verdict, detail = classify(bounded, 12, limit)
    print(
        f"self-test bounded-with-drop   -> {verdict} "
        f"({report(bounded, verdict, detail, limit, 20480, 'read')})"
    )
    ok &= verdict == "PASS"

    # Planted 2 MiB/turn growth that never comes back under the limit: must FAIL, not pass.
    planted = [
        {"pre": 2_000_000 * i, "post": (2_000_000 * i) if i < 6 else 2_000_000 * i - 1_000}
        for i in range(1, 13)
    ]
    verdict, detail = classify(planted, 12, limit)
    print(
        f"self-test planted-growth       -> {verdict} "
        f"({report(planted, verdict, detail, limit, 20480, 'read')})"
    )
    ok &= verdict == "FAIL"

    # #277 R1: bytes accumulate and NOTHING is ever released — the uncounted/unevictable class.
    # This must FAIL: calling it "inconclusive" is how a leak reads green.
    unreleased = [{"pre": 700_000 * (i + 1), "post": 700_000 * (i + 1)} for i in range(12)]
    verdict, detail = classify(unreleased, 12, limit)
    print(
        f"self-test growth-no-release   -> {verdict} "
        f"({report(unreleased, verdict, detail, limit, 20480, 'write')})"
    )
    ok &= verdict == "FAIL"

    # No drop and NO growth: the genuinely vacuous class. Must be INCONCLUSIVE, never PASS and
    # never FAIL — this is what distinguishes it from the leak above.
    flat = [{"pre": 1000, "post": 1000} for _ in range(12)]
    verdict, detail = classify(flat, 12, limit)
    print(f"self-test no-drop              -> {verdict}")
    ok &= verdict == "INCONCLUSIVE"

    # Several arms: the worst wins, and a single PASS must never mask a FAIL.
    ok &= worst(["PASS", "PASS"]) == "PASS"
    ok &= worst(["PASS", "INCONCLUSIVE"]) == "INCONCLUSIVE"
    ok &= worst(["INCONCLUSIVE", "FAIL"]) == "FAIL"
    print("self-test arm-aggregation      -> worst(PASS,PASS)=PASS worst(..,FAIL)=FAIL")

    # The exit code must agree with the printed word. FAIL and INCONCLUSIVE are the ONLY pair
    # whose numeric codes (1 < 2) order opposite to their severity (FAIL > INCONCLUSIVE), so a
    # numeric max would report a leaking arm as exit 2 ("INCONCLUSIVE") whenever another arm
    # was inconclusive. Pin every pair the aggregation can produce.
    ok &= aggregate_exit(["PASS", "PASS"]) == 0
    ok &= aggregate_exit(["PASS", "INCONCLUSIVE"]) == 2
    ok &= aggregate_exit(["FAIL", "PASS"]) == 1
    ok &= aggregate_exit(["FAIL", "INCONCLUSIVE"]) == 1
    print("self-test arm-exit-code        -> (PASS,PASS)=0 (PASS,INC)=2 (FAIL,PASS)=1 (FAIL,INC)=1")

    short = bounded[:5]
    verdict, _ = classify(short, 12, limit)
    print(f"self-test too-few-prompts      -> {verdict}")
    ok &= verdict == "INCONCLUSIVE"

    sample = (
        "noise line\n"
        f"{PREFIX} turn=1 pre=10 post=10 rss_kb=123 bad=nan budget_kib=20480\n"
        f"  {PREFIX} turn=2 pre=20 post=5 rss_kb=na budget_kib=20480\n"
    )
    rows = parse_sample(sample)
    print(f"self-test parse                -> {rows}")
    ok &= len(rows) == 2 and rows[1]["pre"] == 20 and rows[1]["post"] == 5

    print("SELF-TEST " + ("PASS" if ok else "FAIL"))
    return 0 if ok else 1


# --------------------------------------------------------------------------- the run
def drive(binary: str, turns: int, budget_kib: int, scenario: str):
    """Run one arm. Returns `(verdict, exit_code)`; FAIL > INCONCLUSIVE > PASS."""
    work = tempfile.mkdtemp(prefix=f"dynmem-resident-{scenario}-")
    text_path = os.path.join(work, "heavy.txt")
    png_path = os.path.join(work, "big.png")
    config_home = os.path.join(work, "config")
    os.makedirs(config_home, exist_ok=True)
    make_text_file(text_path)
    make_png(png_path)

    stub = Stub(scenario, text_path, png_path, work)
    server = serve(stub)
    port = server.server_address[1]

    env = {
        k: v
        for k, v in os.environ.items()
        if k.lower() not in {"http_proxy", "https_proxy", "all_proxy"}
    }
    env.update(
        {
            "JACK_BASE_URL": f"http://127.0.0.1:{port}",
            "JACK_API_KEY": "witness-not-a-key",
            "JACK_MODEL": "stub-model",
            # Must be one of jack_provider::ADAPTER_NAMES — `anthropic` was refused by the CLI
            # ("unknown --provider"), which made `--trust-workspace` exit 1 and the probe
            # HARNESS-ERROR before a single turn ran (#278, job 78493 at f8ef2738).
            "JACK_PROVIDER": "anthropic-wire",
            "JACK_CONFIG_DIR": config_home,
            "NO_PROXY": "127.0.0.1,localhost",
            "no_proxy": "127.0.0.1,localhost",
        }
    )

    # #188: `--trust-workspace` RECORDS the cwd as trusted and EXITS — it is a pre-step, not a
    # per-turn flag. Without it the tool invocation is refused in a fresh directory.
    trusted = subprocess.run(
        [binary, "--trust-workspace"], env=env, cwd=work, capture_output=True, text=True, timeout=60
    )
    if trusted.returncode != 0:
        print(f"HARNESS-ERROR: --trust-workspace rc={trusted.returncode}")
        print("\n".join(trusted.stderr.strip().splitlines()[-12:]))
        server.shutdown()
        return "ERROR", 3

    session = str(uuid.uuid4())
    rows = []
    allowed = "Read" if scenario == "read" else "Write"
    try:
        for turn in range(1, turns + 1):
            args = [
                binary,
                "-p",
                f"{scenario} file {turn} and report",
                "--resident-stats",
                str(budget_kib),
                "--allowed-tools",
                allowed,
                "--model",
                "stub-model",
            ]
            args += ["--session-id", session] if turn == 1 else ["--resume", session]
            proc = subprocess.run(
                args, env=env, cwd=work, capture_output=True, text=True, timeout=180
            )
            found = parse_sample(proc.stderr)
            if proc.returncode != 0 or not found:
                tail = "\n".join(proc.stderr.strip().splitlines()[-12:])
                print(f"turn={turn} HARNESS-ERROR rc={proc.returncode}")
                print(tail)
                return "ERROR", 3
            row = found[-1]
            row["turn"] = turn
            rows.append(row)
            print(
                f"arm={scenario} turn={turn} pre={row['pre']} post={row['post']} "
                f"rss_kb={row.get('rss_kb', 'na')} budget_kib={budget_kib}",
                flush=True,
            )
    finally:
        server.shutdown()

    limit = budget_kib * 1024
    verdict, detail = classify(rows, turns, limit)
    print(report(rows, verdict, detail, limit, budget_kib, scenario))
    if stub.prompts_served < turns:
        print(f"NOTE: stub served {stub.prompts_served} prompts, expected {turns}")
    shutil.rmtree(work, ignore_errors=True)
    return verdict, {"PASS": 0, "FAIL": 1}.get(verdict, 2)


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--binary", help="the SHIPPED jack binary under test")
    ap.add_argument("--turns", type=int, default=None, help="prompts (one run_with each)")
    ap.add_argument("--budget-kib", type=int, default=20480, help="release budget override, KiB")
    ap.add_argument(
        "--scenario",
        choices=["read", "write"],
        help="run one arm only (default: both — the verdict is the worst)",
    )
    ap.add_argument("--self-test", action="store_true", help="analyzer checks only, no binary")
    args = ap.parse_args()
    if args.self_test:
        return self_test()
    if not args.binary or not os.access(args.binary, os.X_OK):
        print(f"HARNESS-ERROR: --binary is missing or not executable: {args.binary!r}")
        return 3
    binary = os.path.abspath(args.binary)
    scenarios = [args.scenario] if args.scenario else ["read", "write"]
    verdicts = []
    for scenario in scenarios:
        turns = args.turns or (12 if scenario == "read" else WRITE_TURNS_DEFAULT)
        verdict, _ = drive(binary, turns, args.budget_kib, scenario)
        verdicts.append(verdict)
        if verdict == "ERROR":
            return 3
    overall = worst(verdicts)
    print(f"BOUND-ARMS: {' '.join(f'{s}={v}' for s, v in zip(scenarios, verdicts))} {overall}")
    return aggregate_exit(verdicts)


if __name__ == "__main__":
    sys.exit(main())
