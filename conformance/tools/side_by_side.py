#!/usr/bin/env python3
"""M5 side-by-side usability harness (issue #78) — the scenario driver for the M5 GATE.

Runs the **same scripted session** through (a) the reference CLI and (b) the Jack TUI, each under
a pseudo-terminal via the #72 capture tool (`capture_tui.py`), then checks both stripped screens
against the pinned checklist (`m5_checklist.py`, derived from `docs/spec/tui/interactive.md`).

It reports, per checklist item, whether the **reference** and **Jack** carry it, and flags a
**parity gap** where the reference shows an item and Jack does not. §7 ("not reproduced") items are
reported **UNCOVERED**, never failed — the gate does not infer unobserved behavior.

Two modes:

  * ``--self-test`` — evaluates the checklist against a **synthetic screen** built from the spec's
    own quoted snippets, proving the harness + checklist are wired correctly. Runs anywhere, no
    binaries — this is the harness's own unit check.
  * ``--run`` — the live pass: capture the reference and Jack through the same script and compare.
    Requires the built reference tree, a built ``jack`` (``--features tui``), and #72's
    ``capture_tui.py``. The **Architect** runs this for the gate.

Nothing here touches the TUI crate: it is a clean-room instrument (`conformance/tools/`).

Usage:
  ./side_by_side.py --self-test
  ./side_by_side.py --run --reftree <ref-tree> --jack <jack-bin> --outdir <dir> \
                    [--script <keystroke-file>]
"""
import argparse
import os
import re
import shlex
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from m5_checklist import CHECKLIST, check, is_live  # noqa: E402

# A synthetic "reference screen" assembled from the quotes in docs/spec/tui/interactive.md
# (§2–§5.1, §4b). It is not a capture — it proves the checklist needles are substrings of the
# spec's own text, i.e. the harness reads the spec correctly.
SAMPLE_SCREEN = """
Welcome to Claude Code v1.0.0-local+g77c04285d.20261004
Let's get started.
Choose the text style that looks best with your terminal
To change this later, run /theme
❯ 1. Dark mode ✔
  2. Light mode
ctrl+t to toggle
 1   function greet() {
 2 -   console.log("Hello, World!");
 2 +   console.log("Hello, Claude!");
 3   }
✓ Anthropic marketplace installed · /plugin to see available plugins
❯ use the Bash tool to run echo tui-probe
                                    ● high · /effort
? for shortcuts
● Write(jack-perm-probe.txt)
 Create file
 jack-perm-probe.txt
  1 hello
 Do you want to create jack-perm-probe.txt?
 ❯ 1. Yes
   2. Yes, allow all edits during this session (shift+tab)
   3. No
 Esc to cancel · Tab to amend
● Bash(touch /tmp/jack-perm-probe-touched)
 Bash command
   touch /tmp/jack-perm-probe-touched
 Do you want to proceed?
 ❯ 1. Yes
   2. Yes, and always allow access to tmp/ from this project
   3. No
 Esc to cancel · Tab to amend · ctrl+e to explain
"""


def _squeeze(s: str) -> str:
    """Drop all whitespace, so a renderer's word-wrap and its dropped `\\n` do not defeat the
    comparison — the *characters* of the turn, in order, are what must match."""
    return re.sub(r"\s+", "", s)


def turn_is_truncated(rendered: str, expected: str) -> bool:
    """True iff `rendered` is a **strict prefix** of `expected` (an empty render counts as a prefix).

    A completed turn must render its WHOLE text. `expected` is the turn's text as recorded in the
    transcript; `rendered` is what the TUI drew for that turn. If the render is the transcript's
    characters with nothing after them, the tail was silently dropped — exactly the #186 defect,
    where a newline-stripped, merged turn overflowed a fixed-height, non-scrolling pane and clipped
    its own end (the tool call, its result and the final answer), so a completed turn was
    indistinguishable from a hang. Whitespace-squeezed, a faithful render equals `expected`; a
    dropped tail leaves a proper prefix.
    """
    r, e = _squeeze(rendered), _squeeze(expected)
    return bool(e) and r != e and e.startswith(r)


