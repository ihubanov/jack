#!/usr/bin/env python3
"""M6 peer-parity gate driver (issue #82).

Launches two REAL processes -- a current claude-local session and the Jack binary -- each with
its own config home and unix-domain inbox, and drives them to exchange peer messages over real
sockets. PASS is decided by artifacts the two child processes wrote, never by this runner talking
to an inbox itself.

Wire contract: docs/spec/peer/peering.md (#9) + docs/spec/peer/peer-message-frame.md (#83).
Design: docs/gates/m6-peer-gate.md.

Usage:
    python3 ops/m6_peer_gate.py [--keep] [--no-build] [--self-test]
    python3 ops/m6_peer_gate.py --two-jack [--transport-only] [--repeats N] [--keep] [--no-build]
    python3 ops/m6_peer_gate.py --negative-control

--self-test is CI-safe: it exercises the codec, registry parser and assertion engine against
positive AND negative samples and needs neither the reference, the gateway, nor jack.

--two-jack is the CI/Jetson gate (#431): TWO REAL jack held sessions, isolated config homes and
distinct socket dirs, over one loopback model stub. A sends a fresh nonce to B over B's real
unix socket; B's live session must journal the `<peer-message>` record; B sends a fresh nonce
back to A over A's real socket and A's live session must journal it. The model stub is a stand-in
for the MODEL only -- both peer endpoints and both sockets are real processes.

--transport-only skips the known RED arm that requires the receiver's live MODEL CONTEXT to carry
the inbound peer text (see the `DIAG` line and `docs/gates/m6-peer-gate.md`; the held session
journals inbound messages as a chain root that does not enter the turn chain, so a full run REDs
on that arm today). The CI row runs --transport-only and names the gap.

--negative-control proves the gate can go RED: the same exchange with the receiver absent must
fail the sender's `success:true` arm; this mode PASSES only when that red is observed.
"""

from __future__ import annotations

import argparse
import glob
import json
import os
import re
import secrets
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from pathlib import Path

# --------------------------------------------------------------------------------------
# Wire codec / parsing (the #83 contract; no invented frames)
# --------------------------------------------------------------------------------------

RECEIPT_DELIVERED = '{"type":"receipt","status":"delivered","reason":"default"}'


def encode_message_frame(sender: str, text: str, reply_to: str) -> bytes:
    """One newline-terminated message frame, byte-for-byte the #83 observed shape.

    Key order matters (type, from, text, replyTo, senderBypasses); it is the exact observed
    frame, so the codec doubles as the wire assertion.
    """
    obj = {
        "type": "message",
        "from": sender,
        "text": text,
        "replyTo": reply_to,
        "senderBypasses": True,
    }
    return (json.dumps(obj, separators=(",", ":")) + "\n").encode()


def parse_receipt(raw: str) -> dict | None:
    try:
        obj = json.loads(raw.strip())
    except json.JSONDecodeError:
        return None
    if isinstance(obj, dict) and obj.get("type") == "receipt":
        return obj
    return None


def compact(text: str) -> str:
    """Whitespace-insensitive view, so `"success": true` and `"success":true` both match."""
    return re.sub(r"\s+", "", text)


def record_blob(record: dict) -> str:
    """All human-readable text in a transcript record (message content + tool inputs/results)."""
    return json.dumps(record)


# --------------------------------------------------------------------------------------
# Transcript / registry helpers
# --------------------------------------------------------------------------------------


def transcript_files(home: Path, session_uuid: str) -> list[Path]:
    return [Path(p) for p in sorted(glob.glob(str(home / "projects" / "*" / f"{session_uuid}.jsonl")))]


def read_transcript(home: Path, session_uuid: str) -> tuple[str, Path | None]:
    files = transcript_files(home, session_uuid)
    if not files:
        return "", None
    return files[-1].read_text(errors="replace"), files[-1]


def records_of(raw: str) -> list[dict]:
    out = []
    for line in raw.splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            out.append(json.loads(line))
        except json.JSONDecodeError:
            continue
    return out


def registry_socket(home: Path, pid: int) -> Path | None:
    entry = home / "sessions" / f"{pid}.json"
    if not entry.is_file():
        return None
    try:
        obj = json.loads(entry.read_text())
    except json.JSONDecodeError:
        return None
    path = obj.get("messagingSocketPath")
    return Path(path) if path else None


def ping_socket(path: Path, timeout: float = 2.0) -> bool:
    if not path.exists():
        return False
    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
            s.settimeout(timeout)
            s.connect(str(path))
            s.sendall(b'{"type":"ping"}\n')
            data = s.recv(4096)
            return b'"pong"' in data
    except OSError:
        return False


# --------------------------------------------------------------------------------------
# Assertion engine (also used by --self-test, with negative samples)
# --------------------------------------------------------------------------------------


class GateFail(Exception):
    pass


