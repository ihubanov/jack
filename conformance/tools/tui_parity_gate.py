#!/usr/bin/env python3
"""TUI parity gate (#133): drive a command through a real PTY on a scripted keystroke
sequence and diff its rendered grid, step by step, against another command's.

The defect this exists to catch: M5 closed green while Jack's TUI could not echo a
keystroke, because the suite compared Jack to a spec written from *partial* observation —
never to the thing Jack reimplements. `capture_tui.py` (#72) already allocates a PTY and
sets the window size, but it was only ever pointed at the REFERENCE. This gate points the
same mechanics at Jack and diffs the two rendered grids.

    tui_parity_gate.py --ref CMD --jack CMD [--script FILE] [--outdir DIR]
    tui_parity_gate.py --self-test

Scope vs `crates/jack-cli/tests/tui_pty.rs` (#132/#230): that in-tree test asserts JACK-ONLY
byte/grid properties (echo, alternate screen in/out, no erase residue, no `EndTurn` leak,
Ctrl-C exit, tty ECHO/ICANON restored, reply rendered) with its own mock gateway. This gate
is COMPLEMENTARY and does not duplicate those: it asserts Jack's rendered grid EQUALS the
REFERENCE binary's grid for the same script — a cross-implementation parity claim the in-tree
test cannot make.

What is compared: for each step of the script (paint, type, submit, Ctrl-C) the pyte screen
grid is snapshotted, NORMALISED, and compared line-for-line. Timing, cursor parking, the
version string, session ids and JS stack noise differ legitimately and are masked; **what
the screen contains after each keystroke must not**. A step whose grid is empty on one side
is a divergence, never a skip (the empty-vs-broken trap). A deterministic mock gateway serves
the `submit` turn, so the post-turn transcript is identical on both sides (a real gateway
streams model-dependent text and makes even reference-vs-reference nondeterministic).

Non-coverage: a grid diff proves the two commands emit the same screen for THIS scripted
input at ONE window size. It does not cover resize, scrollback, wide/CJK characters, or any
key sequence not in the script.

Exit: 0 all steps equal; 1 a step diverged; 2 usage/precondition error (never a vacuous pass).
"""

import json
import os
import re
import sys

COLS, ROWS = 120, 40
DEFAULT_SETTLE = 0.6      # seconds to let the screen settle after a keystroke
DEFAULT_READY = 25.0      # seconds to wait for the composer before snapshotting "paint"
DEFAULT_EXIT = 8.0        # seconds to wait for the process to exit after Ctrl-C
DEFAULT_TURN = 20.0       # seconds to wait for the submitted turn to complete
ECHO_WAIT = 5.0           # seconds to wait for typed keystrokes to be echoed into the composer
# A deterministic mock gateway reply: the transcript text both sides render after `submit`, so the
# post-turn grid is stable. Without it the in-flight turn state (`· esc to interrupt`, spinner) is
# timing-dependent and even reference-vs-reference diverges.
MOCK_REPLY = "PARITYOK"


