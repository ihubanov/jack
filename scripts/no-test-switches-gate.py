#!/usr/bin/env python3
"""#1027 — refuse a `JACK_<issue-number>_…` variable name anywhere under `crates/`.

WHY. Four merged changes each left a switch in the product that only fed a replay over sessions
collected on one machine (`JACK_1000_CORPUS`, `JACK_1000_OUT`, `JACK_929_CORPUS`, `JACK_939_CASES`,
`JACK_952_CORPUS`). Nothing reads them unless a developer runs the ignored row by hand with a corpus
she collected herself, yet each one stood in the public settings map as if it were a setting. The
product then advertises knobs an installer can set to no effect.

The rule is the NAME, because the name is what leaks: a switch named after the issue that prompted
it is a replay input by construction, and a generic one (`JACK_HTTP_TIMEOUT`) is taught here but
never enumerable. So a `JACK_<number>_` name under `crates/` is RED, and the fix is to keep the
replay — and its name — outside the repository, with the counts it produced in the PR text.

The one sentence a RED prints is the rule, so the author does not have to find this file to learn
what to do instead.

Usage:
  scripts/no-test-switches-gate.py               # PASS(0) / FAIL(1)
  scripts/no-test-switches-gate.py --self-test   # prove RED is reachable, then run the real check
  scripts/no-test-switches-gate.py --root DIR    # judge DIR instead of this checkout
"""
from __future__ import annotations

import argparse
import pathlib
import re
import sys
import tempfile

# `JACK_` then a run of digits, then an underscore: `JACK_1000_CORPUS` yes, `JACK_SAGE_URL` no.
# Anchored at both ends on a word boundary so `XJACK_1_A` and `JACK_1_A_` both read sensibly.
NAME_RE = re.compile(r"(?<![A-Z0-9_])JACK_[0-9]+_[A-Z0-9_]*(?![A-Z0-9_])")

WHY = (
    "a JACK_<issue-number>_ name is a replay switch: it reads a corpus collected on one machine "
    "rather than a setting an installer can set — keep the replay and its name outside the "
    "repository, and put the counts it gave in the PR text"
)


def findings(root: pathlib.Path) -> list[tuple[str, int, str]]:
    """(path, line number, the matched name) for every hit under crates/, sorted."""
    out = []
    crates = root / "crates"
    for path in sorted(crates.rglob("*")):
        if not path.is_file():
            continue
        try:
            text = path.read_text(errors="replace")
        except OSError:
            continue
        for number, line in enumerate(text.split("\n"), start=1):
            for match in NAME_RE.finditer(line):
                out.append((str(path.relative_to(root)), number, match.group(0)))
    return out


def judge(root: pathlib.Path) -> int:
    hits = findings(root)
    if not hits:
        print("no-test-switches: no JACK_<number>_ name under crates/")
        return 0
    print(f"no-test-switches: {len(hits)} hit(s) — {WHY}", file=sys.stderr)
    for path, number, name in hits:
        print(f"{path}:{number}: {name} — {WHY}", file=sys.stderr)
    return 1


def self_test() -> int:
    """A synthetic tree with one invented name must RED, and a clean one must GREEN."""
    with tempfile.TemporaryDirectory() as tmp:
        root = pathlib.Path(tmp)
        (root / "crates" / "jack-x" / "src").mkdir(parents=True)
        sample = root / "crates" / "jack-x" / "src" / "sample.rs"
        clean = 'pub const A: &str = "JACK_SAGE_URL";\n'
        dirty = clean + 'pub const B: &str = "JACK_4242_CORPUS";\n'
        sample.write_text(clean)
        if judge(root) != 0:
            print("SELFTEST FAILED: a clean tree did not pass", file=sys.stderr)
            return 1
        sample.write_text(dirty)
        if judge(root) != 1:
            print("SELFTEST FAILED: the invented name did not RED", file=sys.stderr)
            return 1
    print("self-test: clean tree passed, invented name reddened")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(add_help=True)
    parser.add_argument("--root", default=str(pathlib.Path(__file__).resolve().parent.parent))
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    root = pathlib.Path(args.root).resolve()
    if not (root / "crates").is_dir():
        print(f"no-test-switches: no crates/ under {root}", file=sys.stderr)
        return 2
    if args.self_test:
        rc = self_test()
        if rc != 0:
            return rc
    return judge(root)


if __name__ == "__main__":
    sys.exit(main())
