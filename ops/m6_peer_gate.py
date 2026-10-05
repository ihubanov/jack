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

--self-test is CI-safe: it exercises the codec, registry parser and assertion engine against
positive AND negative samples and needs neither the reference, the gateway, nor jack.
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


def main() -> int:
    ap = argparse.ArgumentParser(description="M6 peer-parity gate (#82)")
    ap.add_argument("--self-test", action="store_true", help="CI-safe codec/assertion self-check")
    ap.add_argument("--no-build", action="store_true", help="do not build jack if JACK_BIN is absent")
    ap.add_argument("--keep", action="store_true", help="keep the scratch tree for inspection")
    args = ap.parse_args()

    if args.self_test:
        return run_self_test()
    try:
        return run_live(args)
    except GateFail as exc:
        print(f"FAIL: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