def _tool_uses(rec: dict) -> list[tuple[str, dict]]:
    out: list[tuple[str, dict]] = []
    msg = rec.get("message")
    if isinstance(msg, dict) and isinstance(msg.get("content"), list):
        for block in msg["content"]:
            if isinstance(block, dict) and block.get("type") == "tool_use":
                out.append((block.get("name", ""), block.get("input") or {}))
    return out


def _tool_result_texts(rec: dict) -> list[str]:
    out: list[str] = []
    msg = rec.get("message")
    if isinstance(msg, dict) and isinstance(msg.get("content"), list):
        for block in msg["content"]:
            if isinstance(block, dict) and block.get("type") == "tool_result":
                content = block.get("content")
                if isinstance(content, list):
                    out += [b["text"] for b in content if isinstance(b, dict) and isinstance(b.get("text"), str)]
                elif isinstance(content, str):
                    out.append(content)
    tur = rec.get("tool_use_result")
    if isinstance(tur, dict):
        out.append(json.dumps(tur))
    return out


def assert_sendmessage(raw: str, to: str, needle: str, label: str) -> None:
    """The session's transcript records SendMessage to `to` with `needle`, accepted (success)."""
    if not raw:
        raise GateFail(f"{label}: transcript missing/empty")
    recs = records_of(raw)
    matched = any(
        name == "SendMessage"
        and compact(str(inp.get("to", ""))) == compact(to)
        and needle in json.dumps(inp)
        for rec in recs
        for name, inp in _tool_uses(rec)
    )
    if not matched:
        raise GateFail(f"{label}: no SendMessage tool_use to {to!r} carrying {needle!r}")
    acked = any(
        '"success":true' in compact(text)
        for rec in recs
        for text in _tool_result_texts(rec)
    )
    if not acked:
        raise GateFail(f"{label}: SendMessage result was not success:true (peer did not ack)")


def assert_peer_message(raw: str, needle: str, label: str) -> None:
    """The session's transcript journaled an inbound `<peer-message>` carrying `needle`."""
    if not raw:
        raise GateFail(f"{label}: transcript missing/empty")
    if "<peer-message" not in raw:
        raise GateFail(f"{label}: no <peer-message> record in transcript")
    if needle not in raw:
        raise GateFail(f"{label}: inbound peer message did not carry {needle!r}")


def parse_lock(path: Path) -> dict:
    return json.loads(path.read_text())


def check_reference_version(version_output: str, locked_sha: str) -> None:
    m = re.search(r"\+g([0-9a-f]{7,})", version_output)
    if not m or not locked_sha.startswith(m.group(1)):
        raise GateFail(
            f"reference revision mismatch: --version={version_output.strip()!r} "
            f"does not carry the reference.lock commit {locked_sha[:12]}"
        )


# --------------------------------------------------------------------------------------
# Held session
# --------------------------------------------------------------------------------------


class HeldSession:
    """A real `--print --input-format stream-json` process kept alive by the runner."""

    def __init__(self, name: str, argv: list[str], env: dict, cwd: Path, log: Path):
        self.name = name
        self.log = log
        self.stdout_lines: list[str] = []
        self._lock = threading.Lock()
        self._err = open(log, "wb")
        self.proc = subprocess.Popen(
            argv,
            cwd=str(cwd),
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=self._err,
        )
        self._reader = threading.Thread(target=self._read_loop, daemon=True)
        self._reader.start()

    def _read_loop(self) -> None:
        assert self.proc.stdout is not None
        for raw in self.proc.stdout:
            with self._lock:
                self.stdout_lines.append(raw.decode(errors="replace").rstrip("\n"))

    @property
    def pid(self) -> int:
        return self.proc.pid

    def result_count(self) -> int:
        with self._lock:
            return sum(1 for line in self.stdout_lines if '"type":"result"' in line or '"type": "result"' in line)

    def send_user(self, text: str) -> None:
        payload = json.dumps(
            {"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": text}]}},
            separators=(",", ":"),
        )
        assert self.proc.stdin is not None
        self.proc.stdin.write((payload + "\n").encode())
        self.proc.stdin.flush()

    def wait_turn(self, baseline: int, timeout: float) -> None:
        deadline = time.time() + timeout
        while time.time() < deadline:
            if self.result_count() > baseline:
                time.sleep(2.0)  # let fsync'd transcript records land
                return
            if self.proc.poll() is not None:
                raise GateFail(f"{self.name}: session exited early (see {self.log})")
            time.sleep(0.3)
        raise GateFail(f"{self.name}: no result event within {timeout:.0f}s (see {self.log})")

    def drive(self, prompt: str, check, label: str, to: str | None, needle: str, timeout: float) -> None:
        """Send `prompt`, wait for a turn, and require `check(transcript)`; re-prompt up to 3x."""
        for attempt in range(1, 4):
            baseline = self.result_count()
            self.send_user(prompt)
            self.wait_turn(baseline, timeout)
            raw, _ = check()
            try:
                if to is not None:
                    assert_sendmessage(raw, to, needle, label)
                else:
                    assert_peer_message(raw, needle, label)
                return
            except GateFail as exc:
                if attempt == 3:
                    raise
                print(f"    retry {attempt}: {exc}")

    def stop(self) -> None:
        if self.proc.poll() is None:
            self.proc.send_signal(signal.SIGTERM)
            try:
                self.proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=5)
        self._err.close()


