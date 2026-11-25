#!/usr/bin/env python3
"""CPU cost of an interactive lane TUI, measured through a real PTY (#692).

The complaint this measures is that an idle-looking lane burns a core. A `top` snapshot
cannot separate "waits on the model" from "renders a spinner", so this harness gives each
state a **CPU-seconds-per-minute** figure taken from the process's own accounting
(`/proc/<pid>/stat` utime+stime), over a fixed window, repeated.

Because the window is exactly one minute by default, ``cpu_seconds`` and "% of one core"
are the same number, which is how the issue's acceptance bar is phrased
(3 % waiting, 3 % background agent, ~15 % streaming).

Four states, each driven through a real pseudo-terminal against a scripted loopback gateway:

  idle        composer, nothing in flight, no request ever made
  waiting     a turn was submitted and the gateway holds the reply open
  background  a `run_in_background` child is alive while the lead composer is idle, and the
              child is BUSY: it streams deltas for the whole window, so the idle lead keeps
              receiving child events (the issue's own phrasing: "showing a running background
              agent"). A held, silent child measures nothing about the render loop.
  tool        a foreground tool call is running for the whole window — the only state that
              emits no events by nature, so the turn loop's 100 ms tick is what keeps the
              elapsed column live. This is the "elapsed-time counter" suspect.
  streaming   a long reply is arriving as SSE deltas at a fixed rate

The terminal side is measured too, because CPU alone cannot say *why*: every byte read off
the pty master is counted, and so is every full-screen clear (`ESC[2J`, which is what
`Terminal::clear` emits). A state that paints the same frame again shows up as bytes and
clears with no content change — pure waste a CPU figure alone would not name.

Usage:
  tui_cpu_harness.py --binary target/release/jack [--state idle ...] [--reps 2]
                     [--seconds 60] [--json out.json]

Nothing is written outside ``--workdir`` (default: a fresh temp dir under $TMPDIR).
"""

import argparse
import json
import os
import pty
import select
import shutil
import signal
import socket
import struct
import sys
import tempfile
import termios
import fcntl
import threading
import time

COLS, ROWS = 120, 40
CLEAR_SEQ = b"\x1b[2J"

# The composer prompt is the first thing the frame draws that means "ready for input".
PROMPT_BYTES = "\u276f".encode()

# A per-turn marker so a warm-up answer can be waited for on the screen rather than guessed at.
WARM_MARK = "warm%d-marker"

# Proof that the foreground tool row is on screen, carried in the Bash *command* because that is
# the field `tool_render::call_args` draws for `ToolKind::Bash` (see `_tool_hang_turn`).
TOOL_HOLD_MARK = "hold-the-call-open"

STATES = ("idle", "waiting", "background", "tool", "streaming")


# ----------------------------------------------------------------------------- the gateway
def _sse(event_type, obj):
    return ("event: %s\ndata: %s\n\n" % (event_type, json.dumps(obj))).encode()


def _text_turn(text):
    """One assistant text block, whole, ending in `end_turn` — the pty gate's shape."""
    return b"".join(
        [
            _sse("message_start", {"type": "message_start", "message": {
                "id": "t", "type": "message", "role": "assistant", "content": [],
                "model": "m", "stop_reason": None, "stop_sequence": None,
                "usage": {"input_tokens": 1, "output_tokens": 0}}}),
            _sse("content_block_start", {"type": "content_block_start",
                                         "content_block": {"type": "text", "text": ""}, "index": 0}),
            _sse("content_block_delta", {"type": "content_block_delta",
                                         "delta": {"type": "text_delta", "text": text}, "index": 0}),
            _sse("content_block_stop", {"type": "content_block_stop", "index": 0}),
            _sse("message_delta", {"type": "message_delta",
                                   "delta": {"stop_reason": "end_turn"},
                                   "usage": {"input_tokens": 1, "output_tokens": 1}}),
            _sse("message_stop", {"type": "message_stop"}),
        ]
    )


