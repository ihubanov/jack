#!/usr/bin/env python3
"""Fail when a curated behavioural feature switch has no test that exercises it.

Every non-`never` row in ops/feature-switches.tsv names a switch the code reads to change
behaviour. This gate requires its name to appear in a test file under crates/ (a path with
a `tests/` directory component, or a `.rs` carrying `#[cfg(test)]`), so a switch cannot
ship unexercised. `never` rows are operator/value knobs (API keys, paths, build metadata)
and are out of scope.

A switch that is genuinely unexercised today may be declared in
ops/switch-coverage-known-gaps.txt, one switch per line (`#` comments allowed). A
declaration is RED the moment the switch becomes covered, so the gap cannot rot, and a
declaration naming a switch that is not a curated behavioural switch is RED as stale.

Usage:
  ops/switch-coverage-gate.py               # PASS(0) / FAIL(1)
  ops/switch-coverage-gate.py --self-test   # prove REDs reachable over a green baseline
  ops/switch-coverage-gate.py --root DIR    # judge DIR instead of the repo root
"""
import argparse
import contextlib
import io
import pathlib
import re
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
TSV = "ops/feature-switches.tsv"
GAPS = "ops/switch-coverage-known-gaps.txt"
BEHAVIOURAL = {"experimental", "proven", "ab-arm"}
TOKEN_RE = re.compile(r"(?<![A-Z0-9_])(JACK_[A-Z0-9_]+)(?![A-Z0-9_])")


def behavioural_switches(root):
    """Curated switches whose state is behavioural (not `never`)."""
    path = root / TSV
    if not path.is_file():
        return None
    out = []
    for line in path.read_text().splitlines():
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        parts = line.split("\t")
        name = parts[0].strip()
        state = parts[1].strip() if len(parts) > 1 else ""
        if name and state in BEHAVIOURAL:
            out.append(name)
    return out


def read_gaps(root):
    path = root / GAPS
    if not path.is_file():
        return set()
    out = set()
    for line in path.read_text().splitlines():
        line = line.split("#", 1)[0].strip()
        if line:
            out.add(line.split()[0])
    return out


def covered_switches(root):
    """Every JACK_* token mentioned by a test file under crates/."""
    found = set()
    crates = root / "crates"
    if not crates.is_dir():
        return found
    for path in crates.rglob("*.rs"):
        try:
            rel = path.relative_to(root)
            is_test_path = "tests" in rel.parts
            text = path.read_text(errors="replace")
        except OSError:
            continue
        if not is_test_path and "#[cfg(test)]" not in text:
            continue
        found.update(TOKEN_RE.findall(text))
    return found


def check(root):
    wanted = behavioural_switches(root)
    if wanted is None:
        print(f"missing {TSV}", file=sys.stderr)
        return 1
    if not wanted:
        print("no curated behavioural switches found — the gate would be vacuous", file=sys.stderr)
        return 1
    covered = covered_switches(root)
    gaps = read_gaps(root)
    fails = 0
    uncovered = [n for n in wanted if n not in covered]
    for name in uncovered:
        if name in gaps:
            continue
        print(
            f"switch {name} has no test — add a test that exercises it, "
            f"or declare it in {GAPS}",
            file=sys.stderr,
        )
        fails += 1
    for name in sorted(gaps):
        if name not in wanted:
            print(f"{GAPS}: {name} is not a curated behavioural switch (stale declaration)", file=sys.stderr)
            fails += 1
        elif name in covered:
            print(f"{GAPS}: {name} is covered now — remove the stale declaration", file=sys.stderr)
            fails += 1
    if fails:
        print(f"switch-coverage gate: RED ({fails} issue(s))", file=sys.stderr)
        return 1
    print(
        f"switch-coverage gate: green ({len(wanted)} behavioural switch(es), "
        f"{len(covered & set(wanted))} covered, {len(uncovered)} declared gap(s))"
    )
    return 0


def self_test():
    with tempfile.TemporaryDirectory(prefix="switch-coverage-st.") as td:
        root = pathlib.Path(td)
        (root / "ops").mkdir(parents=True)
        src = root / "crates" / "demo" / "src"
        src.mkdir(parents=True)
        (root / TSV).write_text(
            "# switch\tstate\trecommended\tdefault\tevidence\tmeasurement\twhy\n"
            "JACK_ST_UNIT\texperimental\t\toff\tnone\t\ta test switch\n"
            "JACK_ST_PROVEN\tproven\t1\ton\tnone\t\ta proven switch\n"
            "JACK_ST_NEVER\tnever\t\tunset\tnone\t\ta value knob\n"
        )
        lib = src / "lib.rs"
        good = (
            "#[cfg(test)]\nmod tests {\n"
            "    #[test]\n    fn st() {\n"
            '        let _ = "JACK_ST_UNIT";\n'
            '        let _ = "JACK_ST_PROVEN";\n'
            "    }\n}\n"
        )
        lib.write_text(good)
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            rc = check(root)
        if rc != 0:
            print("self-test: green baseline is not green:\n" + err.getvalue(), file=sys.stderr)
            return 1

        # RED 1: a behavioural switch with no test.
        lib.write_text(good.replace('        let _ = "JACK_ST_PROVEN";\n', ""))
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            rc = check(root)
        if rc == 0 or "JACK_ST_PROVEN" not in err.getvalue():
            print("self-test: an uncovered switch stayed green (or did not name itself)", file=sys.stderr)
            return 1

        # RED 2: a declaration for a switch that is covered now.
        lib.write_text(good)
        (root / GAPS).write_text("JACK_ST_PROVEN\n")
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            rc = check(root)
        if rc == 0 or "JACK_ST_PROVEN" not in err.getvalue():
            print("self-test: a stale declaration stayed green", file=sys.stderr)
            return 1

        # RED 3: a declaration naming a switch that is not curated/behavioural.
        (root / GAPS).write_text("JACK_ST_NOT_A_SWITCH\n")
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            rc = check(root)
        if rc == 0 or "JACK_ST_NOT_A_SWITCH" not in err.getvalue():
            print("self-test: an unknown declaration stayed green", file=sys.stderr)
            return 1

        print(
            "self-test: green baseline; RED on an uncovered switch, "
            "a stale declaration and an unknown declaration"
        )
        return 0


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--root", default=str(ROOT))
    args = parser.parse_args()
    if args.self_test:
        return self_test()
    return check(pathlib.Path(args.root).resolve())


if __name__ == "__main__":
    sys.exit(main())
