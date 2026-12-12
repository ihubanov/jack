#!/usr/bin/env python3
"""Raw-stderr gate (#791): a layer BELOW the renderer must not write stderr directly.

WHY. The TUI draws into the alternate screen from ratatui's own buffer. A raw `eprintln!` from a
crate below the renderer writes bytes to the tty that are OUTSIDE that buffer, and no repaint ever
clears them — ratatui only touches cells whose value changed. The operator gets a scrambled status
row mid-turn and has to Ctrl+L to redraw. That is #791: `reasoning.rs` wrote its directive-timeout
lines with raw `eprintln!`, so every turn that ran lesson directives painted three lines over the
composer.

The fix landed in two layers, and both are already on `main`:

  * `jack_provider::diag` — a seam that always writes the debug record and then hands the line to a
    process-wide sink, or falls back to stderr when no sink is installed. The reasoning, dynmem,
    scratch, think_policy, mutex, hooks, SAGE and kept-scratch sites call it now.
  * fd-2 capture while the renderer owns the terminal, so a stray line from ANY crate, dependency
    or leftover `dbg!` still becomes a notice instead of corrupting the frame.

Layer 1 "fixes the sites that exist and reliably goes stale for the next one" — its own words. This
gate is that half: the seam stops being a convention nobody checks.

THE RULE. In every crate BELOW the renderer — the ones in `SCAN_DIRS` — a raw
`eprintln!`/`println!` outside a test module is RED. Two exemptions:

  * `crates/jack-provider/src/diag.rs`, whose whole job is the stderr FALLBACK. Routing the seam
    through itself would be circular.
  * a line carrying the marker `#791-ok` on it or the line above, for a genuine exception. The
    marker must say why in the comment; the gate only enforces that it is there.

Out of scope by construction: `crates/jack-cli/src/**` is the renderer's OWNER. `interactive.rs`
legitimately `eprintln!`s around the attach (to report "could not start the TUI" there is no other
channel), and after attach its fd 2 is the pipe layer 2 drains — so a raw write there is correct
and is already covered by the pty gates, not by this one.

WHY A STATIC GATE AND NOT ONLY THE PTY GATES. The pty gates prove the shipped paths are clean; they
cannot prove a NEW raw write in a new module reds anything. This gate scans the tree, so the next
`eprintln!` added below the renderer fails on the MR that adds it.
"""

import os
import re
import sys

# The crates BELOW the renderer: they have no owner and no channel of their own.
#
# The first two are where #791 itself was. The rest are the below-renderer crates that kept raw
# writes because the seam then lived in `jack-core`, which none of them may depend on: the seam is
# now `jack_provider::diag`, a leaf they all reach, so no crate below the renderer is left with an
# excuse. Adding one to the workspace means adding it here.
SCAN_DIRS = (
    "crates/jack-core/src",
    "crates/jack-tui/src",
    "crates/jack-tools/src",
    "crates/jack-sage/src",
    "crates/jack-dynmem/src",
    "crates/jack-mcp/src",
    # The seam's own home. Scanned as well, because `jack-provider` writes below the renderer too:
    # the `JACK_THINKING` warning and the egress preconnect notice are lib paths every caller
    # reaches, and an ordinary launch can hit them long after the screen is owned.
    "crates/jack-provider/src",
)

# The seam's own fallback — routing `diag::emit` through `diag::emit` would be circular. It now
# lives in jack-provider; `jack-core`'s `diag.rs` is a re-export and has no `eprintln!` at all.
ALLOW_FILES = {os.path.join("crates", "jack-provider", "src", "diag.rs")}

MARKER = "#791-ok"

# A call, not the word: the doc comments in diag.rs and tui.rs discuss `eprintln!` constantly and
# must not be flagged. `(^|[^\w])` keeps `dbg_eprintln!` from matching, and the `!` plus `(` is what
# separates a call from prose that merely names it.
CALL = re.compile(r"(?<![\w])(eprintln|println)!\s*\(")

TEST_MOD = re.compile(r"^\s*(?:#\[cfg\(test\)\]|mod\s+tests\s*\{|pub\s+mod\s+tests\s*\{)")


def strip_comment(line):
    """The line with its `//` comment removed, so prose about `eprintln!` is not a call."""
    out = []
    in_str = False
    i = 0
    while i < len(line):
        ch = line[i]
        if ch == "\\" and in_str:
            out.append(ch)
            if i + 1 < len(line):
                out.append(line[i + 1])
                i += 2
                continue
            i += 1
            continue
        if ch == '"':
            in_str = not in_str
        elif ch == "/" and not in_str and line[i : i + 2] == "//":
            break
        out.append(ch)
        i += 1
    return "".join(out)