def _agent_dispatch_turn(child_model):
    """The lead's first turn: one `Agent` tool call with `run_in_background: true`."""
    spec = json.dumps({
        "description": "background probe",
        "prompt": "Watch the parser and report back.",
        "run_in_background": True,
        "model": child_model,
    })
    return b"".join(
        [
            _sse("message_start", {"type": "message_start", "message": {
                "id": "t", "type": "message", "role": "assistant", "content": [],
                "model": "m", "stop_reason": None, "stop_sequence": None,
                "usage": {"input_tokens": 1, "output_tokens": 0}}}),
            _sse("content_block_start", {"type": "content_block_start",
                                         "content_block": {"type": "tool_use", "id": "agent-a",
                                                           "name": "Agent", "input": {}},
                                         "index": 0}),
            _sse("content_block_delta", {"type": "content_block_delta",
                                         "delta": {"type": "input_json_delta",
                                                   "partial_json": spec}, "index": 0}),
            _sse("content_block_stop", {"type": "content_block_stop", "index": 0}),
            _sse("message_delta", {"type": "message_delta",
                                   "delta": {"stop_reason": "tool_use"},
                                   "usage": {"input_tokens": 1, "output_tokens": 1}}),
            _sse("message_stop", {"type": "message_stop"}),
        ]
    )


def _tool_hang_turn():
    """The lead's turn: one long-running foreground tool call, and no reply after it.

    A foreground command emits NOTHING between `ToolCallStarted` and `ToolCallFinished`, so
    this is the state the turn loop's 100 ms ticker exists for (#437) — the elapsed column
    and the spinner are repainted from the wall clock with no event behind them. It is the
    "elapsed-time counter" suspect, isolated from every other source of frames.

    The wait marker rides in `command`, not `description`: `tool_render::call_args` shapes a
    `ToolKind::Bash` row from its command (`get_str(input, "command")`), so a description is
    never drawn for Bash — only `Task` reads it. Waiting on a description here could never
    match, which is why the `tool` state used to time out without a number.
    """
    spec = json.dumps({
        "command": "sleep 600  # " + TOOL_HOLD_MARK,
        "description": "hold the call open",
    })
    return b"".join(
        [
            _sse("message_start", {"type": "message_start", "message": {
                "id": "t", "type": "message", "role": "assistant", "content": [],
                "model": "m", "stop_reason": None, "stop_sequence": None,
                "usage": {"input_tokens": 1, "output_tokens": 0}}}),
            _sse("content_block_start", {"type": "content_block_start",
                                         "content_block": {"type": "tool_use", "id": "tool-a",
                                                           "name": "Bash", "input": {}},
                                         "index": 0}),
            _sse("content_block_delta", {"type": "content_block_delta",
                                         "delta": {"type": "input_json_delta",
                                                   "partial_json": spec}, "index": 0}),
            _sse("content_block_stop", {"type": "content_block_stop", "index": 0}),
            _sse("message_delta", {"type": "message_delta",
                                   "delta": {"stop_reason": "tool_use"},
                                   "usage": {"input_tokens": 1, "output_tokens": 1}}),
            _sse("message_stop", {"type": "message_stop"}),
        ]
    )


SSE_HEAD = (
    b"HTTP/1.1 200 OK\r\n"
    b"Content-Type: text/event-stream\r\n"
    b"Cache-Control: no-cache\r\n"
    b"Connection: close\r\n\r\n"
)
JSON_HEAD = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n"


