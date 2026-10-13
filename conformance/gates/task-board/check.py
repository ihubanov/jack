#!/usr/bin/env python3
"""Task-board gate (#175). Stdlib only; no Cargo, no network.

The reference's board shape (docs/spec/core/task-board.md) is: one directory per entry under
``<config-home>/tasks``, each with a ``.lock`` that is ALWAYS 0 bytes and a ``.highwatermark``
that is a bare ASCII decimal integer with NO trailing newline and no leading zeros. That shape is
the observer's claim; this gate is the machine check of it, over either an on-disk board or the
shipped binary's round trip.

  check.py --board DIR                 # validate an on-disk board; exit 1 on any violation
  check.py --jack PATH                 # run `jack --tasks-roundtrip --json`; exit 1 unless ok
  check.py --self-test                 # prove the checker DISTINGUISHES good from bad boards

A missing board root is an EMPTY board (nothing written yet), not a violation. A violating board
is reported per-entry. The self-test is what makes this a gate and not a claim (plan §6.4.1): it
makes the RED reachable on demand by perturbing the shape the checker compares against.
"""
import argparse
import json
import os
import subprocess
import sys
import tempfile


def check_board(root):
    """Return (violations, entry_count). A missing root is an empty board, not a violation."""
    violations = []
    if not os.path.isdir(root):
        return violations, 0
    count = 0
    for name in sorted(os.listdir(root)):
        d = os.path.join(root, name)
        if not os.path.isdir(d):
            violations.append(f"{name}: not a directory")
            continue
        count += 1
        lock = os.path.join(d, ".lock")
        if not os.path.isfile(lock):
            violations.append(f"{name}: missing .lock")
        elif os.path.getsize(lock) != 0:
            violations.append(f"{name}: .lock is not empty ({os.path.getsize(lock)} bytes)")
        hwm = os.path.join(d, ".highwatermark")
        if os.path.exists(hwm):
            with open(hwm, "rb") as fh:
                data = fh.read()
            try:
                s = data.decode("ascii")
            except UnicodeDecodeError:
                violations.append(f"{name}: .highwatermark is not ASCII: {data!r}")
                continue
            # A bare decimal: every byte a digit (a trailing newline is therefore NOT a digit),
            # and non-canonical leading zeros rejected.
            if not s.isdigit():
                violations.append(f"{name}: .highwatermark is not a bare decimal integer: {data!r}")
            elif len(s) > 1 and s[0] == "0":
                violations.append(f"{name}: .highwatermark has a leading zero: {data!r}")
    return violations, count


def _write_entry(root, name, lock_bytes=b"", hwm=None):
    d = os.path.join(root, name)
    os.makedirs(d)
    with open(os.path.join(d, ".lock"), "wb") as fh:
        fh.write(lock_bytes)
    if hwm is not None:
        with open(os.path.join(d, ".highwatermark"), "wb") as fh:
            fh.write(hwm)


def self_test():
    """Prove the checker goes GREEN on a faithful board and RED on each violation. Exit 1 if the
    checker cannot distinguish (a check that cannot fail is not a gate)."""
    tmp = tempfile.mkdtemp(prefix="jack-taskboard-gate-")
    try:
        good = os.path.join(tmp, "good")
        _write_entry(good, "aaaaaaaa-0000-0000-0000-000000000001", hwm=b"1")
        _write_entry(good, "aaaaaaaa-0000-0000-0000-000000000015", hwm=b"15")
        _write_entry(good, "no-mark-entry")  # .lock only, no .highwatermark (observed §4)

        # A board whose entry has NO .highwatermark at all is still faithful (§4) — GREEN.
        _write_entry(os.path.join(tmp, "empty-mark"), "e")
        _write_entry(os.path.join(tmp, "badlock"), "e", lock_bytes=b"1234\n", hwm=b"9")
        _write_entry(os.path.join(tmp, "nl"), "e", hwm=b"9\n")
        _write_entry(os.path.join(tmp, "zero"), "e", hwm=b"007")
        _write_entry(os.path.join(tmp, "nan"), "e", hwm=b"x")

        cases = [
            ("good board", good, False),
            ("entry without a mark", os.path.join(tmp, "empty-mark"), False),
            ("non-empty .lock", os.path.join(tmp, "badlock"), True),
            ("mark with trailing newline", os.path.join(tmp, "nl"), True),
            ("mark with leading zero", os.path.join(tmp, "zero"), True),
            ("mark not a number", os.path.join(tmp, "nan"), True),
        ]

        failed = False
        for label, board, want_violation in cases:
            violations, _count = check_board(board)
            got_violation = bool(violations)
            outcome = "RED" if got_violation else "GREEN"
            expected = "RED" if want_violation else "GREEN"
            verdict = "ok" if got_violation == want_violation else "MISMATCH"
            if got_violation != want_violation:
                failed = True
            print(f"[self-test] {label:28s} -> {outcome:5s} (expected {expected}) {verdict}")
            for v in violations:
                print(f"              {v}")

        # The negative control the gate exists for: a faithful board MUST be GREEN.
        good_violations, good_count = check_board(good)
        if good_violations or good_count != 3:
            print(f"[self-test] FAIL: faithful board not GREEN/3 entries: {good_violations} ({good_count})")
            failed = True

        if failed:
            print("[self-test] FAIL: the checker could not distinguish a faithful board from a violating one")
            return 1
        print("[self-test] PASS: checker GREEN on a faithful board, RED on every violation")
        return 0
    finally:
        import shutil
        shutil.rmtree(tmp, ignore_errors=True)


def run_jack(path):
    """Run the shipped binary's board round trip and assert every step held."""
    try:
        out = subprocess.run(
            [path, "--tasks-roundtrip", "--json"],
            capture_output=True, text=True, timeout=60,
        )
    except (OSError, subprocess.TimeoutExpired) as err:
        print(f"FAIL: could not run {path} --tasks-roundtrip: {err}")
        return 1
    if out.returncode != 0:
        print(f"FAIL: {path} --tasks-roundtrip exited {out.returncode}")
        print(out.stdout)
        print(out.stderr)
        return 1
    try:
        payload = json.loads(out.stdout)
    except json.JSONDecodeError as err:
        print(f"FAIL: --tasks-roundtrip did not emit JSON: {err}\n{out.stdout}")
        return 1
    steps = payload.get("steps", [])
    if not payload.get("ok") or not steps or any(s.startswith("FAIL") for s in steps):
        print("FAIL: the round trip reported a failed invariant:")
        for s in steps:
            print(f"  {s}")
        return 1
    print(f"ok: {path} board round trip — {len(steps)} invariants held")
    for s in steps:
        print(f"  {s}")
    return 0


def main():
    ap = argparse.ArgumentParser(description="Jack task-board gate (#175)")
    g = ap.add_mutually_exclusive_group(required=True)
    g.add_argument("--board", metavar="DIR", help="validate an on-disk board directory")
    g.add_argument("--jack", metavar="PATH", help="run the shipped binary's board round trip")
    g.add_argument("--self-test", action="store_true", help="prove the checker distinguishes")
    args = ap.parse_args()

    if args.self_test:
        return self_test()

    if args.jack:
        return run_jack(args.jack)

    violations, count = check_board(args.board)
    if violations:
        print(f"FAIL: {args.board}: {len(violations)} violation(s) over {count} entr(ies)")
        for v in violations:
            print(f"  {v}")
        return 1
    print(f"ok: {args.board}: {count} entr(ies), all .lock empty, all .highwatermark canonical")
    return 0


if __name__ == "__main__":
    sys.exit(main())