# --------------------------------------------------------------------------------------
# Self-test (CI: must execute and pass with no reference/jack/gateway)
# --------------------------------------------------------------------------------------


def run_self_test() -> int:
    ok = True

    def check(cond: bool, msg: str) -> None:
        nonlocal ok
        print(("  PASS " if cond else "  FAIL ") + msg)
        ok = ok and cond

    # 1. codec matches the exact #83 observed frame.
    expected = (
        b'{"type":"message","from":"peerC-yj","text":"HELLO-FROM-A-PROBE",'
        b'"replyTo":"uds:/tmp/claude-local-1000/1129353.sock","senderBypasses":true}\n'
    )
    check(encode_message_frame("peerC-yj", "HELLO-FROM-A-PROBE",
                               "uds:/tmp/claude-local-1000/1129353.sock") == expected,
          "message frame is byte-identical to the #83 capture")
    check(parse_receipt(RECEIPT_DELIVERED) == {"type": "receipt", "status": "delivered", "reason": "default"},
          "delivered receipt parses")
    check(parse_receipt('{"type":"ping"}') is None, "non-receipt is rejected")

    # 2. assertion engine: positive then NEGATIVE (a mutated nonce must fail).
    sample = (
        '{"type":"assistant","message":{"role":"assistant","content":['
        '{"type":"tool_use","name":"SendMessage","input":{"to":"uds:/tmp/x.sock","message":"NONCE-abc123"}}]}}\n'
        '{"type":"user","message":{"role":"user","content":[{"type":"tool_result",'
        '"content":[{"type":"text","text":"{\\"success\\":true,…}"}]}]}}\n'
        '{"type":"user","message":{"role":"user","content":'
        '"<peer-message from=\\"peer\\">\\nNONCE-abc123\\n</peer-message>"}}\n'
    )
    assert_sendmessage(sample, "uds:/tmp/x.sock", "NONCE-abc123", "selftest")
    assert_peer_message(sample, "NONCE-abc123", "selftest")
    check(True, "positive transcript sample passes")
    try:
        assert_peer_message(sample, "NONCE-zzz999", "selftest-negative")
        check(False, "negative sample (mutated nonce) was wrongly accepted")
    except GateFail:
        check(True, "negative sample (mutated nonce) is rejected")

    # 3. registry parser.
    with tempfile.TemporaryDirectory() as td:
        home = Path(td)
        (home / "sessions").mkdir()
        (home / "sessions" / "4242.json").write_text(
            json.dumps({"pid": 4242, "messagingSocketPath": "/tmp/x/4242.sock"})
        )
        check(registry_socket(home, 4242) == Path("/tmp/x/4242.sock"),
              "registry messagingSocketPath is parsed")
        check(registry_socket(home, 1) is None, "absent registry entry is None")

    # 4. version pinning: match accepted, drift rejected.
    try:
        check_reference_version("1.0.0-local+g77c04285d.20261004", "77c04285d2e48c3cc1f7aa08d6bd65918097e9d8")
        check(True, "pinned reference version accepted")
    except GateFail:
        check(False, "pinned reference version wrongly rejected")
    try:
        check_reference_version("1.0.0-local+gdeadbeef.20261004", "77c04285d2e48c3cc1f7aa08d6bd65918097e9d8")
        check(False, "drifted reference version wrongly accepted")
    except GateFail:
        check(True, "drifted reference version is rejected")

    # 5. two-Jack directive + per-model request attribution (#431).
    m = SEND_DIRECTIVE_RE.search("M6SEND to=uds:/tmp/x.sock nonce=M6A-abc123")
    check(m is not None and m.group(1) == "uds:/tmp/x.sock" and m.group(2) == "M6A-abc123",
          "send directive extracts to/nonce")
    check(SEND_DIRECTIVE_RE.search("no directive here") is None,
          "a prompt without the directive is not a send")
    with tempfile.TemporaryDirectory() as td:
        log = Path(td) / "requests.jsonl"
        log.write_text(
            json.dumps({"model": MODEL_A, "body": "nonce-A-123"}) + "\n"
            + json.dumps({"model": MODEL_B, "body": "reply-B-456"}) + "\n"
        )
        check(stub_requests_containing(log, MODEL_B, "reply-B-456"),
              "stub log attributes a request to its own model")
        check(not stub_requests_containing(log, MODEL_B, "nonce-A-123"),
              "stub log does not attribute A's request to B (negative)")

    print("SELF-TEST " + ("PASS" if ok else "FAIL"))
    return 0 if ok else 1


# --------------------------------------------------------------------------------------
# Live gate
# --------------------------------------------------------------------------------------


