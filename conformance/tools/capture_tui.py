#!/usr/bin/env python3
"""PTY capture harness for the reference TUI (clean-room instrument, issue #72).

Runs the reference CLI **interactively under a pseudo-terminal**, feeds one line of
input, and captures the raw ANSI byte stream. Three renderings are produced:

  * ``raw.ansi``  — the untouched byte stream (replayable).
  * ``screen.txt`` — escape-stripped visible text (labels/keys only, no layout).
  * ``frames/NN.txt`` — **cell-exact** pyte snapshots taken every ``--frame-every``
    seconds (default 4). This is what catches *transient* screens: a permission
    dialog that appears, is answered, and redraws would be lost from a single
    end-of-run render, but survives as its own frame here.

Why one Enter: the TUI submits on Enter and any *further* Enter is delivered to
whatever has focus next — which, while a permission dialog is up, **dismisses it**.
So this harness types the prompt once and sends **exactly one** submit ``\\r``; it
never sends a second. It *does* send a single early Enter to clear the workspace-trust
dialog when the cwd is untrusted (that dialog otherwise swallows the typed prompt) —
that is a confirm, not a submit. Everything after the submit is passive capture, so a
permission dialog that appears is held open and captured rather than answered.

The input timeline is **screen-driven**, not time-driven: the harness waits for the
composer (status line shows ``? for shortcuts``), types ``--input`` ``--feed-at`` seconds
later, then waits ``--submit-at`` more before the single Enter. This avoids the race where
input is typed into a dialog that is still on screen.

Triggering a permission dialog: run with ``--permission-mode default`` (not bypass) and
prompt a tool call that is **not auto-approved**. Read-only Bash commands (``echo``, ``ls``)
produce **no** dialog — the reference auto-approves them — so use a Write/Edit tool call
(the canonical #75 case) or a mutating command. Note the launcher injects a beast-sage
allow-list; pass ``--no-beast-sage`` (and ``--no-beast``) to keep the gate live.

Usage:  capture_tui.py <outdir> <seconds> [--input 'text'] [--feed-at S] [--submit-at S]
                       [--frame-every S] -- <cmd> [args...]
"""
import os, sys, pty, time, select, re, signal, tempfile

ESC = re.compile(rb"\x1b\[[0-9;?]*[ -/]*[@-~]")            # CSI
OSC = re.compile(rb"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)")    # OSC
OTHER = re.compile(rb"\x1b[@-Z\\-_]|[\x00-\x08\x0b-\x1f]") # other escapes / control

COLS, ROWS = 120, 40


def strip(raw: bytes) -> str:
    b = OSC.sub(b"", raw)
    b = ESC.sub(b"", b)
    b = OTHER.sub(b"", b)
    return b.decode("utf-8", "replace")


class Args:
    pass


def parse(argv):
    # Manual split on the FIRST bare "--": everything after it is the command, and
    # argparse's REMAINDER is avoided because it greedily swallows the flags before "--".
    if "--" not in argv:
        sys.exit("usage: capture_tui.py <outdir> <seconds> [opts] -- <cmd...>")
    cut = argv.index("--")
    head, cmd = argv[:cut], argv[cut + 1:]
    if len(head) < 2 or not cmd:
        sys.exit("usage: capture_tui.py <outdir> <seconds> [opts] -- <cmd...>")

    a = Args()
    a.outdir, a.seconds = head[0], float(head[1:2][0])
    a.input, a.feed_at, a.submit_at, a.frame_every = None, 3.0, 2.5, 4.0
    i = 2
    while i < len(head):
        k, v = head[i], head[i + 1] if i + 1 < len(head) else None
        if k == "--input":
            a.input = v
        elif k == "--feed-at":
            a.feed_at = float(v)
        elif k == "--submit-at":
            a.submit_at = float(v)
        elif k == "--frame-every":
            a.frame_every = float(v)
        else:
            sys.exit(f"unknown option {k!r}")
        i += 2
    a.cmd = cmd
    return a