def self_test() -> int:
    """Prove the checklist matches the spec text: every established item PASSes on the sample."""
    passed, failed, uncovered = check(SAMPLE_SCREEN)
    print("== side_by_side --self-test ==")
    print(f"  established items passed: {len(passed)}")
    print(f"  established items failed: {len(failed)}  {failed}")
    print(f"  uncovered (§7, not failed): {len(uncovered)}")
    if failed:
        print("FAIL: the sample (spec text) should satisfy every established item.", file=sys.stderr)
        return 1
    # The §7 ids must be the only 'uncovered' ones.
    expected_uncovered = {cid for cid, _, _, est in CHECKLIST if not est}
    if set(uncovered) != expected_uncovered:
        print("FAIL: uncovered set mismatch", file=sys.stderr)
        return 1
    # #186 NEGATIVE CONTROL. A gate that has only ever passed is not a gate: prove the truncation
    # rule FIRES on a deliberately-dropped tail, and stays quiet on a complete turn. The truncated
    # string is the operator's actual screen (paragraph break eaten, cut mid-sentence).
    full = (
        "Straight answer: I don't have a fixed roster of named agents.\n\n"
        "I've got teammates addressable by name. What are you trying to get done?"
    )
    truncated = (
        "Straight answer: I don't have a fixed roster of named agents."
        "I've got"
    )
    if not turn_is_truncated(truncated, full):
        print("FAIL: the truncation rule did NOT fire on a deliberately-truncated render (#186)",
              file=sys.stderr)
        return 1
    if not turn_is_truncated("", full):
        print("FAIL: an empty render must count as a dropped turn (#186)", file=sys.stderr)
        return 1
    if turn_is_truncated(full, full):
        print("FAIL: the truncation rule fired on a COMPLETE render (#186)", file=sys.stderr)
        return 1
    print("OK: checklist is consistent with the spec's own text.")
    print("OK: truncation rule (#186) fires on a dropped tail, quiet on a complete turn.")
    return 0


def capture(capture_tui: str, outdir: str, cmd: str, script: dict) -> str:
    """Run the command string `cmd` (shell-split) under the #72 PTY capture tool."""
    os.makedirs(outdir, exist_ok=True)
    argv = [sys.executable, capture_tui, outdir, str(script["seconds"]), "--input", script["input"]]
    parts = shlex.split(cmd)
    if script.get("permission_mode"):
        parts += ["--permission-mode", script["permission_mode"]]
    argv += ["--"] + parts
    subprocess.run(argv, check=True)
    screen = os.path.join(outdir, "screen.txt")
    return open(screen, encoding="utf-8", errors="replace").read() if os.path.exists(screen) else ""


def run(ref_cmd: str, jack_cmd: str, outdir: str, script: dict) -> int:
    here = os.path.dirname(os.path.abspath(__file__))
    capture_tui = os.path.join(here, "capture_tui.py")
    if not os.path.exists(capture_tui):
        sys.exit("capture_tui.py not found alongside side_by_side.py — the harness is missing "
                 "(#72 landed; this is a broken checkout, not a pending dependency).")

    ref_screen = capture(capture_tui, os.path.join(outdir, "reference"), ref_cmd, script)
    jack_screen = capture(capture_tui, os.path.join(outdir, "jack"), jack_cmd, script)

    text, rc, meta = build_report(ref_screen, jack_screen)
    os.makedirs(outdir, exist_ok=True)
    open(os.path.join(outdir, "report.md"), "w").write(text)
    print(text)
    print(f"coverage: {len(meta['uncovered'])} item(s) uncovered (§7).")
    if rc == 3:
        print(f"INVALID: {meta['who']} capture did not render the main UI — the run is NOT "
              "scoreable; #78 must not close on it.", file=sys.stderr)
    elif rc == 1:
        print(f"FAIL: {len(meta['gaps'])} parity gap(s): {meta['gaps']}", file=sys.stderr)
    else:
        print("OK: no parity gaps among covered items.")
    return rc


def build_report(ref_screen: str, jack_screen: str):
    """Build the report text from the two captures — the SINGLE report code path.

    Used by the live run AND by `--report-only` (which regenerates the committed report from
    committed captures, so CI can fail on drift — a hand-written report is a bypass, not a gate).
    Returns (text, rc, meta): rc is 0 (no gaps), 1 (parity gaps) or 3 (INVALID — a capture did
    not render the main UI; no `no/no` row may count as parity then).
    """
    ref_live, jack_live = is_live(ref_screen), is_live(jack_screen)
    scoreable = ref_live and jack_live

    ref_pass, _, _ = check(ref_screen)
    jack_pass, _jack_fail, uncovered = check(jack_screen)
    ref_pass, jack_pass = set(ref_pass), set(jack_pass)

    gaps = sorted(ref_pass - jack_pass) if scoreable else []  # ref shows it, Jack does not
    lines = ["# M5 side-by-side report", "", "| item | reference | jack | verdict |",
             "|---|---|---|---|"]
    for cid, _s, _n, est in CHECKLIST:
        if not est:
            lines.append(f"| {cid} | — | — | UNCOVERED (§7) |")
            continue
        r = "yes" if cid in ref_pass else "no"
        j = "yes" if cid in jack_pass else "no"
        if not scoreable:
            verdict = "INVALID (no capture)"
        else:
            verdict = "PARITY" if r == j else ("GAP" if cid in gaps else "jack-extra")
        lines.append(f"| {cid} | {r} | {j} | {verdict} |")
    who = "/".join(s for s, live in (("reference", ref_live), ("Jack", jack_live)) if not live)
    if not scoreable:
        lines += ["", f"**INVALID — not scoreable.** {who} capture did not render the main UI "
                  "(empty, or no composer `❯`). No `no/no` row may count as parity when a side "
                  "rendered nothing."]
    text = "\n".join(lines) + "\n"
    rc = 3 if not scoreable else (1 if gaps else 0)
    return text, rc, {"uncovered": uncovered, "gaps": gaps, "who": who}