# --- normalisation: mask ONLY legitimate differences ------------------------------------------
# The whole point of the gate is that these do NOT mask what the screen CONTAINS.
_VERSION = re.compile(r"v?\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.\-]+)*")
_UUID = re.compile(r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b")
_HEXID = re.compile(r"\b[0-9a-fA-F]{32,}\b")
# The reference (dirty working tree) spills a Node promise rejection into the terminal; it is
# process noise, not UI, and is absent from a clean reference. DROP it (a treating-as-<NOISE>
# would leave the ref three rows taller than a side that has no such crash).
_JSERR = re.compile(r"Unhandled promise rejection|^\s+at\s+.*cli\.mjs")
# The working spinner's VERB is random per run ("Cogitating…", "Pondering…") — same glyph, random
# word. Mask the whole line; a side with NO spinner still diverges because the row is absent.
_SPINNER = re.compile(r"^\S+\s+\S+…\s*$")


def normalise(text: str) -> list[str]:
    out = []
    for line in text.split("\n"):
        if _JSERR.search(line):
            continue                       # process noise: drop, so row counts stay aligned
        line = line.rstrip()               # cursor parking: trailing pad differs
        if not line:
            continue                       # blank rows carry no content
        if _SPINNER.match(line):
            out.append("<SPINNER>")
            continue
        line = _VERSION.sub("<V>", line)
        line = _UUID.sub("<SID>", line)
        line = _HEXID.sub("<SID>", line)
        out.append(line)
    return out


def parse_script(path: str) -> list[tuple[str, str]]:
    steps = []
    for raw in open(path):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        cmd, _, arg = line.partition(" ")
        cmd = cmd.lower()
        if cmd not in ("paint", "type", "submit", "ctrl-c", "wait"):
            sys.exit(f"tui_parity_gate: unknown step {cmd!r} in {path}")
        steps.append((cmd, arg))
    if not steps:
        sys.exit(f"tui_parity_gate: empty script {path}")
    return steps


# --- deterministic mock gateway ---------------------------------------------------------------
# A local upper-bound gateway returning a FIXED Messages SSE turn, so the transcript a side renders
# after `submit` is identical on both sides. A real gateway streams model-dependent text, making
# even reference-vs-reference nondeterministic (and irrelevant to what this gate measures).
def _sse_body(reply: str) -> bytes:
    events = [
        ("message_start", {"type": "message_start", "message": {"id": "parity", "type": "message",
            "role": "assistant", "content": [], "model": "parity", "stop_reason": None,
            "stop_sequence": None, "usage": {"input_tokens": 1, "output_tokens": 0}}}),
        ("content_block_start", {"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}}),
        ("content_block_delta", {"type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": reply}}),
        ("content_block_stop", {"type": "content_block_stop", "index": 0}),
        ("message_delta", {"type": "message_delta", "delta": {"stop_reason": "end_turn"},
            "usage": {"input_tokens": 1, "output_tokens": 1}}),
        ("message_stop", {"type": "message_stop"}),
    ]
    return "".join(f"event: {n}\ndata: {json.dumps(d)}\n\n" for n, d in events).encode()


class _MockGateway:
    """Serve the fixed SSE turn on 127.0.0.1 for every request until closed."""
    def __init__(self):
        import http.server
        import threading
        body = _sse_body(MOCK_REPLY)

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *a):  # silence per-request logging
                pass

            def _reply(self):
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(body)

            do_POST = _reply
            do_GET = _reply

        self._srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self._srv.server_address[1]}"
        threading.Thread(target=self._srv.serve_forever, daemon=True).start()

    def close(self):
        try:
            self._srv.shutdown()
        except Exception:
            pass


# --- PTY driver -------------------------------------------------------------------------------
def _drive_once(cmd, steps, env, settle, ready, exit_wait, turn_wait):
    import pty, time, select, signal, fcntl, struct, termios
    import pyte

    pid, fd = pty.fork()
    if pid == 0:  # child
        os.environ.clear()
        os.environ.update(env)
        os.execvp(cmd[0], cmd)
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))

    screen = pyte.Screen(COLS, ROWS)
    stream = pyte.Stream(screen)
    raw = bytearray()

    def pump(sec):
        end = time.time() + sec
        while time.time() < end:
            r, _, _ = select.select([fd], [], [], 0.1)
            if r:
                try:
                    c = os.read(fd, 65536)
                except OSError:
                    return False
                if not c:
                    return False
                raw.extend(c)
                stream.feed(c.decode("utf-8", "replace"))
        return True

    def grid():
        return "\n".join(screen.display)

    def wait_for(pred, sec):
        end = time.time() + sec
        while time.time() < end:
            if pred(grid()):
                return True
            if not pump(0.1):
                return pred(grid())
        return pred(grid())

    snaps = []
    exited = False
    painted = False
    for cmd_name, arg in steps:
        if cmd_name == "paint":
            painted = wait_for(lambda g: "❯" in g or "? for shortcuts" in g, ready)
            pump(settle)
        elif cmd_name == "type":
            os.write(fd, arg.encode())
            # Wait for the echoed text to appear before snapshotting — otherwise the grid is
            # caught mid-redraw and even reference-vs-reference differs. A side that does NOT echo
            # (the old defect) times out and is snapshotted without it — a divergence, as intended.
            wait_for(lambda g: arg in g, ECHO_WAIT)
            pump(settle)
        elif cmd_name == "submit":
            os.write(fd, b"\r")
            # Wait for the deterministic mock reply to land, so the post-turn grid is settled
            # rather than caught mid-stream (the timing-dependent divergence).
            wait_for(lambda g: MOCK_REPLY in g, turn_wait)
            pump(settle)
        elif cmd_name == "wait":
            pump(float(arg))
        elif cmd_name == "ctrl-c":
            os.write(fd, b"\x03")
            end = time.time() + exit_wait
            while time.time() < end:
                try:
                    w, _ = os.waitpid(pid, os.WNOHANG)
                except ChildProcessError:
                    exited = True
                    break
                if w:
                    exited = True
                    break
                pump(0.1)
        snaps.append((f"{cmd_name} {arg}".strip(), grid()))

    if not exited:
        try:
            os.kill(pid, signal.SIGKILL)
            os.waitpid(pid, 0)
        except Exception:
            pass
    try:
        os.close(fd)
    except Exception:
        pass
    return snaps, exited, bytes(raw), painted


