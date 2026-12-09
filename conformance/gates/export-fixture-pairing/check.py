#!/usr/bin/env python3
"""Export/exclusion pairing gate (#897): a test may READ an excluded path only if it SKIPS when the
file is absent.

WHY. `ops/publish-exclude.txt` is pruned by `ops/publish-export.sh`, so every path on it is ABSENT
from the public export tree. A test that reads one of those paths with a bare `.expect()` therefore
passes on the internal repo and reds the hosted CI of the export — which is exactly what happened
(#897): `notebook_edit::the_description_is_the_captured_bytes` and
`websearch::a_captured_google_results_page_never_yields_a_redirect_in_the_result_list` failed the
first public PR run.

The exclusion list already drives the export prune and the ip-fixtures scanner's SKIP set. What it
did NOT drive was the reader side: nothing connected "this path never ships" to "this test reads
it". Two hand-kept lists drift, and the drift is the bug. So this gate derives BOTH halves: the
paths from the canonical list, the readers by scanning `crates/**/*.rs`.

THE RULE. A runtime read (`CARGO_MANIFEST_DIR` + a literal under an excluded prefix, or
`include_str!`/`include_bytes!` of one) must be FALLIBLE and report a skip:

    let Ok(raw) = std::fs::read_to_string(path) else {
        eprintln!("SKIP (#897): {path} is absent ... it did NOT pass vacuously");
        return;
    };

`include_str!` is also flagged, because an embed fails at COMPILE time in the export — a skip at
runtime is unreachable for it, so it needs its own handling (#304).

Usage: check.py [tree]   — default tree is the repo root.
       check.py --self-test — plant a violation, prove RED, restore, prove GREEN.
"""
import os
import re
import shutil
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(os.path.dirname(HERE)))

# How far past a `CARGO_MANIFEST_DIR` line the fixture literal may sit (the `concat!` is wrapped).
LOOKAHEAD = 4
# How far past the read the failure arm + SKIP must appear. Generous on purpose: the accepted
# `#304` helper in jack-provider puts the `match`, the arm and the multi-line SKIP over ~10 lines,
# and a window that clipped it would red a reader that is already correct.
GUARD_WINDOW = 16
# How far BEFORE the read to look, for the other legal spelling: the helper returns `Option` and
# the caller skips at the top of the test (`let Some(x) = helper() else { return }`) before it ever
# reaches the read. Bounded, so a skip at the top of a 400-line module is not credited to a read at
# the bottom.
GUARD_BEFORE = 8

LITERAL = re.compile(r'"([^"]*)"')
# The accepted guard: a FAILURE ARM following the read. Three spellings are evidenced in the tree
# and all are legal: `let Ok(x) = read(..) else { .. }`, a `match .. { Err(_) => .. }`, and the
# helper form `let Some(x) = helper() else { return }` where the HELPER reports the skip and the
# caller returns before it ever reaches the read. A bare `.expect(..)` has none of them.
FAILURE_ARM = re.compile(r"else\s*\{|Err\s*\(\w*\)\s*=>|!\s*[\w.]+\.(?:is_file|exists)\(\)")
# The reported skip. Searched ABOVE the read, because the helper form reports it in the helper and
# the caller only returns; `SKIP (#897)` and the older `SKIP (#304)` are the same marker shape.
SKIP_ANYWHERE = re.compile(r"SKIP \(#\d+\)")


def excluded_prefixes(root):
    """The canonical exclusion list, as prefixes. Comment/blank lines are not patterns."""
    list_path = os.path.join(root, "ops", "publish-exclude.txt")
    if not os.path.isfile(list_path):
        raise SystemExit(f"FATAL: missing canonical exclusion list: {list_path}")
    out = []
    with open(list_path, encoding="utf-8") as fh:
        for line in fh:
            line = line.strip()
            if not line or line.startswith("#"):
                continue
            if line.endswith("/"):
                line = line[:-1]
            out.append(line)
    if not out:
        raise SystemExit("FATAL: the exclusion list has no live entries")
    return out


def rel_of(raw):
    """Normalise a literal to a repo-relative path (`/../../conformance/x` -> `conformance/x`)."""
    p = raw.lstrip("/")
    while p.startswith("../"):
        p = p[3:]
    return p


def under_any(path, prefixes):
    return any(path == p or path.startswith(p + "/") for p in prefixes)


def scans(root):
    """Every Rust source file in the workspace crates."""
    crates = os.path.join(root, "crates")
    for base, _dirs, files in os.walk(crates):
        for name in files:
            if name.endswith(".rs"):
                yield os.path.join(base, name)