class Gateway:
    """A scripted, loopback-only model gateway for one measurement run.

    It answers only what the state under test needs and holds everything else open, so the
    fixture never becomes the thing being measured. A held connection is a real socket that
    stays open for the whole window — the client sees a model that has not answered yet.
    """

    def __init__(self, state, child_model="stub-child-692", deltas_per_sec=50,
                 child_deltas_per_sec=2, warm_turns=0):
        self.state = state
        self.child_model = child_model
        self.deltas_per_sec = deltas_per_sec
        self.child_deltas_per_sec = child_deltas_per_sec
        self.warm_turns = warm_turns
        self.stop = threading.Event()
        self.lead_turns = 0
        self.lock = threading.Lock()
        self.srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.srv.bind(("127.0.0.1", 0))
        self.srv.listen(16)
        self.srv.settimeout(0.2)
        self.addr = self.srv.getsockname()
        self.thread = threading.Thread(target=self._accept_loop, daemon=True)

    @property
    def base_url(self):
        return "http://%s:%d" % self.addr

    def start(self):
        self.thread.start()

    def close(self):
        self.stop.set()
        try:
            self.srv.close()
        except OSError:
            pass

    def _accept_loop(self):
        while not self.stop.is_set():
            try:
                conn, _ = self.srv.accept()
            except socket.timeout:
                continue
            except OSError:
                return
            threading.Thread(target=self._serve, args=(conn,), daemon=True).start()

    def _serve(self, conn):
        try:
            conn.settimeout(30)
            raw = b""
            while b"\r\n\r\n" not in raw:
                chunk = conn.recv(65536)
                if not chunk:
                    return
                raw += chunk
            head, body = raw.split(b"\r\n\r\n", 1)
            head_text = head.decode("latin1")
            need = 0
            for line in head_text.split("\r\n"):
                if line.lower().startswith("content-length:"):
                    need = int(line.split(":", 1)[1].strip())
            while len(body) < need:
                chunk = conn.recv(65536)
                if not chunk:
                    break
                body += chunk

            if head_text.startswith("GET "):
                # #674: a spawn naming a model fetches the list first. Not a model turn.
                ids = {"data": [{"id": "stub-lead-692"}, {"id": self.child_model}]}
                conn.sendall(JSON_HEAD + json.dumps(ids).encode())
                return

            try:
                req = json.loads(body.decode("utf-8"))
            except (ValueError, UnicodeDecodeError):
                req = {}
            model = req.get("model") or ""

            if model == self.child_model:
                # The background child's own call. In the `background` state it must be BUSY —
                # a held, silent child emits no events at all and the idle lead would then be
                # measuring a static screen, which is not the state the issue names. Here it
                # streams slowly for the whole window so the lead keeps receiving child
                # lifecycle/delta events while its own composer sits idle.
                if self.state == "background":
                    self._stream(conn, rate=self.child_deltas_per_sec, finish=False)
                else:
                    self._hold(conn)
                return

            with self.lock:
                index = self.lead_turns
                self.lead_turns += 1

            # A WARM-UP turn: enough of them gives the session the long transcript a real lane
            # has, which is the thing a per-frame full clone of the transcript scales with.
            if index < self.warm_turns:
                n = index
                conn.sendall(SSE_HEAD + _text_turn(
                    WARM_MARK % n + " " + "the parser drops empty input on the second branch. " * 12))
                return

            state_index = index - self.warm_turns
            if self.state == "waiting":
                self._hold(conn)
            elif self.state == "streaming":
                self._stream(conn)
            elif self.state == "tool":
                if state_index == 0:
                    conn.sendall(SSE_HEAD + _tool_hang_turn())
                else:
                    conn.sendall(SSE_HEAD + _text_turn("done"))
            elif self.state == "background":
                if state_index == 0:
                    conn.sendall(SSE_HEAD + _agent_dispatch_turn(self.child_model))
                else:
                    conn.sendall(SSE_HEAD + _text_turn("Started a background watcher."))
            else:
                conn.sendall(SSE_HEAD + _text_turn("ok"))
        except (OSError, socket.timeout):
            pass
        finally:
            try:
                conn.close()
            except OSError:
                pass

    def _hold(self, conn):
        """Accept the request and never answer it. The socket stays open, the turn stays live."""
        while not self.stop.is_set():
            if self.stop.wait(0.1):
                return
            # A client that went away is not an answer; nothing to do but stop holding.
            try:
                if conn.recv(1, socket.MSG_PEEK | socket.MSG_DONTWAIT) == b"":
                    return
            except BlockingIOError:
                continue
            except OSError:
                return

    def _stream(self, conn, rate=None, finish=True):
        """A long reply arriving as deltas at a steady rate, for the whole window.

        `rate` overrides the delta rate (the busy-child state streams slowly); `finish`
        controls whether the turn is closed at the end — a child we want to keep ALIVE for
        the whole window must never be sent its `message_stop`.
        """
        rate = self.deltas_per_sec if rate is None else rate
        conn.sendall(SSE_HEAD)
        conn.sendall(_sse("message_start", {"type": "message_start", "message": {
            "id": "t", "type": "message", "role": "assistant", "content": [],
            "model": "m", "stop_reason": None, "stop_sequence": None,
            "usage": {"input_tokens": 1, "output_tokens": 0}}}))
        conn.sendall(_sse("content_block_start", {"type": "content_block_start",
                                                  "content_block": {"type": "text", "text": ""},
                                                  "index": 0}))
        words = ("the parser drops empty input on the second branch, and the fix belongs in "
                 "the fold that decides whether a line carries content at all ").split()
        period = 1.0 / max(rate, 1)
        n = 0
        next_at = time.monotonic()
        while not self.stop.is_set():
            word = words[n % len(words)] + " "
            n += 1
            try:
                conn.sendall(_sse("content_block_delta", {
                    "type": "content_block_delta",
                    "delta": {"type": "text_delta", "text": word}, "index": 0}))
            except OSError:
                return
            next_at += period
            delay = next_at - time.monotonic()
            if delay > 0:
                self.stop.wait(delay)
            else:
                # Running behind: do not try to catch up, the rate IS the state.
                next_at = time.monotonic()
        if not finish:
            return
        try:
            conn.sendall(_sse("content_block_stop", {"type": "content_block_stop", "index": 0}))
            conn.sendall(_sse("message_delta", {"type": "message_delta",
                                                "delta": {"stop_reason": "end_turn"},
                                                "usage": {"input_tokens": 1, "output_tokens": 1}}))
            conn.sendall(_sse("message_stop", {"type": "message_stop"}))
        except OSError:
            pass


