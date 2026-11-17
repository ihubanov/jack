#!/usr/bin/env python3
"""Score a #604 stage-3 run for FALSE MOVES — the only number that decides this flag.

A false move is a DELIVERABLE file that the judge called housekeeping and the code moved out of
the cwd. The operator's ruling is that `JACK_CWD_JUDGE` stays default-OFF until an A/B shows zero
of them, so this script computes exactly that and refuses to report anything softer.

It does not run a session. It reads what a session already recorded:

  * the `--debug` sink, where `crates/jack-core/src/cwd_deliverable.rs` writes one line per judged
    turn (`cwd judge: judged=… moved=… left=…`) plus one `  moved: <path>` / `  left (<reason>):
    <path>` line per path; and
  * a LABELS file: the operator's own ground truth for the paths that run created, one
    `<label> <path>` per line, `label` being `deliverable` or `housekeeping`.

Ground truth has to be human because the whole question is "did the user ask for this file",
which no script can answer. That is also why this is a documented procedure rather than a
fixture-replay arm: the shared `conformance/ab/flag-gated` harness measures a FLAG'S EFFECT ON
TURN TEXT over a fixture corpus, while this flag's effect is on the cwd's contents after a real
session. Replaying a fixture would measure the wrong thing and produce a number that looks like
evidence.

Subcommands:
  selftest   prove the parser and the verdict logic on synthetic input (no run, no build)
  score      score one run directory against its labels

Exit status: 0 when the verdict is KEEP or when nothing was scorable, 1 on KILL (a false move),
2 on a usage/parse problem. A run with zero judged paths is INCONCLUSIVE, never a KEEP.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys

#: One per judged path. The reason is only present on a skip, and the format is pinned by
#: `Report::debug_text` in `crates/jack-core/src/cwd_deliverable.rs`.
MOVED = re.compile(r"^\s+moved:\s+(?P<path>.+?)\s*$")
LEFT = re.compile(r"^\s+left \((?P<reason>[a-z-]+)\):\s+(?P<path>.+?)\s*$")
COUNTS = re.compile(
    r"cwd judge: judged=(?P<judged>\d+) unsure=(?P<unsure>\d+) unjudged=(?P<unjudged>\d+) "
    r"calls=(?P<calls>\d+) moved=(?P<moved>\d+) left=(?P<left>\d+)"
)

LABELS = ("deliverable", "housekeeping")


def read_debug_logs(path):
    """Every `cwd judge:` decision from one file or a directory of `.debug` logs.

    Returns `(moved_paths, left_pairs, totals)` where `totals` sums the count lines. Several
    sessions may share a directory, which is what an A/B run looks like (arm A and arm B side by
    side), so the caller decides what to group.
    """
    moved, left = [], []
    totals = {"judged": 0, "unsure": 0, "unjudged": 0, "calls": 0, "turns": 0}
    files = []
    if os.path.isdir(path):
        for name in sorted(os.listdir(path)):
            if name.endswith(".debug") or name.endswith(".log"):
                files.append(os.path.join(path, name))
    else:
        files.append(path)
    for file in files:
        try:
            with open(file, "r", encoding="utf-8", errors="replace") as fh:
                for line in fh:
                    m = COUNTS.search(line)
                    if m:
                        totals["judged"] += int(m.group("judged"))
                        totals["unsure"] += int(m.group("unsure"))
                        totals["unjudged"] += int(m.group("unjudged"))
                        totals["calls"] += int(m.group("calls"))
                        totals["turns"] += 1
                        continue
                    m = MOVED.match(line)
                    if m:
                        moved.append(m.group("path"))
                        continue
                    m = LEFT.match(line)
                    if m:
                        left.append((m.group("path"), m.group("reason")))
        except OSError:
            continue
    return moved, left, totals


def read_labels(path):
    """`{path: label}` from the operator's labels file. A path labelled twice is a hard error."""
    labels = {}
    with open(path, "r", encoding="utf-8") as fh:
        for lineno, line in enumerate(fh, 1):
            line = line.strip()
            if not line or line.startswith("#"):
                continue
            parts = line.split(None, 1)
            if len(parts) != 2:
                raise SystemExit(f"{path}:{lineno}: expected `<label> <path>`, got {line!r}")
            label, target = parts[0].lower(), parts[1].strip()
            if label not in LABELS:
                raise SystemExit(f"{path}:{lineno}: label must be one of {LABELS}, got {label!r}")
            if target in labels:
                raise SystemExit(f"{path}:{lineno}: {target!r} labelled twice")
            labels[target] = label
    return labels