def findings_for(path, prefixes):
    """Yield (line_no, rel, how) for each read of an excluded path that is not guarded."""
    with open(path, encoding="utf-8", errors="replace") as fh:
        lines = fh.read().splitlines()
    for idx, line in enumerate(lines):
        hits = []
        if "CARGO_MANIFEST_DIR" in line:
            for ahead in lines[idx : idx + LOOKAHEAD + 1]:
                for lit in LITERAL.findall(ahead):
                    rel = rel_of(lit)
                    if rel and under_any(rel, prefixes):
                        hits.append((rel, "read"))
                        break
                if hits:
                    break
        for macro, how in (("include_str!", "embed"), ("include_bytes!", "embed")):
            if macro in line:
                for lit in LITERAL.findall(line):
                    rel = rel_of(lit)
                    if rel and under_any(rel, prefixes):
                        hits.append((rel, how))
        for rel, how in hits:
            # An EMBED only matters in a file that actually ships: `publish-exclude.txt` also
            # prunes whole integration-test files that embed an excluded path (lines 48-64). Those
            # are absent from the export, so their compile-time embed can never break it — the
            # export never compiles them. Reporting them would be noise, and a gate that cries
            # over paths that do not ship stops being read.
            if how == "embed":
                if not under_any(os.path.relpath(path, ROOT).replace(os.sep, "/"), prefixes):
                    yield idx + 1, rel, "embed"
                continue
            # A read is GUARDED when a failure arm sits near it AND the skip is reported somewhere
            # above it. Both halves are required, and both directions are searched, because the
            # tree spells the guard two ways round:
            #   * the read is fallible        — `let Ok(x) = read(..) else { eprintln!(SKIP..); }`
            #   * a helper returns `Option`   — the helper reports SKIP, its caller does
            #                                   `let Some(x) = helper() else { return }`
            # The second puts the arm well AFTER the read (in the caller) and the SKIP well BEFORE
            # it (in the helper), which is why neither half may be looked for in one direction only.
            window = "\n".join(
                lines[max(0, idx - GUARD_BEFORE) : idx + GUARD_WINDOW]
            )
            # The SKIP is searched in the WINDOW as well as above: in the fallible-read form the
            # arm and its SKIP both sit BELOW the read, in the helper form the SKIP sits above (in
            # the helper) and the arm below (in the caller). Either way both halves must be found.
            guarded = bool(FAILURE_ARM.search(window)) and (
                SKIP_ANYWHERE.search(window) is not None
                or SKIP_ANYWHERE.search("\n".join(lines[:idx])) is not None
            )
            if not guarded:
                yield idx + 1, rel, "read"


def run(root):
    prefixes = excluded_prefixes(root)
    found = []
    for path in scans(root):
        for line_no, rel, how in findings_for(path, prefixes):
            found.append((os.path.relpath(path, root), line_no, rel, how))
    for path, line_no, rel, how in found:
        if how == "embed":
            print(
                f"FAIL {path}:{line_no}: `include_str!/include_bytes!` of excluded `{rel}` — an "
                f"embed breaks the export at COMPILE time; read it at runtime instead"
            )
        else:
            print(
                f"FAIL {path}:{line_no}: reads excluded `{rel}` with no absent-file skip — add "
                f"`let Ok(x) = ... else {{ eprintln!(\"SKIP (#897): ...\"); return; }}`"
            )
    if found:
        print(f"export-fixture-pairing: {len(found)} unpaired reader(s) of excluded paths")
        return 1
    print("export-fixture-pairing: every reader of an excluded path skips when it is absent")
    return 0


def self_test():
    """Plant a bare read of an excluded path into an ISOLATED scratch tree; RED, then GREEN.

    The tree is built from scratch (one exclusion line, one crate) rather than copying the repo, so
    the verdict turns on the planted file alone and not on whatever else the real tree holds.
    """
    tmp = tempfile.mkdtemp(prefix="pairing-gate-")
    try:
        tree = os.path.join(tmp, "tree")
        os.makedirs(os.path.join(tree, "ops"))
        with open(os.path.join(tree, "ops", "publish-exclude.txt"), "w", encoding="utf-8") as fh:
            fh.write("# scratch list\nconformance/\n")
        src = os.path.join(tree, "crates", "jack-tools", "src")
        os.makedirs(src)
        planted = os.path.join(src, "zz_planted.rs")

        red = """
#[test]
fn planted_bare_read() {
    let raw = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../conformance/fixtures/tools/tools.json"
    ))
    .expect("capture present");
    assert!(!raw.is_empty());
}
"""
        with open(planted, "w", encoding="utf-8") as fh:
            fh.write(red)
        if run(tree) == 0:
            print("SELF-TEST FAIL: an unguarded read of an excluded path stayed GREEN")
            return 1

        green = """
#[test]
fn planted_guarded_read() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../conformance/fixtures/tools/tools.json"
    );
    let Ok(raw) = std::fs::read_to_string(path) else {
        eprintln!("SKIP (#897): {path} is absent; it did NOT pass vacuously");
        return;
    };
    assert!(!raw.is_empty());
}
"""
        with open(planted, "w", encoding="utf-8") as fh:
            fh.write(green)
        if run(tree) != 0:
            print("SELF-TEST FAIL: a correctly guarded read was still flagged")
            return 1

        # An `include_str!` of an excluded path must ALSO red: it fails at compile time, so a
        # runtime skip cannot save it.
        embed = """
const C: &str = include_str!("../../conformance/fixtures/tools/tools.json");
"""
        with open(planted, "w", encoding="utf-8") as fh:
            fh.write(embed)
        if run(tree) == 0:
            print("SELF-TEST FAIL: an include_str! of an excluded path stayed GREEN")
            return 1
        print(
            "export-fixture-pairing self-test: RED on a bare read, RED on an embed, "
            "GREEN on a guarded read"
        )
        return 0
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def main(argv):
    if len(argv) > 1 and argv[1] == "--self-test":
        return self_test()
    return run(argv[1] if len(argv) > 1 else ROOT)


if __name__ == "__main__":
    sys.exit(main(sys.argv))
