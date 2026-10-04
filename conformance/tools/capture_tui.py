#!/usr/bin/env python3
"""PTY capture harness for the reference TUI (clean-room instrument, issue #72).

Runs the reference CLI **interactively under a pseudo-terminal**, optionally feeds a line of
input, captures the raw ANSI byte stream, and writes a **stripped-text** rendering (escape
sequences removed) so the screen's visible text — status line, hints, dialog labels — can be
read. Not a full terminal emulator (no pyte available); good enough to pin *labels and keys*,
and it flags that cell-exact layout is out of scope.

Usage:  capture_tui.py <outdir> <seconds> [--input 'text'] -- <cmd> [args...]
"""
import os, sys, pty, time, select, re, signal

ESC = re.compile(rb"\x1b\[[0-9;?]*[ -/]*[@-~]")           # CSI
OSC = re.compile(rb"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)")   # OSC
OTHER = re.compile(rb"\x1b[@-Z\\-_]|[\x00-\x08\x0b-\x1f]") # other escapes / control


def strip(raw: bytes) -> str:
    b = OSC.sub(b"", raw)
    b = ESC.sub(b"", b)
    b = OTHER.sub(b"", b)
    return b.decode("utf-8", "replace")


def main(argv):
    outdir = argv[0]
    seconds = float(argv[1])
    rest = argv[2:]
    feed = None
    if "--input" in rest:
        i = rest.index("--input")
        feed = rest[i + 1]
        rest = rest[:i] + rest[i + 2:]
    if rest and rest[0] == "--":
        rest = rest[1:]
    os.makedirs(outdir, exist_ok=True)
    if not rest:
        sys.exit("usage: capture_tui.py <outdir> <seconds> [--input 'text'] -- <cmd...>")

    pid, fd = pty.fork()
    if pid == 0:  # child
        os.environ.setdefault("TERM", "xterm-256color")
        os.execvp(rest[0], rest)
    # set a wide-ish window so layout is stable
    import fcntl, struct, termios
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 120, 0, 0))

    raw = b""
    t0 = time.time()
    fed = False
    while time.time() - t0 < seconds:
        r, _, _ = select.select([fd], [], [], 0.2)
        if r:
            try:
                chunk = os.read(fd, 65536)
            except OSError:
                break
            if not chunk:
                break
            raw += chunk
        if feed is not None and not fed and time.time() - t0 > 1.5:
            os.write(fd, (feed + "\r").encode())
            fed = True
    try:
        os.kill(pid, signal.SIGTERM)
    except ProcessLookupError:
        pass

    open(os.path.join(outdir, "raw.ansi"), "wb").write(raw)
    open(os.path.join(outdir, "screen.txt"), "w").write(strip(raw))
    print(f"[capture] {len(raw)} bytes -> {outdir}/raw.ansi + screen.txt")
    print("----- screen.txt (tail) -----")
    print("\n".join(strip(raw).splitlines()[-40:]))


if __name__ == "__main__":
    main(sys.argv[1:])
