#!/usr/bin/env python3
"""Task-board gate (#175; re-based by #436). Stdlib only; no Cargo, no network.

#436 (operator ruling, 2026-11-02) made Jack's task store local; the task tools are served by
`jack-tasks::LocalTaskStore`. This gate's load-bearing checks are unchanged for the pieces that
remain: the **legacy view + journal** must keep the #175 DIRECTION (the source wins on any
disagreement), and the crate must have **no delete path**. The on-disk shape is not checked (a
second store would pass it happily).

  check.py --dump FILE       # validate a `jack --dump-tasks --json` payload (view agrees with source)
  check.py --sage-wins A B   # A = raw rows JSON, B = view rows JSON; exit 1 unless the source wins
  check.py --no-delete SRC   # scan a crate source file (non-test code) for a delete/cleanup verb
  check.py --self-test       # prove EVERY check goes RED when it should (plan §6.4.1)

A check only ever seen to pass is a claim, not a gate. `--self-test` makes each RED reachable by
perturbing exactly what the check compares against.
"""
import argparse
import json
import re
import sys

# A board verb that takes a task away. "dropped" is a STATUS (kept in the record); a delete is not.
FORBIDDEN = ["delete", "remove", "prune", "forget", "purge", "wipe", "retain"]


def _rows(value):
    """Accept a list of rows, or an object carrying `sage`/`view`."""
    if isinstance(value, list):
        return value
    if isinstance(value, dict):
        return value
    raise ValueError("expected a JSON array of rows or an object with sage/view")


def check_sage_wins(sage, view):
    """Return violations. SAGE is authoritative: for every task SAGE knows, the view MUST show the
    same status and MUST NOT mark it pending; a view row absent from SAGE MUST be pending."""
    violations = []
    v = {r.get("id"): r for r in view}
    sage_ids = {s.get("id") for s in sage}
    for s in sage:
        r = v.get(s.get("id"))
        if r is None:
            violations.append(
                f"{s.get('id')}: missing from the view — SAGE knows it, the view dropped it"
            )
            continue
        if r.get("pending"):
            violations.append(
                f"{s.get('id')}: a SAGE-known task shown as pending (view claims authority over SAGE)"
            )
        if r.get("status") != s.get("status"):
            violations.append(
                f"{s.get('id')}: view says {r.get('status')!r} but SAGE says {s.get('status')!r} — the local record WON"
            )
    for r in view:
        if r.get("id") not in sage_ids and not r.get("pending"):
            violations.append(
                f"{r.get('id')}: a row absent from SAGE shown as authoritative (not pending) — a second store"
            )
    return violations


def _mask_comments(text):
    """Blank out `//` and `/* */` comments, preserving newlines so line numbers stay accurate. A
    delete path is executable code; prose that NAMES the rule (e.g. a doc comment saying "No delete
    path") is not a violation."""
    text = re.sub(
        r"/\*.*?\*/",
        lambda m: re.sub(r"[^\n]", " ", m.group(0)),
        text,
        flags=re.S,
    )
    return re.sub(r"//[^\n]*", lambda m: " " * len(m.group(0)), text)


def check_no_delete(source_text):
    """Return forbidden verbs found in the crate's production CODE (comments and the tests module
    excluded). A delete path is a ruling violation wherever it lives."""
    cut = source_text.find("#[cfg(test)]")
    code = source_text[:cut] if cut != -1 else source_text
    code = _mask_comments(code)
    hits = []
    for word in FORBIDDEN:
        # Prefix match on a word boundary: catches `delete`, `delete_task`, `deleted`, `removes`.
        for m in re.finditer(r"\b" + re.escape(word), code, re.IGNORECASE):
            line = code.count("\n", 0, m.start()) + 1
            hits.append(f"{word} (line {line})")
    return hits