def test_body_start(lines):
    """Line index (0-based) where the test module begins, or `len(lines)` when there is none.

    Everything from here down is exempt: a test's stderr is a log, never a frame.
    """
    for idx, line in enumerate(lines):
        if TEST_MOD.match(line):
            return idx
    return len(lines)


def findings_for(path):
    with open(path, encoding="utf-8", errors="replace") as fh:
        lines = fh.read().splitlines()
    limit = test_body_start(lines)
    for idx in range(limit):
        code = strip_comment(lines[idx])
        if not CALL.search(code):
            continue
        above = lines[idx - 1] if idx > 0 else ""
        if MARKER in lines[idx] or MARKER in above:
            continue
        yield idx + 1, lines[idx].strip()


def scans(root):
    for scan_dir in SCAN_DIRS:
        base = os.path.join(root, scan_dir)
        for dirpath, _dirnames, filenames in os.walk(base):
            for name in sorted(filenames):
                if name.endswith(".rs"):
                    yield os.path.join(dirpath, name)


def run(root):
    found = []
    scanned = 0
    for path in scans(root):
        rel = os.path.relpath(path, root)
        if rel in ALLOW_FILES:
            continue
        scanned += 1
        for line_no, text in findings_for(path):
            found.append((rel, line_no, text))

    # A floor as well as a scan: a moved or renamed crate that leaves this gate scanning nothing
    # would otherwise report GREEN having checked no file at all.
    if scanned == 0:
        print(f"FAIL: scanned no file under {' or '.join(SCAN_DIRS)} — the gate checked nothing")
        return 1

    for rel, line_no, text in found:
        print(
            f"FAIL {rel}:{line_no}: raw stderr below the renderer paints UNDER the TUI frame "
            f"(#791) — use `jack_provider::diag::emit`, or mark `{MARKER}` with a reason:\n"
            f"    {text}"
        )
    if found:
        print(f"no-raw-stderr: {len(found)} raw write(s) in {scanned} file(s) below the renderer")
        return 1
    print(f"no-raw-stderr: no raw stderr below the renderer ({scanned} file(s) scanned)")
    return 0


def self_test():
    """Plant one raw write and one marked write into an ISOLATED tree; RED, then GREEN.

    Built from scratch rather than copying the repo, so the verdict turns on the planted files and
    not on whatever the real tree happens to hold.
    """
    import shutil
    import tempfile

    tmp = tempfile.mkdtemp(prefix="raw-stderr-gate-")
    try:
        src = os.path.join(tmp, "crates", "jack-core", "src")
        os.makedirs(src)
        planted = os.path.join(src, "zz_planted.rs")

        red = """pub fn f() {
    eprintln!("a raw line");
}
"""
        with open(planted, "w", encoding="utf-8") as fh:
            fh.write(red)
        if run(tmp) == 0:
            print("SELF-TEST FAIL: a raw `eprintln!` below the renderer stayed GREEN")
            return 1

        # Marked: GREEN — an explicit exception is licensed.
        marked = """pub fn f() {
    // #791-ok: async-signal-safe path, the renderer is already gone
    eprintln!("a raw line");
}
"""
        with open(planted, "w", encoding="utf-8") as fh:
            fh.write(marked)
        if run(tmp) != 0:
            print(f"SELF-TEST FAIL: a `{MARKER}`-marked call was still flagged")
            return 1

        # Test-module exemption: GREEN — a test's stderr is a log.
        in_test = """pub fn f() {}

#[cfg(test)]
mod tests {
    #[test]
    fn t() {
        eprintln!("from a test");
    }
}
"""
        with open(planted, "w", encoding="utf-8") as fh:
            fh.write(in_test)
        if run(tmp) != 0:
            print("SELF-TEST FAIL: an `eprintln!` inside a test module was flagged")
            return 1

        # Prose: GREEN — a doc comment naming the macro is not a call.
        prose = """/// This used to be `eprintln!("x")` before the seam.
pub fn f() {}
"""
        with open(planted, "w", encoding="utf-8") as fh:
            fh.write(prose)
        if run(tmp) != 0:
            print("SELF-TEST FAIL: a doc comment naming `eprintln!` was flagged as a call")
            return 1

        print(
            "no-raw-stderr self-test: RED on a raw call, GREEN on a marked one, "
            "GREEN in a test module, GREEN in prose"
        )
        return 0
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def main(argv):
    if "--self-test" in argv:
        return self_test()
    # `__file__` is `<root>/conformance/gates/no-raw-stderr/check.py`, so the repo root is FOUR
    # levels up. Three lands on `conformance/`, where neither scan dir exists.
    here = os.path.dirname(os.path.abspath(__file__))
    root = os.path.dirname(os.path.dirname(os.path.dirname(here)))
    return run(root)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