# ----------------------------------------------------------------------------- the pty
def set_winsize(fd, rows, cols):
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))


class Tui:
    """The shipped binary on a real pty, with its output drained continuously.

    Draining is not optional: if the master is not read the renderer blocks in `write`, its
    CPU collapses, and the measurement would read the harness's backlog as the product's
    efficiency. Every byte is counted on the way past.
    """

    def __init__(self, binary, env, cwd):
        self.bytes = 0
        self.clears = 0
        self.raw = bytearray()
        self.lock = threading.Lock()
        self.stop = threading.Event()
        pid, master = pty.fork()
        if pid == 0:
            try:
                os.chdir(cwd)
                os.execvpe(binary, [binary, "--no-guardrails"], env)
            finally:
                os._exit(127)
        self.pid = pid
        self.master = master
        set_winsize(master, ROWS, COLS)
        self.reader = threading.Thread(target=self._drain, daemon=True)

    def _drain(self):
        while not self.stop.is_set():
            try:
                ready, _, _ = select.select([self.master], [], [], 0.2)
            except (OSError, ValueError):
                return
            if not ready:
                continue
            try:
                data = os.read(self.master, 65536)
            except OSError:
                return
            if not data:
                return
            with self.lock:
                self.bytes += len(data)
                self.clears += data.count(CLEAR_SEQ)
                # Keep only a bounded tail: enough to spot the composer and the agent row,
                # never enough to grow with a long stream.
                self.raw.extend(data)
                if len(self.raw) > 1 << 20:
                    del self.raw[:-(1 << 19)]

    def start(self):
        self.reader.start()

    def seen(self, needle):
        """Has `needle` been written to the tty since this process started?

        The screen is scanned as bytes, but a caller naturally reaches for a `str` (a marker
        carrying a turn number). Accept both rather than making every call site remember.
        """
        if isinstance(needle, str):
            needle = needle.encode()
        with self.lock:
            return needle in bytes(self.raw)

    def send(self, data):
        os.write(self.master, data)

    def screen(self):
        """The raw bytes written to the tty so far, for a failure diagnostic."""
        with self.lock:
            return bytes(self.raw)

    def snapshot(self):
        with self.lock:
            return self.bytes, self.clears

    def alive(self):
        try:
            os.kill(self.pid, 0)
            return True
        except OSError:
            return False

    def close(self):
        self.stop.set()
        for sig in (signal.SIGTERM, signal.SIGKILL):
            try:
                os.kill(self.pid, sig)
            except OSError:
                break
            for _ in range(20):
                if not self.alive():
                    break
                time.sleep(0.05)
            if not self.alive():
                break
        try:
            os.waitpid(self.pid, 0)
        except OSError:
            pass
        try:
            os.close(self.master)
        except OSError:
            pass


def cpu_seconds(pid):
    """utime+stime for `pid` in seconds, from /proc — the process's own accounting."""
    with open("/proc/%d/stat" % pid, "rb") as f:
        data = f.read()
    # `comm` may contain spaces and parens, so the fields after it are counted from the LAST ')'.
    fields = data[data.rindex(b")") + 2:].split()
    utime, stime = int(fields[11]), int(fields[12])
    hz = os.sysconf("SC_CLK_TCK")
    return (utime + stime) / hz