def _self_test():
    failed = False

    # --- SAGE-wins: the direction under test ------------------------------------------------
    sage = [{"id": "t1", "status": "in_progress"}]
    good_view = [
        {"id": "t1", "status": "in_progress", "pending": False},
        {"id": "idem-x", "status": "planned", "pending": True},
    ]
    cases = [
        ("faithful view (SAGE wins)", sage, good_view, False),
        (
            "local journal WON (view=done vs SAGE=in_progress)",
            sage,
            [{"id": "t1", "status": "done", "pending": False}],
            True,
        ),
        ("SAGE task dropped from the view", sage, [], True),
        (
            "SAGE task marked pending (view claims authority)",
            sage,
            [{"id": "t1", "status": "in_progress", "pending": True}],
            True,
        ),
        (
            "journal-only row shown authoritative",
            sage,
            [
                {"id": "t1", "status": "in_progress", "pending": False},
                {"id": "idem-x", "status": "planned", "pending": False},
            ],
            True,
        ),
    ]
    for label, s, v, want in cases:
        got = bool(check_sage_wins(s, v))
        verdict = "ok" if got == want else "MISMATCH"
        if got != want:
            failed = True
        print(
            f"[self-test] sage-wins: {label:52s} -> {'RED' if got else 'GREEN':5s} "
            f"(want {'RED' if want else 'GREEN'}) {verdict}"
        )

    # --- no-delete: a clean source is GREEN; a planted verb is RED --------------------------
    clean = "pub fn advance(id: &str, status: &str) { /* status only */ }\n"
    planted = "pub fn delete_task(id: &str) {}\n"
    if check_no_delete(clean):
        print("[self-test] no-delete: clean source flagged — MISMATCH")
        failed = True
    else:
        print("[self-test] no-delete: clean source -> GREEN (ok)")
    hits = check_no_delete(planted)
    if not hits:
        print("[self-test] no-delete: planted `delete_task` NOT flagged — MISMATCH")
        failed = True
    else:
        print(f"[self-test] no-delete: planted verb -> RED ({hits}) (ok)")

    if failed:
        print("[self-test] FAIL: a check did not go RED when it should")
        return 1
    print("[self-test] PASS: every check GREEN when it should be, RED when it should be")
    return 0


def main():
    ap = argparse.ArgumentParser(description="Jack task-board gate (#175)")
    g = ap.add_mutually_exclusive_group(required=True)
    g.add_argument("--dump", metavar="FILE", help="a `jack --dump-tasks --json` payload")
    g.add_argument(
        "--sage-wins",
        nargs=2,
        metavar=("SAGE", "VIEW"),
        help="two JSON files: raw SAGE rows and the resolved view rows",
    )
    g.add_argument(
        "--no-delete", metavar="SRC", help="a crate source file to scan for delete verbs"
    )
    g.add_argument("--self-test", action="store_true", help="prove every check distinguishes")
    args = ap.parse_args()

    if args.self_test:
        return _self_test()

    if args.no_delete:
        try:
            text = open(args.no_delete, encoding="utf-8").read()
        except OSError as err:
            print(f"FAIL: cannot read {args.no_delete}: {err}")
            return 1
        hits = check_no_delete(text)
        if hits:
            print(f"FAIL: {args.no_delete} carries a forbidden board verb in production code:")
            for h in hits:
                print(f"  {h}")
            return 1
        print(f"ok: {args.no_delete} has no delete/cleanup verb in production code")
        return 0

    if args.sage_wins:
        try:
            sage = _rows(json.load(open(args.sage_wins[0])))
            view = _rows(json.load(open(args.sage_wins[1])))
        except (OSError, ValueError, json.JSONDecodeError) as err:
            print(f"FAIL: cannot read the JSON inputs: {err}")
            return 1
    else:  # --dump
        try:
            payload = json.load(open(args.dump))
        except (OSError, json.JSONDecodeError) as err:
            print(f"FAIL: cannot read {args.dump}: {err}")
            return 1
        if not isinstance(payload, dict) or "sage" not in payload or "view" not in payload:
            print("FAIL: --dump payload must carry both `sage` and `view` arrays")
            return 1
        sage = _rows(payload.get("sage"))
        view = _rows(payload.get("view"))

    violations = check_sage_wins(sage, view)
    if violations:
        print(
            f"FAIL: SAGE did not win on {len(violations)} point(s) — the board is not SAGE-authoritative:"
        )
        for v in violations:
            print(f"  {v}")
        return 1
    print(
        f"ok: SAGE wins — the view agrees with SAGE on all {len(sage)} SAGE-known task(s); "
        f"{sum(1 for r in view if r.get('pending'))} journal-only row(s) marked pending"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