def drive(cmd, steps, env, settle, ready, exit_wait, attempts, turn_wait):
    """Drive `cmd`; retry when the process dies BEFORE it ever paints (a startup crash, not a
    rendering divergence). The reference oracle crashes ~1 run in 4 at startup; a retry makes the
    oracle deterministic without masking a side that renders the WRONG thing."""
    last = None
    for attempt in range(attempts):
        snaps, exited, raw, painted = _drive_once(cmd, steps, env, settle, ready, exit_wait, turn_wait)
        last = (snaps, exited, raw, painted)
        if painted or attempt == attempts - 1:
            return last
    return last


# --- diff -------------------------------------------------------------------------------------
def diff_steps(ref_snaps, jack_snaps, ref_exited, jack_exited):
    """Return a list of human-readable divergences (empty == parity)."""
    problems = []
    if len(ref_snaps) != len(jack_snaps):
        problems.append(f"step count differs: ref {len(ref_snaps)} vs jack {len(jack_snaps)}")
        return problems
    for (rlabel, rgrid), (jlabel, jgrid) in zip(ref_snaps, jack_snaps):
        rn, jn = normalise(rgrid), normalise(jgrid)
        if not rn and not jn:
            continue
        if not rn or not jn:
            side = "reference" if not rn else "jack"
            problems.append(f"[{rlabel}] {side} rendered NOTHING (empty grid) — divergence, not a skip")
            continue
        if rn != jn:
            for i in range(max(len(rn), len(jn))):
                rl = rn[i] if i < len(rn) else "<missing>"
                jl = jn[i] if i < len(jn) else "<missing>"
                if rl != jl:
                    problems.append(f"[{rlabel}] line {i}: ref={rl!r} jack={jl!r}")
                    break
    if ref_exited != jack_exited:
        problems.append(f"Ctrl-C exit: reference exited={ref_exited}, jack exited={jack_exited}")
    return problems


# --- self-test --------------------------------------------------------------------------------
def self_test():
    fails = 0

    def ok(m):
        print(f"  ok:   {m}")

    def bad(m):
        nonlocal fails
        print(f"  FAIL: {m}", file=sys.stderr)
        fails += 1

    # Normalisation collapses the legitimate noise...
    a = "❯ hello world   \nv1.2.3-local+gabc1234\n  handle 7f3a9c22-1111-2222-3333-444455556666"
    b = "❯ hello world\nv9.9.9\n  handle 00000000-0000-0000-0000-000000000000"
    if normalise(a) == normalise(b):
        ok("normalise masks trailing pad, version and session id")
    else:
        bad(f"normalise should have collapsed legit noise: {normalise(a)} != {normalise(b)}")

    # The working spinner's verb is random per run; masking it must not hide a side with NO spinner.
    if normalise("✻ Cogitating…") == normalise("✻ Pondering…"):
        ok("normalise masks the random spinner verb")
    else:
        bad("normalise should collapse 'Cogitating…' and 'Pondering…'")
    if normalise("✻ Cogitating…") != normalise(""):
        ok("a missing spinner row still diverges (masking is not 'always equal')")
    else:
        bad("an absent spinner row must remain a divergence")

    # ...but NOT screen content.
    c = normalise("❯ hello world\n> bye")
    d = normalise("❯ hello world\n> BYE")
    if c != d:
        ok("normalise keeps screen content (a changed word still differs)")
    else:
        bad("normalise wrongly collapsed a content change")

    # The diff FAILS on a perturbed grid and passes on an equal one.
    base = [("paint", "❯\n? for shortcuts"), ("type hello world", "❯ hello world")]
    same = [("paint", "❯   \n? for shortcuts"), ("type hello world", "❯ hello world   ")]
    if diff_steps(base, same, True, True) == []:
        ok("diff PASSES on grids that differ only by legitimate noise")
    else:
        bad(f"diff should PASS on noise-only difference: {diff_steps(base, same, True, True)}")
    broke = [("paint", "❯\n? for shortcuts"), ("type hello world", "❯")]
    if diff_steps(base, broke, True, True):
        ok("diff FAILS when a step's content diverges")
    else:
        bad("diff should FAIL on a diverged step")

    # An empty grid on one side is a divergence, not a skip.
    empty = [("paint", ""), ("type hello world", "❯ hello world")]
    if diff_steps(base, empty, True, True):
        ok("diff FAILS when one side renders nothing (empty != skip)")
    else:
        bad("an empty grid must be a divergence")

    # Ctrl-C exit divergence is caught.
    if diff_steps(base, same, True, False):
        ok("diff FAILS when Ctrl-C exits on one side only")
    else:
        bad("an exit mismatch must be a divergence")

    if fails:
        print(f"SELF-TEST FAIL: {fails} case(s) failed.", file=sys.stderr)
        return 1
    print("SELF-TEST PASS: normalisation masks legible noise and keeps content; the diff fires on a "
          "diverged step, an empty grid, and an exit mismatch.")
    return 0