def repo_root() -> Path:
    return Path(__file__).resolve().parents[1]


def resolve_reference_tree(lock: dict) -> Path:
    env = os.environ.get("JACK_REFERENCE_TREE")
    if env:
        return Path(env)
    default = repo_root().parent / "claude-local"
    if default.is_dir():
        return default
    stated = lock.get("reference_repo", "")
    if not stated or stated.startswith("<") or not Path(stated).is_dir():
        raise SystemExit(
            "m6_peer_gate: reference tree not found — set JACK_REFERENCE_TREE, or place the "
            "reference at ../claude-local (reference.lock's path was redacted for publication).")
    return Path(stated)


def build_jack(cargo: str) -> Path:
    subprocess.run(cargo.split() + ["build", "-q", "-p", "jack-cli", "--features", "live-transport"],
                   cwd=str(repo_root()), check=True)
    return repo_root() / "target" / "debug" / "jack"


def wait_socket(home: Path, pid: int, timeout: float) -> Path:
    deadline = time.time() + timeout
    while time.time() < deadline:
        path = registry_socket(home, pid)
        if path and path.exists() and ping_socket(path):
            return path
        time.sleep(0.3)
    raise GateFail(f"inbox for pid {pid} did not bind+answer ping (home={home})")


def run_live(args: argparse.Namespace) -> int:
    lock = parse_lock(repo_root() / "reference.lock")
    locked_sha = lock["commit"]
    ref_tree = resolve_reference_tree(lock)
    cli = ref_tree / "dist" / "cli.mjs"
    if not cli.is_file():
        raise GateFail(f"reference entrypoint not found: {cli}")

    # Preflight 1: the oracle we are about to execute is the pinned one.
    ver = subprocess.run(["node", str(cli), "--version"], capture_output=True, text=True).stdout
    check_reference_version(ver, locked_sha)
    print(f"preflight: reference {ver.strip()}")

    # Preflight 2: the Jack binary (build if needed).
    jack = Path(os.environ.get("JACK_BIN", str(repo_root() / "target" / "debug" / "jack")))
    if args.no_build and not jack.is_file():
        raise GateFail(f"JACK_BIN {jack} missing and --no-build given")
    if not jack.is_file():
        jack = build_jack(os.environ.get("CARGO", "cargo +1.96.1"))
    help_out = subprocess.run([str(jack), "--help"], capture_output=True, text=True).stdout
    if "--input-format" not in help_out or "--print" not in help_out:
        raise GateFail(
            "jack binary lacks the held-session surface (--print / --input-format); the peer gate "
            "needs jack-peer #85 + the long-lived session path -- design §2 gate contract C1"
        )
    print(f"preflight: jack {jack}")

    scratch = Path(tempfile.mkdtemp(prefix="m6-peer-gate-"))
    work = scratch / "work"
    ref_home = scratch / "ref-home"
    jack_home = scratch / "jack-home"
    for d in (work, ref_home, jack_home):
        d.mkdir(parents=True)
    print(f"scratch: {scratch}")

    ref_uuid = "aaaaaaaa-aaaa-4aaa-8aaa-" + secrets.token_hex(6)
    jack_uuid = "bbbbbbbb-bbbb-4bbb-8bbb-" + secrets.token_hex(6)
    nonce_a = "M6REF-" + secrets.token_hex(6)
    nonce_b = "M6JACK-" + secrets.token_hex(6)
    timeout = float(os.environ.get("M6_PEER_TIMEOUT", "150"))

    base_env = dict(os.environ)
    ref_env = dict(base_env, CLAUDE_CONFIG_DIR=str(ref_home))
    jack_env = dict(base_env, JACK_CONFIG_DIR=str(jack_home), CLAUDE_CONFIG_DIR=str(jack_home))

    ref = HeldSession(
        "reference",
        ["node", str(cli), "--print", "--input-format", "stream-json", "--output-format",
         "stream-json", "--verbose", "--session-id", ref_uuid, "--permission-mode", "bypassPermissions"],
        ref_env, work, scratch / "ref.stderr.log",
    )
    jck = HeldSession(
        "jack",
        [str(jack), "--print", "--input-format", "stream-json", "--output-format", "stream-json",
         "--verbose", "--session-id", jack_uuid, "--permission-mode", "bypassPermissions"],
        jack_env, work, scratch / "jack.stderr.log",
    )

    try:
        s_ref = wait_socket(ref_home, ref.pid, 40)
        s_jack = wait_socket(jack_home, jck.pid, 40)
        print(f"inboxes: ref={s_ref} jack={s_jack}")

        def ref_tx():
            return read_transcript(ref_home, ref_uuid)

        def jack_tx():
            return read_transcript(jack_home, jack_uuid)

        # Step A -- real claude-local sends nonce_a to Jack.
        print("step A: claude-local -> jack")
        ref.drive(
            f'Use the SendMessage tool with to="uds:{s_jack}" and message "{nonce_a}". '
            f"Call the tool exactly once, then reply DONE.",
            ref_tx, "A1(ref transcript)", f"uds:{s_jack}", nonce_a, timeout,
        )
        assert_peer_message(jack_tx()[0], nonce_a, "A2(jack transcript)")

        # Step B -- real Jack sends nonce_b to the reference.
        print("step B: jack -> claude-local")
        jck.drive(
            f'Use the SendMessage tool with to="uds:{s_ref}" and message "{nonce_b}". '
            f"Call the tool exactly once, then reply DONE.",
            jack_tx, "B1(jack transcript)", f"uds:{s_ref}", nonce_b, timeout,
        )
        assert_peer_message(ref_tx()[0], nonce_b, "B2(ref transcript)")

        # Step C -- the reference echoes nonce_b back to Jack (round-trip proof).
        print("step C: claude-local echoes the received text back to jack")
        ref.drive(
            f'You received a peer message. Reply to the sender with SendMessage to "uds:{s_jack}" '
            f"and message containing the exact text you received, then reply DONE.",
            ref_tx, "C1(ref transcript)", f"uds:{s_jack}", nonce_b, timeout,
        )
        assert_peer_message(jack_tx()[0], nonce_b, "C2(jack transcript echo)")

    finally:
        ref.stop()
        jck.stop()
        # teardown: bound sockets must be gone.
        leftover = [p for p in (registry_socket(ref_home, ref.pid), registry_socket(jack_home, jck.pid))
                    if p and p.exists()]
        if leftover:
            raise GateFail(f"teardown: socket(s) still present after exit: {leftover}")
        if not args.keep:
            shutil.rmtree(scratch, ignore_errors=True)
        else:
            print(f"kept: {scratch}")

    print("M6 PEER GATE: PASS")
    return 0