def main(argv):
    a = parse(argv)
    os.makedirs(a.outdir, exist_ok=True)

    frame_dir = os.path.join(a.outdir, "frames")
    os.makedirs(frame_dir, exist_ok=True)

    # pyte is required for frames; import once up front so a missing dep fails loudly.
    pyte = None
    if a.frame_every > 0:
        try:
            import pyte as _pyte  # type: ignore
            pyte = _pyte
        except ImportError:
            venv = os.path.join(tempfile.gettempdir(), "ptyenv")
            sys.exit(f"pyte is required for --frame-every>0: python3 -m venv {venv} && "
                     f"{venv}/bin/pip install pyte")

    pid, fd = pty.fork()
    if pid == 0:  # child
        os.environ.setdefault("TERM", "xterm-256color")
        # A recorded grid must not embed the wall clock: the `[jack] HH:MM:SSZ` header row is
        # read once per message, so two `--record` runs a second apart would differ on that row
        # alone and the two-capture determinism arm (`--diff`) could never be IDENTICAL. The
        # harness knows it is recording, so the pin belongs here rather than in the renderer.
        os.environ.setdefault("JACK_TUI_CLOCK", "00:00:00Z")
        # #321: the elapsed pin is the OTHER axis of the same determinism contract. The status
        # row's spinner frame is `elapsed_ms / 120`, so a clock-only pin still steps between two
        # `--record` runs. `0` freezes the frame index at 0; the renderer ignores a malformed value.
        os.environ.setdefault("JACK_TUI_ELAPSED_MS", "0")
        os.execvp(a.cmd[0], a.cmd)

    import fcntl, struct, termios
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))

    raw = b""
    screen = pyte.Screen(COLS, ROWS) if pyte else None
    stream = pyte.Stream(screen) if pyte else None

    def dump_frame(n: int):
        if not screen:
            return
        path = os.path.join(frame_dir, f"{n:02d}.txt")
        open(path, "w").write("\n".join(screen.display))

    t0 = time.time()
    # Screen-driven input sequence. We must first get PAST the workspace-trust dialog
    # (it appears for an untrusted cwd and swallows everything typed): detect it and
    # dismiss it, let the composer come ready, type the prompt, then send EXACTLY ONE
    # submit Enter — never a second, which would dismiss the dialog we came to observe.
    # state: 0=await trust/composer, 1=composer ready (typing pending), 2=typed, 3=submitted
    state = 0
    t_ready = t_type = None
    trust_pressed = False
    next_frame = a.frame_every if a.frame_every > 0 else None

    def screen_text() -> str:
        return "\n".join(screen.display) if screen else strip(raw)

    while time.time() - t0 < a.seconds:
        r, _, _ = select.select([fd], [], [], 0.2)
        if r:
            try:
                chunk = os.read(fd, 65536)
            except OSError:
                break
            if not chunk:
                break
            raw += chunk
            if stream:  # advance the emulator as bytes arrive, so frames are live
                stream.feed(chunk.decode("utf-8", "replace"))

        now = time.time()
        el = now - t0
        if a.input is not None:
            txt = screen_text()
            if state == 0:
                if "I trust this folder" in txt and not trust_pressed:
                    os.write(fd, b"\r"); trust_pressed = True  # confirm, once
                elif "? for shortcuts" in txt or "? for help" in txt:
                    state, t_ready = 1, now                    # composer ready
            if state == 1 and now - t_ready > a.feed_at:
                os.write(fd, a.input.encode()); state, t_type = 2, now
            elif state == 2 and now - t_type > a.submit_at:
                os.write(fd, b"\r"); state = 3               # the ONE submit Enter

        if next_frame is not None and el >= next_frame:
            dump_frame(int(next_frame / a.frame_every))  # 01, 02, ...
            next_frame += a.frame_every

    try:
        os.kill(pid, signal.SIGTERM)
    except ProcessLookupError:
        pass

    open(os.path.join(a.outdir, "raw.ansi"), "wb").write(raw)
    open(os.path.join(a.outdir, "screen.txt"), "w").write(strip(raw))
    if screen:
        open(os.path.join(a.outdir, "rendered.txt"), "w").write("\n".join(screen.display))

    n_frames = len([f for f in os.listdir(frame_dir) if f.endswith(".txt")])
    print(f"[capture] {len(raw)} bytes -> {a.outdir}/raw.ansi + screen.txt + "
          f"{n_frames} frame(s) in frames/")
    print("----- final frame (if any) -----")
    if screen:
        print("\n".join(("\n".join(screen.display)).splitlines()[-45:]))
    else:
        print("\n".join(strip(raw).splitlines()[-40:]))


if __name__ == "__main__":
    main(sys.argv[1:])