def usage():
    print(__doc__.strip(), file=sys.stderr)


def main(argv):
    if not argv:
        usage()
        return 2
    if argv[0] == "--self-test":
        return self_test()
    if argv[0] in ("-h", "--help"):
        usage()
        return 0

    ref = jack = script = outdir = None
    settle, ready, exit_wait, attempts = DEFAULT_SETTLE, DEFAULT_READY, DEFAULT_EXIT, 3
    turn_wait, use_mock = DEFAULT_TURN, True
    i = 0
    while i < len(argv):
        k = argv[i]
        v = argv[i + 1] if i + 1 < len(argv) else None
        if k == "--ref":
            ref = v
        elif k == "--jack":
            jack = v
        elif k == "--script":
            script = v
        elif k == "--outdir":
            outdir = v
        elif k == "--settle":
            settle = float(v)
        elif k == "--ready":
            ready = float(v)
        elif k == "--exit-wait":
            exit_wait = float(v)
        elif k == "--turn-wait":
            turn_wait = float(v)
        elif k == "--attempts":
            attempts = int(v)
        elif k == "--no-mock":
            use_mock = False
        else:
            sys.exit(f"tui_parity_gate: unknown option {k!r}")
        i += 2
    if not (ref and jack and script):
        usage()
        return 2

    # pyte is required; re-exec under the conventional venv if it is missing.
    try:
        import pyte  # noqa: F401
    except ImportError:
        py = os.environ.get("PTYENV_PY", "/tmp/ptyenv/bin/python")
        if os.path.exists(py) and py != sys.executable:
            os.execv(py, [py, os.path.abspath(__file__)] + argv)
        sys.exit("tui_parity_gate: pyte missing — python3 -m venv /tmp/ptyenv && "
                 "/tmp/ptyenv/bin/pip install pyte")

    steps = parse_script(script)
    # A deterministic mock gateway (unless --no-mock) so the post-`submit` transcript is identical
    # on both sides; a real gateway makes even reference-vs-reference nondeterministic.
    mock = _MockGateway() if use_mock else None
    endpoint = mock.url if mock else os.environ.get("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
    model = os.environ.get("ANTHROPIC_MODEL", "nvidia/DeepSeek-V4.1-Flash-NVFP4")
    cwd = os.environ.get("TUI_PARITY_CWD", os.getcwd())
    if not os.path.isdir(cwd):
        os.makedirs(cwd, exist_ok=True)
    env = {
        "TERM": "xterm-256color",
        "PATH": "/usr/bin:/bin",
        "HOME": os.path.expanduser("~"),
        "ANTHROPIC_BASE_URL": endpoint, "JACK_BASE_URL": endpoint,
        "ANTHROPIC_MODEL": model, "JACK_MODEL": model,
        "ANTHROPIC_AUTH_TOKEN": os.environ.get("ANTHROPIC_AUTH_TOKEN", "placeholder"),
    }

    try:
        ref_snaps, ref_exited, ref_raw, ref_painted = drive(
            ref.split(), steps, env, settle, ready, exit_wait, attempts, turn_wait)
        # The reference is the ORACLE: if it never rendered (after retries) the run is not
        # scoreable — a blank oracle must never be read as a parity PASS (the empty-vs-broken trap).
        if not ref_painted:
            print("tui_parity_gate: INVALID — the reference oracle never rendered "
                  "(no composer after retries); the run is not scoreable.", file=sys.stderr)
            return 2
        jack_snaps, jack_exited, jack_raw, _ = drive(
            jack.split(), steps, env, settle, ready, exit_wait, attempts, turn_wait)
    finally:
        if mock:
            mock.close()

    if outdir:
        for name, (snaps, exited, raw) in (("reference", (ref_snaps, ref_exited, ref_raw)),
                                           ("jack", (jack_snaps, jack_exited, jack_raw))):
            d = os.path.join(outdir, name)
            os.makedirs(d, exist_ok=True)
            open(os.path.join(d, "raw.ansi"), "wb").write(raw)
            for label, g in snaps:
                fn = re.sub(r"[^A-Za-z0-9]+", "-", label).strip("-")
                open(os.path.join(d, f"{fn}.txt"), "w").write("\n".join(g.split("\n")))
            print(f"[tui_parity_gate] {name}: {len(raw)} bytes, steps={[s[0] for s in snaps]}, "
                  f"exited={exited} -> {d}")

    problems = diff_steps(ref_snaps, jack_snaps, ref_exited, jack_exited)
    if problems:
        print("TUI PARITY: FAIL", file=sys.stderr)
        for p in problems:
            print(f"  {p}", file=sys.stderr)
        return 1
    print("TUI PARITY: PASS — every step's rendered grid matches after normalisation.")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