# --------------------------------------------------------------------------------------
# Two-Jack gate (#431 Tier 1 gap 4) -- both peers are real jack held sessions.
# --------------------------------------------------------------------------------------

SEND_DIRECTIVE_RE = re.compile(r"M6SEND to=(\S+) nonce=(\S+)")

# The loopback model stand-in. It is the MODEL only: the two peer endpoints, their sockets and
# every message frame between them are real. The stub asks for `SendMessage` when the newest
# user turn carries `M6SEND to=… nonce=…`; after the tool result it answers text. It logs every
# request with its model name so the two sessions' model contexts can be told apart.
MODEL_STUB_SRC = r'''
import json, re, sys, threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

port_file, log_file = sys.argv[1], sys.argv[2]
lock = threading.Lock()
DIRECTIVE = re.compile(r"M6SEND to=(\S+) nonce=(\S+)")

def sse(events):
    return "".join("event: %s\ndata: %s\n\n" % (name, json.dumps(data)) for name, data in events)

def tool_turn(to, nonce):
    return sse([
        ("message_start", {"type": "message_start", "message": {"id": "msg-m6", "type": "message",
            "role": "assistant", "content": [], "model": "m6-peer", "stop_reason": None,
            "stop_sequence": None, "usage": {"input_tokens": 1, "output_tokens": 0}}}),
        ("content_block_start", {"type": "content_block_start", "index": 0,
            "content_block": {"type": "tool_use", "id": "toolu_m6", "name": "SendMessage", "input": {}}}),
        ("content_block_delta", {"type": "content_block_delta", "index": 0,
            "delta": {"type": "input_json_delta",
                      "partial_json": json.dumps({"to": to, "message": nonce})}}),
        ("content_block_stop", {"type": "content_block_stop", "index": 0}),
        ("message_delta", {"type": "message_delta", "delta": {"stop_reason": "tool_use"},
            "usage": {"input_tokens": 1, "output_tokens": 1}}),
        ("message_stop", {"type": "message_stop"}),
    ])

def text_turn(text):
    return sse([
        ("message_start", {"type": "message_start", "message": {"id": "msg-m6t", "type": "message",
            "role": "assistant", "content": [], "model": "m6-peer", "stop_reason": None,
            "stop_sequence": None, "usage": {"input_tokens": 1, "output_tokens": 0}}}),
        ("content_block_start", {"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}}),
        ("content_block_delta", {"type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": text}}),
        ("content_block_stop", {"type": "content_block_stop", "index": 0}),
        ("message_delta", {"type": "message_delta", "delta": {"stop_reason": "end_turn"},
            "usage": {"input_tokens": 1, "output_tokens": 1}}),
        ("message_stop", {"type": "message_stop"}),
    ])

def last_user_text(messages):
    for msg in reversed(messages):
        if msg.get("role") != "user":
            continue
        content = msg.get("content")
        if isinstance(content, str):
            return content
        if isinstance(content, list):
            parts = [b.get("text", "") for b in content
                     if isinstance(b, dict) and b.get("type") == "text"]
            if parts:
                return "\n".join(parts)
    return ""

def last_is_tool_result(messages):
    if not messages:
        return False
    content = messages[-1].get("content")
    return isinstance(content, list) and any(
        isinstance(b, dict) and b.get("type") == "tool_result" for b in content)

class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *_a):
        pass
    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
        try:
            req = json.loads(body or b"{}")
        except ValueError:
            req = {}
        with lock:
            with open(log_file, "a", encoding="utf-8") as fh:
                fh.write(json.dumps({"path": self.path, "model": req.get("model"),
                                     "body": body.decode("utf-8", "replace")}) + "\n")
        messages = req.get("messages") or []
        payload = None
        if not last_is_tool_result(messages):
            match = DIRECTIVE.search(last_user_text(messages))
            if match:
                payload = tool_turn(match.group(1), match.group(2))
        if payload is None:
            payload = text_turn("m6 peer gate turn complete")
        raw = payload.encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(raw)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(raw)
        self.wfile.flush()

server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
server.daemon_threads = True
with open(port_file, "w", encoding="utf-8") as fh:
    fh.write(str(server.server_address[1]))
server.serve_forever()
'''