def report_only(ref_file: str, jack_file: str, outfile: str) -> int:
    """Regenerate `outfile` from two committed capture files via the SAME code path as the live
    run. The committed report is a GENERATED artifact: CI regenerates it and fails on drift, so a
    hand-written report.md (which bypasses the scorer — it happened once) can no longer survive."""
    def read(p):
        return open(p, encoding="utf-8", errors="replace").read() if os.path.exists(p) else ""
    text, rc, meta = build_report(read(ref_file), read(jack_file))
    os.makedirs(os.path.dirname(os.path.abspath(outfile)), exist_ok=True)
    open(outfile, "w").write(text)
    print(f"report-only: wrote {outfile} (rc={rc}, uncovered={len(meta['uncovered'])})")
    return 0  # writing the honest report succeeds; drift is judged by `git diff` in CI


def main() -> int:
    ap = argparse.ArgumentParser(description="M5 side-by-side usability harness (#78)")
    ap.add_argument("--self-test", action="store_true", help="check the checklist against the spec text")
    ap.add_argument("--run", action="store_true", help="run the live side-by-side")
    ap.add_argument("--ref-cmd", help="command that launches the reference TUI (e.g. 'node <tree>/dist/cli.mjs')")
    ap.add_argument("--jack", help="command that launches the Jack TUI (e.g. 'target/debug/jack')")
    ap.add_argument("--outdir", default="conformance/out/m5")
    ap.add_argument("--script", default=os.path.join(os.path.dirname(os.path.abspath(__file__)),
                                                     "m5_script.txt"))
    ap.add_argument("--report-only", action="store_true",
                    help="regenerate a report from committed captures (no PTY); for the CI drift check")
    ap.add_argument("--ref-screen", help="with --report-only: the reference capture file")
    ap.add_argument("--jack-screen", help="with --report-only: the Jack capture file")
    ap.add_argument("--outfile", help="with --report-only: where to write report.md")
    ap.add_argument("--check-turn", nargs=2, metavar=("RENDERED", "EXPECTED"),
                    help="#186: fail if the rendered turn (file) is a strict prefix of the "
                         "transcript's text (file) — i.e. the TUI dropped the turn's tail")
    a = ap.parse_args()

    if a.self_test:
        return self_test()
    if a.check_turn:
        rendered = open(a.check_turn[0], encoding="utf-8", errors="replace").read()
        expected = open(a.check_turn[1], encoding="utf-8", errors="replace").read()
        if turn_is_truncated(rendered, expected):
            print("FAIL: the rendered turn is a strict PREFIX of the transcript's text (#186) — "
                  "the TUI dropped the turn's tail.", file=sys.stderr)
            return 1
        print("OK: the turn rendered whole — not a prefix of the transcript's text (#186).")
        return 0
    if a.report_only:
        if not (a.ref_screen and a.jack_screen and a.outfile):
            ap.error("--report-only needs --ref-screen, --jack-screen and --outfile")
        return report_only(a.ref_screen, a.jack_screen, a.outfile)
    if a.run:
        if not (a.ref_cmd and a.jack):
            ap.error("--run needs --ref-cmd and --jack")
        script = read_script(a.script)
        return run(a.ref_cmd, a.jack, a.outdir, script)
    ap.print_help()
    return 2


def read_script(path: str) -> dict:
    """The keystroke script: a tiny `key: value` file (input, seconds, permission_mode)."""
    s = {"input": "", "seconds": 30, "permission_mode": ""}
    try:
        for line in open(path, encoding="utf-8"):
            line = line.strip()
            if not line or line.startswith("#") or "=" not in line:
                continue
            k, v = line.split("=", 1)
            s[k.strip()] = int(v) if k.strip() == "seconds" else v.strip()
    except FileNotFoundError:
        pass
    return s


if __name__ == "__main__":
    sys.exit(main())