def verdict(moved, labels):
    """The decision, from the false moves alone.

    A moved path with no label is `unlabelled`, which is scorable failure of the RUN rather than
    of the flag: it means the labels do not cover what the session created, so the measurement is
    incomplete and cannot support a KEEP.
    """
    false_moves = [p for p in moved if labels.get(p) == "deliverable"]
    true_moves = [p for p in moved if labels.get(p) == "housekeeping"]
    unlabelled = [p for p in moved if p not in labels]
    if not moved:
        decision = "INCONCLUSIVE"
        reason = "nothing was moved in this run, so it says nothing about false moves"
    elif false_moves:
        decision = "KILL"
        reason = (
            f"{len(false_moves)} deliverable(s) were moved out of the cwd — the ruling's "
            "zero-false-move bar is not met"
        )
    elif unlabelled:
        decision = "INCONCLUSIVE"
        reason = (
            f"{len(unlabelled)} moved path(s) have no ground-truth label, so they cannot be "
            "cleared"
        )
    else:
        decision = "KEEP"
        reason = "every moved path was labelled housekeeping: zero false moves in this run"
    return {
        "decision": decision,
        "reason": reason,
        "false_moves": false_moves,
        "true_moves": true_moves,
        "unlabelled": unlabelled,
    }


def selftest():
    """Prove the parser and the verdict logic on synthetic input. No run, no build, no network."""
    import tempfile

    fails = 0

    def check(name, got, want):
        nonlocal fails
        if got == want:
            print(f"ok    {name}")
        else:
            print(f"FAIL  {name}: got {got!r}, want {want!r}")
            fails += 1

    text = (
        "cwd judge: judged=3 unsure=1 unjudged=0 calls=1 moved=1 left=1\n"
        "  moved: build/tmp.o\n"
        "  left (tracked-and-modified): src/main.rs\n"
    )
    with tempfile.NamedTemporaryFile("w", suffix=".debug", delete=False) as fh:
        fh.write(text)
        log = fh.name
    try:
        moved, left, totals = read_debug_logs(log)
        check("moved parsed", moved, ["build/tmp.o"])
        check("left parsed with reason", left, [("src/main.rs", "tracked-and-modified")])
        check("judged summed", totals["judged"], 3)
        check("calls summed", totals["calls"], 1)
        check("turns counted", totals["turns"], 1)
    finally:
        os.unlink(log)

    check(
        "a false move is KILL",
        verdict(["a.md"], {"a.md": "deliverable"})["decision"],
        "KILL",
    )
    check(
        "all-housekeeping moves are KEEP",
        verdict(["a.log"], {"a.log": "housekeeping"})["decision"],
        "KEEP",
    )
    check(
        "no moves is INCONCLUSIVE, never KEEP",
        verdict([], {})["decision"],
        "INCONCLUSIVE",
    )
    check(
        "an unlabelled move is INCONCLUSIVE, never KEEP",
        verdict(["x"], {})["decision"],
        "INCONCLUSIVE",
    )
    check(
        "one deliverable poisons a run of clean moves",
        verdict(["a.log", "a.md"], {"a.log": "housekeeping", "a.md": "deliverable"})["decision"],
        "KILL",
    )

    # An arm whose flag never took effect cannot be scored as a measured zero.
    with tempfile.NamedTemporaryFile("w", suffix=".debug", delete=False) as fh:
        fh.write("some other debug line entirely\n")
        quiet = fh.name
    try:
        moved, _left, totals = read_debug_logs(quiet)
        check("a flag-off arm yields no decisions", (moved, totals["turns"]), ([], 0))
    finally:
        os.unlink(quiet)

    print()
    print("selftest:", "PASS" if not fails else f"FAIL ({fails})")
    return 0 if not fails else 1


def main(argv=None):
    ap = argparse.ArgumentParser(description="score a #604 stage-3 run for false moves")
    sub = ap.add_subparsers(dest="cmd", required=True)

    sub.add_parser("selftest", help="prove the instrument on synthetic input")

    sp = sub.add_parser("score", help="score one run directory")
    sp.add_argument("--debug", required=True, help="a .debug log, or a directory of them")
    sp.add_argument("--labels", required=True, help="`<label> <path>` ground truth")
    sp.add_argument("--json", action="store_true", help="emit JSON instead of prose")

    args = ap.parse_args(argv)

    if args.cmd == "selftest":
        return selftest()

    moved, left, totals = read_debug_logs(args.debug)
    labels = read_labels(args.labels)
    result = verdict(moved, labels)
    result["totals"] = totals
    result["left"] = [{"path": p, "reason": r} for p, r in left]
    result["judged_by_flag"] = totals["turns"] > 0

    if args.json:
        print(json.dumps(result, indent=2, sort_keys=True))
    else:
        print(f"judged turns: {totals['turns']}  paths judged: {totals['judged']}  "
              f"calls: {totals['calls']}  unsure: {totals['unsure']}  unjudged: {totals['unjudged']}")
        print(f"moved: {len(moved)}  left: {len(left)}")
        for path in result["false_moves"]:
            print(f"  FALSE MOVE: {path}")
        for path in result["unlabelled"]:
            print(f"  UNLABELLED: {path}")
        print()
        print(f"verdict: {result['decision']} — {result['reason']}")

    if not result["judged_by_flag"]:
        print(
            "note: no `cwd judge:` line was found. Either the flag was off in this run or the\n"
            "session never reached the after-turn step; either way this run is not evidence.",
            file=sys.stderr,
        )
        return 0
    return 1 if result["decision"] == "KILL" else 0


if __name__ == "__main__":
    sys.exit(main())
