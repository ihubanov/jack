#!/usr/bin/env python3
"""Provenance IP / clean-room gate (#98).

Fails if any provenance row's *basis* is the reference **source tree**, rather than an
observation of the RUNNING reference (or Jack's own design/tests, or the separate
`herdr-web` consumer spec). This is the check that gates open-sourcing: a row that
transcribes reference source is a license/IP defect.

Scans, for each data row (a line beginning ``| 20``), the **"Established by"** column
(3rd) of every ``docs/provenance/<area>/<issue>-<slug>.md`` fragment, and the same
column-free text of every ``docs/spec/**/*.md`` page.

Exit: 0 = clean; 1 = at least one row FLAGS. ``--self-test`` plants a bad row in a
scratch copy and proves the scan catches it (a clean result must be distinguishable
from a scan that matches nothing).

Stdlib only. No network, no Cargo.
"""
import os
import re
import shutil
import subprocess
import sys
import tempfile

# A row's basis FLAGS if it grounds the claim in the reference SOURCE tree.
FLAG = re.compile(
    r"claude-local/(src|tools|crates|dist|Cargo\.toml|package\.json)\b"  # a path into the tree
    r"|read the (reference|claude-local)\s+source"                       # explicit reading
    r"|reference source tree"
    r"|from the (reference )?source\b"
    r"|src/ink/",
    re.I,
)
# Clean-room attestations that must NOT flag (negations are the opposite of a citation).
NEG = re.compile(
    r"no reference source|never (from|by|read)|not the `?claude-local`? reference tree|"
    r"without reading|not from the reference",
    re.I,
)

PROV_GLOB = os.path.join("docs", "provenance")


def _rows(root):
    """Yield (path, lineno, behavior, basis) for each data row under root."""
    prov = os.path.join(root, PROV_GLOB)
    if not os.path.isdir(prov):
        return
    for area in sorted(os.listdir(prov)):
        d = os.path.join(prov, area)
        if not os.path.isdir(d):
            continue
        for fn in sorted(os.listdir(d)):
            if not fn.endswith(".md"):
                continue
            path = os.path.join(d, fn)
            with open(path, encoding="utf-8") as fh:
                for i, line in enumerate(fh, 1):
                    if not line.startswith("| 20"):
                        continue
                    cols = [c.strip() for c in line.strip().strip("|").split("|")]
                    if len(cols) < 3:
                        continue
                    yield path, i, cols[1], cols[2]


def scan(root):
    flags = []
    for path, i, behavior, basis in _rows(root):
        if FLAG.search(basis) and not NEG.search(basis):
            flags.append((path, i, behavior, basis))
    return flags


def _spec_flags(root):
    flags = []
    for base, _dirs, files in os.walk(os.path.join(root, "docs", "spec")):
        for fn in files:
            if not fn.endswith(".md"):
                continue
            path = os.path.join(base, fn)
            with open(path, encoding="utf-8") as fh:
                for i, line in enumerate(fh, 1):
                    if FLAG.search(line) and not NEG.search(line):
                        flags.append((path, i, line.strip()[:80], line.strip()))
    return flags


COVERAGE = """
COVERAGE — this gate checks ONLY that no provenance row / spec line rests on the
reference SOURCE tree. It does NOT cover, and a green result must not be read as
covering:
  * the recon inventories (built by reading the reference in M0) — must never appear
    in docs/spec; a containment check is separate;
  * secrets / redaction in the fixtures (captures must carry no credentials, keys,
    hostnames);
  * third-party copyrighted material embedded in captured fixtures (e.g. page bodies);
  * the licence decision for the corpus itself (see M8 / #101).
Those are the residual actions listed in docs/provenance-corpus-audit.md.
""".rstrip()


def _report(flags, spec_flags):
    total = sum(1 for _ in _rows(".")) if os.path.isdir(PROV_GLOB) else 0
    if flags or spec_flags:
        for path, i, beh, basis in flags + spec_flags:
            print(f"FLAG {path}:{i}")
            print(f"     basis: {basis}")
        print(f"\nFAIL: {len(flags) + len(spec_flags)} row(s) cite the reference source tree.")
        return 1
    print(f"OK: 0 rows cite the reference source tree (scanned {total} provenance rows "
          f"+ all docs/spec pages).")
    print(COVERAGE)
    return 0


def self_test():
    """Prove the GATE CAN FAIL: run the *script* (exit code, like the m6 gate's negatives)
    over a scratch copy that is (1) clean -> exit 0, (2) planted with a reference-source row
    -> exit NON-ZERO, (3) planted with a clean-room negation -> exit 0. Without (2) a clean
    169-of-169 result is indistinguishable from a scan whose pattern never matches."""
    here = os.path.abspath(__file__)                                    # .../conformance/gates/ip-provenance/scan.py
    root = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(here))))
    tmp = tempfile.mkdtemp(prefix="ip-gate-")

    def rc(path):
        return subprocess.run([sys.executable, here, path],
                              capture_output=True, text=True).returncode

    try:
        shutil.copytree(os.path.join(root, "docs", "provenance"),
                        os.path.join(tmp, "docs", "provenance"))
        victim = None
        for a in sorted(os.listdir(os.path.join(tmp, "docs", "provenance"))):
            d = os.path.join(tmp, "docs", "provenance", a)
            if os.path.isdir(d):
                victim = os.path.join(d, "999-selftest.md")
                break
        # (1) clean corpus -> exit 0 (the scan is not over-broad)
        if rc(tmp) != 0:
            print("SELF-TEST FAIL: clean corpus exited non-zero (scan is over-broad).")
            return 1
        # (2) planted reference-source row -> exit NON-ZERO (the gate CAN fail)
        with open(victim, "w", encoding="utf-8") as fh:
            fh.write("| 2026-01-01 | planted bad row | read the reference source "
                     "`claude-local/src/foo.ts` to establish this | §0 | — |\n")
        if rc(tmp) == 0:
            print("SELF-TEST FAIL: planted reference-source row did NOT exit non-zero.")
            return 1
        # (3) clean-room negation -> exit 0 (attestations are not citations)
        with open(victim, "w", encoding="utf-8") as fh:
            fh.write("| 2026-01-01 | attestation row | observed by running the reference; "
                     "no reference source read | §0 | — |\n")
        if rc(tmp) != 0:
            print("SELF-TEST FAIL: a clean-room negation row exited non-zero.")
            return 1
        print("SELF-TEST PASS: clean corpus exit 0; planted reference-source row exit "
              "NON-ZERO; clean-room negation exit 0.")
        return 0
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def main(argv):
    if "--self-test" in argv:
        return self_test()
    args = [a for a in argv[1:] if not a.startswith("-")]
    root = args[0] if args else "."
    os.chdir(root)
    flags = scan(".")
    spec = _spec_flags(".")
    return _report(flags, spec)


if __name__ == "__main__":
    sys.exit(main(sys.argv))