MODEL_A = "m6-peer-a"
MODEL_B = "m6-peer-b"


def start_model_stub(scratch: Path) -> tuple[str, Path, subprocess.Popen]:
    """Start the loopback model stand-in and return (base_url, request_log, process)."""
    stub = scratch / "model_stub.py"
    stub.write_text(MODEL_STUB_SRC)
    port_file = scratch / "model.port"
    log_file = scratch / "model-requests.jsonl"
    log_file.write_text("")
    proc = subprocess.Popen(
        [sys.executable, str(stub), str(port_file), str(log_file)],
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    deadline = time.time() + 20
    while time.time() < deadline:
        if port_file.is_file() and port_file.read_text().strip():
            return f"http://127.0.0.1:{port_file.read_text().strip()}", log_file, proc
        if proc.poll() is not None:
            raise GateFail("model stub exited before publishing its port")
        time.sleep(0.05)
    proc.kill()
    raise GateFail("model stub did not publish a port within 20s")


def session_env(home: Path, tmpdir: Path, model: str, stub_url: str) -> dict:
    return {
        "HOME": str(home),
        "JACK_CONFIG_DIR": str(home),
        "TMPDIR": str(tmpdir),
        "PATH": os.environ.get("PATH", "/usr/local/bin:/usr/bin:/bin"),
        "JACK_BASE_URL": stub_url,
        "JACK_MODEL": model,
        "JACK_API_KEY": "m6-peer-gate",
        # The turn-end judge gate needs a judge this loopback sandbox does not stand up; the
        # peer transport under test is not the judge (#445's explicit off switch).
        "JACK_VERIFY_GATE": "0",
        "NO_PROXY": "127.0.0.1,localhost",
        "no_proxy": "127.0.0.1,localhost",
        "LANG": os.environ.get("LANG", "C.UTF-8"),
    }


def record_trust(jack: Path, work: Path, env: dict) -> None:
    """Record workspace trust for this session's own config home (#188)."""
    proc = subprocess.run([str(jack), "--trust-workspace"], cwd=str(work), env=env,
                          capture_output=True, text=True, timeout=30)
    if proc.returncode != 0:
        raise GateFail(f"could not record workspace trust for {work}: {proc.stderr.strip()}")


def launch_held(name: str, jack: Path, home: Path, work: Path, sock: Path,
                env: dict, log: Path) -> tuple[HeldSession, str]:
    sock.parent.mkdir(parents=True, exist_ok=True)
    session_id = str(uuid.uuid4())
    argv = [
        str(jack), "--print", "--input-format", "stream-json", "--output-format", "stream-json",
        "--verbose", "--session-id", session_id, "--permission-mode", "bypassPermissions",
        "--messaging-socket-path", str(sock),
    ]
    return HeldSession(name, argv, env, work, log), session_id


def wait_peer_socket(home: Path, pid: int, expected: Path, timeout: float) -> Path:
    deadline = time.time() + timeout
    last = ""
    while time.time() < deadline:
        path = registry_socket(home, pid)
        if path == expected and expected.exists() and ping_socket(expected):
            mode = expected.stat().st_mode & 0o777
            if mode != 0o600:
                raise GateFail(f"inbox {expected} is mode {oct(mode)}, not 0600")
            return path
        last = f"registry={path} exists={expected.exists()}"
        time.sleep(0.2)
    raise GateFail(f"inbox for pid {pid} did not bind+answer ping at {expected} "
                   f"(home={home}; last: {last})")


def read_session(home: Path, session_id: str) -> str:
    files = transcript_files(home, session_id)
    return "\n".join(p.read_text(errors="replace") for p in files)


def wait_peer_record(home: Path, session_id: str, needle: str, timeout: float) -> str:
    deadline = time.time() + timeout
    raw = ""
    while time.time() < deadline:
        raw = read_session(home, session_id)
        if "<peer-message" in raw and needle in raw:
            return raw
        time.sleep(0.1)
    return raw


def stub_requests_containing(log: Path, model: str, needle: str) -> bool:
    try:
        lines = log.read_text(errors="replace").splitlines()
    except OSError:
        return False
    for line in lines:
        try:
            record = json.loads(line)
        except json.JSONDecodeError:
            continue
        if record.get("model") == model and needle in record.get("body", ""):
            return True
    return False


def resolve_two_jack_binary(args: argparse.Namespace) -> Path:
    jack = Path(os.environ.get("JACK_BIN", str(repo_root() / "target" / "debug" / "jack")))
    if args.no_build and not jack.is_file():
        raise GateFail(f"JACK_BIN {jack} missing and --no-build given")
    if not jack.is_file():
        jack = build_jack(os.environ.get("CARGO", "cargo +1.96.1"))
    help_out = subprocess.run([str(jack), "--help"], capture_output=True, text=True).stdout
    if "--input-format" not in help_out or "--print" not in help_out:
        raise GateFail(
            "jack binary lacks the held-session surface (--print / --input-format); the two-Jack "
            "peer gate needs the held-session path (jack-cli `live-transport`)"
        )
    return jack


def one_two_jack_run(jack: Path, args: argparse.Namespace) -> None:
    scratch = Path(tempfile.mkdtemp(prefix="m6-peer-gate-twojack-"))
    work_a, work_b = scratch / "work-a", scratch / "work-b"
    home_a, home_b = scratch / "home-a", scratch / "home-b"
    sock_a, sock_b = scratch / "sock-a" / "messaging.sock", scratch / "sock-b" / "messaging.sock"
    tmp_a, tmp_b = scratch / "tmp-a", scratch / "tmp-b"
    for d in (work_a, work_b, home_a, home_b, tmp_a, tmp_b):
        d.mkdir(parents=True, exist_ok=True)
    print(f"scratch: {scratch}")
    timeout = float(os.environ.get("M6_PEER_TIMEOUT", "60"))

    stub_url, stub_log, stub_proc = start_model_stub(scratch)
    print(f"model stub: {stub_url}")
    env_a = session_env(home_a, tmp_a, MODEL_A, stub_url)
    env_b = session_env(home_b, tmp_b, MODEL_B, stub_url)
    record_trust(jack, work_a, env_a)
    record_trust(jack, work_b, env_b)

    a, sid_a = launch_held("A", jack, home_a, work_a, sock_a, env_a, scratch / "a.stderr.log")
    b, sid_b = launch_held("B", jack, home_b, work_b, sock_b, env_b, scratch / "b.stderr.log")
    try:
        path_a = wait_peer_socket(home_a, a.pid, sock_a, 40)
        path_b = wait_peer_socket(home_b, b.pid, sock_b, 40)
        print(f"inboxes: A(pid {a.pid})={path_a}  B(pid {b.pid})={path_b}")

        # Step A -- real session A sends a fresh nonce to real session B over B's real socket.
        nonce_a = "M6A-" + secrets.token_hex(6)
        print(f"step A: jack A -> jack B ({nonce_a})")
        base = a.result_count()
        a.send_user(f"M6SEND to=uds:{path_b} nonce={nonce_a}")
        a.wait_turn(base, timeout)
        raw_a = read_session(home_a, sid_a)
        assert_sendmessage(raw_a, f"uds:{path_b}", nonce_a, "A1(A transcript: send)")
        raw_b = wait_peer_record(home_b, sid_b, nonce_a, 10)
        assert_peer_message(raw_b, nonce_a, "A2(B transcript: inbound record)")
        if f"uds:{path_a}" not in raw_b:
            raise GateFail("A2(B transcript): inbound record does not name A's replyTo socket")
        print("step A: PASS (send acked; B's live session journaled the peer record)")

        # Step B -- real session B replies to real session A over A's real socket.
        nonce_b = "M6B-" + secrets.token_hex(6)
        print(f"step B: jack B -> jack A ({nonce_b})")
        base = b.result_count()
        b.send_user(f"M6SEND to=uds:{path_a} nonce={nonce_b}")
        b.wait_turn(base, timeout)
        raw_b_send = read_session(home_b, sid_b)
        assert_sendmessage(raw_b_send, f"uds:{path_a}", nonce_b, "B1(B transcript: reply send)")
        raw_a2 = wait_peer_record(home_a, sid_a, nonce_b, 10)
        assert_peer_message(raw_a2, nonce_b, "B2(A transcript: reply received)")
        print("step B: PASS (reply acked; A's live session journaled the reply)")

        # Diagnostic: does the RECEIVER's live MODEL CONTEXT carry the inbound peer text?
        # The held session journals an inbound message as a chain root; that record is not in the
        # in-memory turn chain (crates/jack-core/src/session.rs, `peer_writer`), so today it is
        # absent. Named as a gap; `--transport-only` records it without failing the transport gate.
        if stub_requests_containing(stub_log, MODEL_B, nonce_a):
            print("DIAG: receiver turn context carried the inbound peer text: PRESENT")
        elif args.transport_only:
            print("DIAG: receiver turn context carried the inbound peer text: ABSENT "
                  "(known gap: inbound peer records are journaled as chain roots and do not "
                  "enter the live turn chain)")
        else:
            raise GateFail(
                "turn-context: B's live model request never carried the inbound nonce; the held "
                "session journals inbound peer messages as a chain root that does not enter the "
                "turn chain (use --transport-only to gate the transport without this arm)")

        print("M6 PEER GATE (two jack): PASS")
    finally:
        a.stop()
        b.stop()
        stub_proc.terminate()
        try:
            stub_proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            stub_proc.kill()
        deadline = time.time() + 10
        while time.time() < deadline and (sock_a.exists() or sock_b.exists()):
            time.sleep(0.1)
        leftover = [str(p) for p in (sock_a, sock_b) if p.exists()]
        leftover += [str(p) for p, h, pid in ((sock_a, home_a, a.pid), (sock_b, home_b, b.pid))
                     if (registry_socket(h, pid) is not None)]
        if leftover:
            raise GateFail(f"teardown: socket/registry leftovers after exit: {leftover}")
        if args.keep:
            print(f"kept: {scratch}")
        else:
            shutil.rmtree(scratch, ignore_errors=True)


def run_two_jack(args: argparse.Namespace) -> int:
    jack = resolve_two_jack_binary(args)
    print(f"preflight: jack {jack}")
    try:
        for i in range(1, max(1, args.repeats) + 1):
            print(f"repeat {i}/{max(1, args.repeats)}")
            one_two_jack_run(jack, args)
    except GateFail as exc:
        print(f"FAIL: {exc}", file=sys.stderr)
        return 1
    print(f"M6 PEER GATE (two jack): PASS ({max(1, args.repeats)} repeat(s))")
    return 0


def run_negative_control(args: argparse.Namespace) -> int:
    """The same sender against an ABSENT receiver must RED the `success:true` arm."""
    jack = resolve_two_jack_binary(args)
    scratch = Path(tempfile.mkdtemp(prefix="m6-peer-gate-negative-"))
    work, home, tmp = scratch / "work", scratch / "home", scratch / "tmp"
    absent = scratch / "absent" / "messaging.sock"
    for d in (work, home, tmp):
        d.mkdir(parents=True, exist_ok=True)
    stub_url, _stub_log, stub_proc = start_model_stub(scratch)
    env = session_env(home, tmp, MODEL_A, stub_url)
    record_trust(jack, work, env)
    a, sid_a = launch_held("neg", jack, home, work, scratch / "live" / "messaging.sock",
                           env, scratch / "neg.stderr.log")
    try:
        wait_peer_socket(home, a.pid, scratch / "live" / "messaging.sock", 40)
        nonce = "M6NEG-" + secrets.token_hex(6)
        base = a.result_count()
        a.send_user(f"M6SEND to=uds:{absent} nonce={nonce}")
        a.wait_turn(base, float(os.environ.get("M6_PEER_TIMEOUT", "60")))
        raw = read_session(home, sid_a)
        try:
            assert_sendmessage(raw, f"uds:{absent}", nonce, "NEG")
        except GateFail as exc:
            print(f"NEGATIVE CONTROL: the gate went RED as required -> {exc}")
            print("NEGATIVE CONTROL: PASS")
            return 0
        print("NEGATIVE CONTROL: FAIL — the sender reported success to an absent socket",
              file=sys.stderr)
        return 1
    finally:
        a.stop()
        stub_proc.terminate()
        try:
            stub_proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            stub_proc.kill()
        if args.keep:
            print(f"kept: {scratch}")
        else:
            shutil.rmtree(scratch, ignore_errors=True)


def main() -> int:
    ap = argparse.ArgumentParser(description="M6 peer-parity gate (#82)")
    ap.add_argument("--self-test", action="store_true", help="CI-safe codec/assertion self-check")
    ap.add_argument("--no-build", action="store_true", help="do not build jack if JACK_BIN is absent")
    ap.add_argument("--keep", action="store_true", help="keep the scratch tree for inspection")
    ap.add_argument("--two-jack", action="store_true",
                    help="the #431 gate: two real jack held sessions exchanging peer messages")
    ap.add_argument("--transport-only", action="store_true",
                    help="two-jack: do not fail on the known-absent turn-context arm")
    ap.add_argument("--repeats", type=int, default=1, help="two-jack: run the exchange N times")
    ap.add_argument("--negative-control", action="store_true",
                    help="prove the gate goes RED when the receiver is absent")
    args = ap.parse_args()

    if args.self_test:
        return run_self_test()
    if args.negative_control:
        return run_negative_control(args)
    if args.two_jack:
        return run_two_jack(args)
    try:
        return run_live(args)
    except GateFail as exc:
        print(f"FAIL: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