def child_cpu_seconds(pid):
    """CPU reaped by `pid` from ITS children — reported separately, never folded in."""
    with open("/proc/%d/stat" % pid, "rb") as f:
        data = f.read()
    fields = data[data.rindex(b")") + 2:].split()
    cutime, cstime = int(fields[13]), int(fields[14])
    return (cutime + cstime) / os.sysconf("SC_CLK_TCK")


# ----------------------------------------------------------------------------- one run
def wait_for(cond, timeout, what, screen=None):
    """Poll `cond` until it holds, or fail loudly.

    `screen` (a callable returning the raw tty bytes captured so far) is appended to the
    timeout error. A predicate that never matches is otherwise indistinguishable from a
    slow run, and the rendered screen is what says which.
    """
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if cond():
            return True
        time.sleep(0.05)
    detail = ""
    if screen is not None:
        try:
            raw = screen() or b""
            tail = raw[-600:].decode("utf-8", "replace")
            detail = "\n--- screen tail ---\n%s\n--- end ---" % tail
        except Exception as exc:  # a diagnostic must never mask the real failure
            detail = "\n(screen unavailable: %s)" % exc
    raise RuntimeError("timed out after %.0fs waiting for %s%s" % (timeout, what, detail))


def record_trust(binary, env, cwd):
    """Record workspace trust exactly as a user does, so no dialog swallows the prompt."""
    import subprocess

    status = subprocess.run([binary, "--trust-workspace"], cwd=cwd, env=env,
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    if status.returncode != 0:
        raise RuntimeError("jack --trust-workspace failed (%d)" % status.returncode)


def run_state(state, args, workdir):
    home = os.path.join(workdir, "home")
    cwd = os.path.join(workdir, "session")
    for d in (home, cwd):
        shutil.rmtree(d, ignore_errors=True)
        os.makedirs(d)
    # A real lane lives in a git repo; the header reads one when it can and must not be the
    # thing that varies between runs.
    os.makedirs(os.path.join(cwd, ".git"), exist_ok=True)

    gw = Gateway(state, deltas_per_sec=args.deltas_per_sec, warm_turns=args.warm_turns)
    gw.start()
    env = dict(os.environ)
    env.update({
        "TERM": "xterm-256color",
        "JACK_BASE_URL": gw.base_url,
        "JACK_MODEL": "stub-lead-692",
        "JACK_API_KEY": "placeholder",
        "JACK_CONFIG_DIR": home,
        "HOME": home,
        "JACK_RETRY_WAIT_CAP_MS": "1",
        "JACK_VERIFY_GATE": "0",
    })
    for k, v in (args.env or []):
        env[k] = v

    try:
        record_trust(args.binary, env, cwd)
        tui = Tui(args.binary, env, cwd)
        tui.start()
        try:
            wait_for(lambda: tui.seen(PROMPT_BYTES), 30, "the composer to appear")
            # Let startup settle: the session's own setup paints several frames and every
            # one of them would otherwise land inside the measured window.
            time.sleep(args.settle)

            # WARM-UP: build the long transcript a real lane has before the measured window
            # opens. Every warm turn is driven through the same composer, so what the session
            # ends up holding is ordinary conversation history, not an injected fixture.
            for n in range(args.warm_turns):
                tui.send(b"tell me about the parser\r")
                wait_for(lambda n=n: tui.seen(WARM_MARK % n), 60,
                         "warm-up answer %d to land" % n)
                wait_for(lambda: tui.seen(PROMPT_BYTES), 30, "the composer after a warm turn")

            if state != "idle":
                tui.send(b"find the parser bug\r")
            if state == "waiting":
                wait_for(lambda: gw.lead_turns >= args.warm_turns + 1, 30, "the model request")
            if state == "background":
                # The lead's turn must END before the composer is idle with a child running;
                # that is the state the issue names. The agent row is the proof it is there.
                wait_for(lambda: tui.seen(b"agent:"), 45, "the background agent row")
            if state == "tool":
                wait_for(lambda: tui.seen(TOOL_HOLD_MARK.encode()), 45,
                         "the running tool row", screen=tui.screen)

            # A state that only becomes steady after its first frames gets its own settle.
            time.sleep(args.state_settle)

            if not tui.alive():
                raise RuntimeError("the TUI exited before the window opened")
            b0, c0 = tui.snapshot()
            cpu0 = cpu_seconds(tui.pid)
            kcpu0 = child_cpu_seconds(tui.pid)
            t0 = time.monotonic()
            time.sleep(args.seconds)
            t1 = time.monotonic()
            cpu1 = cpu_seconds(tui.pid)
            kcpu1 = child_cpu_seconds(tui.pid)
            b1, c1 = tui.snapshot()
            if not tui.alive():
                raise RuntimeError("the TUI exited during the window")

            window = t1 - t0
            scale = 60.0 / window
            return {
                "state": state,
                "window_s": round(window, 2),
                "cpu_seconds": round(cpu1 - cpu0, 3),
                "cpu_per_min": round((cpu1 - cpu0) * scale, 2),
                "child_cpu_per_min": round((kcpu1 - kcpu0) * scale, 2),
                "tty_kib_per_min": round((b1 - b0) / 1024.0 * scale, 1),
                "clears_per_min": round((c1 - c0) * scale, 1),
            }
        finally:
            tui.close()
    finally:
        gw.close()


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--binary", required=True, help="the shipped jack binary (release build)")
    ap.add_argument("--state", action="append", choices=STATES,
                    help="state to measure (repeatable; default: all four)")
    ap.add_argument("--reps", type=int, default=2, help="repetitions per state (default 2)")
    ap.add_argument("--seconds", type=float, default=60.0, help="measured window (default 60)")
    ap.add_argument("--settle", type=float, default=2.0, help="after the composer appears")
    ap.add_argument("--state-settle", type=float, default=1.5, help="after the state is reached")
    ap.add_argument("--deltas-per-sec", type=int, default=50,
                    help="streaming delta rate (default 50)")
    ap.add_argument("--warm-turns", type=int, default=0,
                    help="completed turns to run BEFORE the window, for a long transcript "
                         "(default 0; a real lane has dozens)")
    ap.add_argument("--env", action="append", metavar="K=V", help="extra child env (repeatable)")
    ap.add_argument("--workdir", help="scratch dir (default: mktemp -d under TMPDIR)")
    ap.add_argument("--json", help="write the raw rows here as JSON")
    args = ap.parse_args(argv)
    args.env = [tuple(e.split("=", 1)) for e in (args.env or [])]
    args.state = args.state or list(STATES)

    if not os.path.isfile(args.binary):
        sys.exit("no such binary: %s" % args.binary)
    args.binary = os.path.abspath(args.binary)

    workdir = args.workdir or tempfile.mkdtemp(prefix="tui-cpu-692-")
    os.makedirs(workdir, exist_ok=True)

    rows, failures = [], []
    for state in args.state:
        for rep in range(args.reps):
            try:
                row = run_state(state, args, workdir)
            except Exception as exc:  # a state that cannot be reached is a finding, not a crash
                failures.append({"state": state, "rep": rep, "error": str(exc)})
                print("%-11s rep %d  FAILED: %s" % (state, rep + 1, exc), file=sys.stderr)
                continue
            row["rep"] = rep + 1
            rows.append(row)
            print("%-11s rep %d  cpu %6.2f s/min   child %5.2f   tty %8.1f KiB/min   clears %7.1f/min"
                  % (state, rep + 1, row["cpu_per_min"], row["child_cpu_per_min"],
                     row["tty_kib_per_min"], row["clears_per_min"]))

    print()
    print("%-11s %8s %8s %8s %10s %10s" %
          ("state", "cpu/min", "min", "max", "tty KiB/min", "clears/min"))
    for state in args.state:
        got = [r for r in rows if r["state"] == state]
        if not got:
            print("%-11s   (no successful run)" % state)
            continue
        cpu = [r["cpu_per_min"] for r in got]
        tty = [r["tty_kib_per_min"] for r in got]
        clr = [r["clears_per_min"] for r in got]
        print("%-11s %8.2f %8.2f %8.2f %10.1f %10.1f" %
              (state, sum(cpu) / len(cpu), min(cpu), max(cpu),
               sum(tty) / len(tty), sum(clr) / len(clr)))

    if args.json:
        with open(args.json, "w") as f:
            json.dump({"rows": rows, "failures": failures, "argv": sys.argv[1:]}, f, indent=2)
        print("\nwrote %s" % args.json)
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
