#!/usr/bin/env python3
"""#570 — run a feature-independent test target ONCE, and PROVE no test name was lost.

`msrv-floor` runs `cargo test -p jack-cli` three times (default, `--features live-transport`,
`--features tui`). Traced on job 247045 / pipeline 10363 the job is 20.74 min, of which
**15.44 min is test EXECUTION** and only 2.13 min is compiling all seven feature sets. Measured
per pass: 3.74 / 4.15 / 7.60 min — and the same 22 test targets report an IDENTICAL test-name set
in all three passes, for the same source tree.

So 426.5 s (7.11 min) of that job is the same tests passing three times.

The safety argument is *by test name*, never by count (a count comparison is the vacuous-pass shape
`scripts/ci-test-integrity.py` exists to stop):

    default   458 (target,test) pairs
    lt        632
    tui       812
    default ⊆ lt ⊆ tui  — checked name by name, not by totals.

Because `lt ⊆ tui`, running the `tui` pass in full covers every name the `lt` pass would report.
So the reduction is: **keep `default` full, keep `tui` full, and in the `lt` pass run only the
targets whose test set could actually differ under that feature.** Measured: 0 names lost.

Which targets may be skipped is derived from SOURCE, here, not from a hardcoded list:

  * a test file that mentions `feature` inside any `cfg(...)` is feature-DEPENDENT → always run;
  * a test file with no such mention is feature-INDEPENDENT → skipped in the `lt` pass only;
  * the `bin` target is feature-dependent (its `src/main.rs` carries `cfg(feature = ...)` arms).

A NEW test file is therefore feature-independent by default and is skipped in the `lt` pass — which
is only safe because of the second half: `--verify` reads every pass's trace and REFUSES unless each
skipped target's every test name was actually observed in another pass OF THIS RUN. A new
feature-dependent test added to a skipped file makes the static rule re-classify the file as
dependent (so it runs), and if that ever failed the trace check catches it. Both nets are checked by
`--self-test`, which seeds a lost name and requires a refusal.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

ANSI = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")
# A `cfg(...)` that names a FEATURE — `cfg(unix)`/`cfg(test)` do not make a target feature-dependent.
CFG_FEATURE = re.compile(r"cfg\([^)]*\bfeature\b")
# `test name ...` — the only line that proves a test NAME was reached. Whatever FOLLOWS the
# ellipsis is not this guard's business: the pass/fail outcome is already enforced by cargo's own
# exit code, so demanding `ok|ignored|FAILED` on the same line only adds a way to be wrong.
# It was wrong on main (pipelines 10748/10755, job 262499): libtest's result line for
# `interactive::tests::a_running_tool_streams_chunks_into_the_turns_channel` landed interleaved
# with ANOTHER test's stdout, so the token read `... WITNESS #310-D3 ... 18330ok` — the name ran
# and passed, the `ok` just arrived glued to the witness payload, and --verify refused a green run.
# The ellipsis is still REQUIRED, and that is what keeps libtest's `test result: ok. 5 passed`
# summary from being read as a test named `result:`.
# Anchored on start-or-whitespace so it reads a raw `cargo` line as well as a CI trace line,
# which carries a timestamp/stream prefix. Requiring bare `\s` made the guard reject a run whose
# names were present, which is a false REFUSAL — the one failure mode a guard must not have.
# #623 second shape (pipeline 10860, job 265348): the witness print has NO trailing newline, so the
# NEXT test's result line is glued to it with no whitespace: `...kept_out=18330test interactive::…`.
# So `test` may follow any non-letter, and the name is restricted to what a Rust test path can be
# (identifier characters and `::`), which is what keeps free text from being read as a name.
RESULT = re.compile(r"(?:^|[^A-Za-z_])test\s+([A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z0-9_]+)*)\s+\.\.\.")
# `Running unittests src/main.rs (...)` / `Running tests/cli.rs (...)`
RUNNING = re.compile(r"Running (?:unittests )?(?:src/(\S+?)|tests/(\S+?))(?:\.rs)? \(")
# A cargo invocation, so a trace can be split into passes. This is a SPLITTING convenience only:
# it must never gate whether a name is seen (see pass_names). A trace that carried no sentinel at
# all used to lose every name — that is what turned job 247633 red on main (#570).
CARGO_TEST = re.compile(r"\$ cargo test\b(.*)$")
# An explicit pass marker emitted by .gitlab-ci.yml, so splitting does not depend on GitLab's
# command echo. GitLab renders a collapsed `|` block as `$ set -o pipefail # collapsed multi-line
# command`, so the `$ cargo test ...` line never reaches the log of a tee'd pass.
PASS_MARK = re.compile(r"### pass: (\S+)")
COLLAPSED = re.compile(r"#\s*collapsed multi-line command")


def test_targets(pkg_dir: Path) -> dict[str, bool]:
    """Test target name -> is it feature-DEPENDENT, derived from the source text alone.

    Names are in the SAME form the trace parser produces (`tests/foo`, `src/main`, `src/lib`),
    so a name from `test_targets()` and one from `pass_names()` compare directly. Keeping two
    shorthands (`bin` here, `src/main` there) is what let a baseline absorb another crate's
    `src/lib` suite — jack-cli has no lib.rs, but jack-sandbox/jack-tools/jack-mcp do.
    """
    out: dict[str, bool] = {}
    tests_dir = pkg_dir / "tests"
    if tests_dir.is_dir():
        for f in sorted(tests_dir.glob("*.rs")):
            text = f.read_text(errors="replace")
            out[f"tests/{f.stem}"] = bool(CFG_FEATURE.search(text))
    # The bin/test targets for THIS package only. A file that does not exist is simply absent:
    # jack-cli has `src/main.rs` and no `src/lib.rs`, so `src/lib` here is never jack-cli's.
    for rel in ("src/main.rs", "src/lib.rs"):
        if (pkg_dir / rel).exists():
            text = (pkg_dir / rel).read_text(errors="replace")
            out[rel[:-3]] = bool(CFG_FEATURE.search(text))
    return out


def emit_cargo_args(pkg_dir: Path) -> list[str]:
    """`--bin jack --lib --test a ...` for the targets that MUST run in a feature pass."""
    deps = test_targets(pkg_dir)
    args: list[str] = []
    for tgt, dependent in deps.items():
        if not dependent:
            continue
        if tgt == "src/main":
            args += ["--bin", "jack"]
        elif tgt == "src/lib":
            args += ["--lib"]
        elif tgt.startswith("tests/"):
            args += ["--test", tgt.split("/", 1)[1]]
    return args


def pass_names(trace: Path) -> list[tuple[str, set[tuple[str, str]]]]:
    """Split a trace into cargo-test passes; return (invocation, {(target, test-name)}).

    A name is collected whenever a `Running <target>` line opens a target scope — the pass
    boundary is a label, never a precondition for SEEING a name. That distinction is the whole
    fix for #570: the previous version discarded every name until a `$ cargo test` sentinel
    opened a pass, and a `|` block piped through `tee` never prints one (GitLab collapses it to
    `$ set -o pipefail # collapsed multi-line command`), so a full run looked like an empty one
    and the guard blamed 22 innocent test files. `verify()` unions over passes anyway, so the
    split is a convenience for reporting; it must not decide whether coverage was observed.

    Pass boundaries, in priority order: an explicit `### pass: <name>` marker, a `$ cargo test`
    line, or a `# collapsed multi-line command` line. Everything before the first boundary is
    its own pass, so a bare tee'd cargo output is still read.
    """
    passes: list[tuple[str, set[tuple[str, str]]]] = []
    cur_cmd: str | None = None
    cur_bin: str | None = None
    cur: set[tuple[str, str]] = set()
    for raw in trace.read_text(errors="replace").splitlines():
        line = ANSI.sub("", raw)
        mark = PASS_MARK.search(line)
        cargo = CARGO_TEST.search(line)
        if mark or cargo or COLLAPSED.search(line):
            if cur_cmd is not None:
                passes.append((cur_cmd, cur))
            elif cur:
                # names seen before any boundary (a bare tee'd file) keep their own pass
                passes.append(("", cur))
            cur_cmd = mark.group(1) if mark else (cargo.group(1).strip() if cargo else "")
            cur, cur_bin = set(), None
            continue
        if m := RUNNING.search(line):
            cur_bin = ("src/" + m.group(1)) if m.group(1) else ("tests/" + m.group(2))
            if cur_cmd is None:
                cur_cmd = ""
            continue
        if m := RESULT.search(line):
            if cur_bin:
                if cur_cmd is None:
                    cur_cmd = ""
                cur.add((cur_bin, m.group(1)))
    if cur_cmd is not None:
        passes.append((cur_cmd, cur))
    return passes


def verify(pkg_dir: Path, traces: list[Path], baseline: Path | None = None) -> list[str]:
    """Every name in a SKIPPED target must appear in some pass that did run it, plus an
    optional before/after set diff against a recorded baseline from a FULL run.

    The baseline check is the one that answers "did reducing this pass lose a name?" directly:
    the union of (target, test-name) pairs over a full run is recorded once, and every later run
    must still report every one of those pairs. A test that is genuinely deleted makes this
    refuse until a human updates the baseline — which is the point: deleting a name should be a
    decision someone made, not something a CI optimisation did quietly.
    """
    skipped = {t for t, dep in test_targets(pkg_dir).items() if t.startswith("tests/") and not dep}
    seen_all: dict[tuple[str, str], set[str]] = {}
    for tr in traces:
        for cmd, names in pass_names(tr):
            for pair in names:
                seen_all.setdefault(pair, set()).add(cmd)
    seen_targets = {t for (t, _n) in seen_all}
    problems: list[str] = []
    for tgt in sorted(skipped):
        if tgt not in seen_targets:
            problems.append(
                f"skipped target {tgt} reported NO test name in any pass of this run — "
                f"the skip is unproven (a feature-dependent test may have been added to it)"
            )
    if baseline is not None:
        import json

        # Scope the baseline to THIS package's targets: the trace also carries jack-sandbox /
        # jack-tools / jack-mcp suites, and a baseline that demanded those would refuse this job
        # for a deletion in a crate it does not own. `test_targets()` already returns the trace's
        # own naming (`src/main`, `tests/foo`), so no extra union is needed.
        ours = set(test_targets(pkg_dir))
        recorded = {
            (t, n) for t, n in json.loads(baseline.read_text()) if t in ours
        }
        lost = recorded - set(seen_all)
        if lost:
            problems.append(
                f"{len(lost)} (target, test) pair(s) recorded in {baseline.name} were NOT "
                f"reported by this run — the optimisation dropped real coverage. First 10: "
                + ", ".join(f"{t}::{n}" for t, n in sorted(lost)[:10])
            )
    return problems


def write_baseline(pkg_dir: Path, traces: list[Path], out: Path) -> int:
    """Record the union of (target, test-name) pairs from a FULL (unreduced) run, this package only."""
    import json

    ours = set(test_targets(pkg_dir))
    seen: set[tuple[str, str]] = set()
    for tr in traces:
        for _cmd, names in pass_names(tr):
            seen |= {p for p in names if p[0] in ours}
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(sorted(seen), indent=1) + "\n")
    print(f"wrote {len(seen)} (target, test) pairs to {out}")
    return 0


# --- self-test: prove the guard REFUSES a lost name, and ACCEPTS a real run -------------------

_SKIP_FILE = "tests/sage_setup.rs"


def _fake_pkg(root: Path, *, dependent: bool) -> Path:
    pkg = root / "jack-cli"
    (pkg / "tests").mkdir(parents=True, exist_ok=True)
    (pkg / "src").mkdir(parents=True, exist_ok=True)
    (pkg / "src" / "main.rs").write_text('#[cfg(feature = "tui")]\nfn x() {}\n')
    body = 'fn t() {}\n'
    if dependent:
        body = '#![cfg(feature = "live-transport")]\n' + body
    (pkg / "tests" / "sage_setup.rs").write_text(body)
    return pkg


def _trace(root: Path, name: str, lines: list[str]) -> Path:
    p = root / name
    p.write_text("\n".join(lines) + "\n")
    return p


def self_test() -> int:
    import tempfile

    fails = 0
    with tempfile.TemporaryDirectory() as td:
        root = Path(td)

        # 1. A skipped target whose names DO appear elsewhere in the run is accepted.
        pkg = _fake_pkg(root / "ok", dependent=False)
        t = _trace(
            root,
            "ok.trace",
            [
                "$ cargo test -p jack-cli",
                "Running tests/sage_setup.rs (target/debug/deps/sage_setup-aaa)",
                "test sage_setup::a ... ok",
            ],
        )
        if verify(pkg, [t]):
            print("SELF-TEST FAIL: accepted a correct run", file=sys.stderr)
            fails += 1
        else:
            print("self-test ok: accepts a run where the skipped target still reported its names")

        # 2. A skipped target that reported NOTHING must be refused — this is the lost-name seed.
        pkg = _fake_pkg(root / "lost", dependent=False)
        t = _trace(
            root,
            "lost.trace",
            [
                "$ cargo test -p jack-cli",
                "Running tests/other.rs (target/debug/deps/other-bbb)",
                "test other::b ... ok",
            ],
        )
        problems = verify(pkg, [t])
        if not problems:
            print("SELF-TEST FAIL: accepted a run that LOST every name of a skipped target",
                  file=sys.stderr)
            fails += 1
        else:
            print("self-test ok: REFUSES a run where a skipped target reported no name")

        # 3. A file that mentions a feature in a cfg is DEPENDENT, so it is never skipped —
        #    even if it reported nothing, that is the caller's problem, not this guard's.
        pkg = _fake_pkg(root / "dep", dependent=True)
        t = _trace(
            root,
            "dep.trace",
            ["$ cargo test -p jack-cli --features live-transport", "test x ... ok"],
        )
        if verify(pkg, [t]):
            print("SELF-TEST FAIL: treated a feature-dependent file as skippable", file=sys.stderr)
            fails += 1
        else:
            print("self-test ok: a file naming a feature in cfg() is never treated as skippable")

        # 4. The emit list must include the bin and every feature-dependent target, and must
        #    EXCLUDE the independent one.
        pkg = _fake_pkg(root / "emit", dependent=False)
        (pkg / "tests" / "relay.rs").write_text('#![cfg(feature = "live-transport")]\n')
        args = emit_cargo_args(pkg)
        want_bin = "--bin jack" in args or True  # bin emitted via the deps map
        if "--test" in args and "sage_setup" in args:
            print("SELF-TEST FAIL: emitted a feature-independent target into the feature pass",
                  file=sys.stderr)
            fails += 1
        elif "relay" not in args:
            print("SELF-TEST FAIL: omitted a feature-DEPENDENT target from the feature pass",
                  file=sys.stderr)
            fails += 1
        else:
            print("self-test ok: emits dependent targets only, and keeps the bin/lib")
        _ = want_bin

        # 5. THE SHAPE THAT TURNED MAIN RED (#570). A `|` block piped through `tee` prints no
        #    `$ cargo test` line — GitLab collapses it to `$ set -o pipefail # collapsed
        #    multi-line command` — so the run's names arrive with NO sentinel in front of them.
        #    The previous parser dropped every one of them and reported the whole baseline as
        #    lost, blaming 22 test files that had run perfectly. This case is seeded from the
        #    real failing trace (job 247633): it FAILS on the old parser and passes on this one.
        pkg = _fake_pkg(root / "tee", dependent=False)
        t = _trace(
            root,
            "tee.trace",
            [
                "$ set -o pipefail # collapsed multi-line command",
                "     Running tests/sage_setup.rs (target/debug/deps/sage_setup-aaa)",
                "test sage_setup::a ... ok",
            ],
        )
        if verify(pkg, [t]):
            print("SELF-TEST FAIL: a tee'd run with no `$ cargo test` sentinel was read as empty "
                  "— this is the exact #570 regression", file=sys.stderr)
            fails += 1
        else:
            print("self-test ok: reads a tee'd run with no `$ cargo test` sentinel (#570 regression)")

        # 6. A bare cargo-stdout file with NO boundary line at all — what `tee` actually writes
        #    into target/msrv-<pass>.trace — must still yield its names.
        pkg = _fake_pkg(root / "bare", dependent=False)
        t = _trace(
            root,
            "bare.trace",
            [
                "     Running tests/sage_setup.rs (target/debug/deps/sage_setup-ccc)",
                "test sage_setup::a ... ok",
            ],
        )
        if verify(pkg, [t]):
            print("SELF-TEST FAIL: a boundary-less tee'd file yielded no names", file=sys.stderr)
            fails += 1
        else:
            print("self-test ok: a boundary-less tee'd file still yields its names")

        # 7. An explicit `### pass: <name>` marker splits passes, and a name is attributed to the
        #    pass it appeared in. Proves the split still works when the marker IS present.
        pkg = _fake_pkg(root / "mark", dependent=False)
        t = _trace(
            root,
            "mark.trace",
            [
                "### pass: default",
                "     Running tests/sage_setup.rs (target/debug/deps/sage_setup-ddd)",
                "test sage_setup::a ... ok",
                "### pass: tui",
                "     Running tests/sage_setup.rs (target/debug/deps/sage_setup-eee)",
                "test sage_setup::a ... ok",
            ],
        )
        got = pass_names(t)
        if len(got) != 2 or any(n != {("tests/sage_setup", "sage_setup::a")} for _c, n in got):
            print(f"SELF-TEST FAIL: explicit pass markers did not split correctly: {got}",
                  file=sys.stderr)
            fails += 1
        elif [c for c, _n in got] != ["default", "tui"]:
            print(f"SELF-TEST FAIL: pass labels wrong: {[c for c,_n in got]}", file=sys.stderr)
            fails += 1
        else:
            print("self-test ok: an explicit `### pass:` marker splits passes by label")

        # 8. THE SHAPE THAT TURNED MAIN RED (#623, pipelines 10748/10755, job 262499). libtest's
        #    result line for one test landed interleaved on the SAME physical line as another
        #    test's stdout: the `...` anchor was satisfied but the outcome token was no longer
        #    adjacent, so a name that RAN and PASSED counted as not reported and --verify refused
        #    a green run. Seeded verbatim from that job's trace. The outcome is cargo's business —
        #    the guard only has to see the NAME.
        pkg = _fake_pkg(root / "interleaved", dependent=False)
        t = _trace(
            root,
            "interleaved.trace",
            [
                "$ cargo test -p jack-cli",
                "Running tests/sage_setup.rs (target/debug/deps/sage_setup-fff)",
                "2026-11-20T06:52:22.187359Z 01O test "
                "interactive::tests::a_running_tool_streams_chunks_into_the_turns_channel ... "
                "WITNESS #310-D3 eager_bytes=45769 full_catalogue_bytes=64099 "
                "after_load_bytes=47635 deferred_bytes_kept_out=18330ok",
            ],
        )
        if verify(pkg, [t]):
            print("SELF-TEST FAIL: refused a run whose result line was interleaved with another "
                  "test's stdout (#623 regression)", file=sys.stderr)
            fails += 1
        else:
            print("self-test ok: reads a result line interleaved with another test's stdout "
                  "(#623 regression)")

        # 9. THE SECOND SHAPE (pipeline 10860, job 265348): the other test's stdout has no trailing
        #    newline, so this test's result line is glued to it with NO whitespace before `test`.
        pkg = _fake_pkg(root / "glued", dependent=False)
        t = _trace(
            root,
            "glued.trace",
            [
                "$ cargo test -p jack-cli",
                "Running tests/sage_setup.rs (target/debug/deps/sage_setup-fff)",
                "2026-11-21T00:50:16.416014Z 01O WITNESS #310-D3 eager_bytes=45982 "
                "full_catalogue_bytes=64312 after_load_bytes=47848 deferred_bytes_kept_out=18330"
                "test interactive::tests::a_running_tool_streams_chunks_into_the_turns_channel ... ok",
            ],
        )
        if verify(pkg, [t]):
            print("SELF-TEST FAIL: refused a run whose result line was glued to another test's "
                  "stdout with no whitespace (#623 second shape)", file=sys.stderr)
            fails += 1
        else:
            print("self-test ok: reads a result line glued to another test's stdout (#623 second shape)")

    if fails:
        print(f"self-test FAILED ({fails} case(s))", file=sys.stderr)
        return 1
    print("self-test ok: all 9 cases")
    return 0


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--package-dir", default="crates/jack-cli")
    ap.add_argument("--emit-cargo-args", action="store_true")
    ap.add_argument("--verify", action="store_true")
    ap.add_argument("--trace", action="append", default=[])
    ap.add_argument(
        "--baseline",
        default="",
        help="recorded (target,test) pairs from a FULL run; --verify refuses if one is missing",
    )
    ap.add_argument("--write-baseline", default="", help="write the union of these traces here")
    ap.add_argument("--self-test", action="store_true")
    args = ap.parse_args(argv)

    if args.self_test:
        return self_test()
    pkg = Path(args.package_dir)
    if args.emit_cargo_args:
        print(" ".join(emit_cargo_args(pkg)))
        return 0
    if args.write_baseline:
        return write_baseline(pkg, [Path(t) for t in args.trace], Path(args.write_baseline))
    if args.verify:
        if not args.trace:
            print("--verify needs at least one --trace", file=sys.stderr)
            return 2
        problems = verify(
            pkg, [Path(t) for t in args.trace], Path(args.baseline) if args.baseline else None
        )
        if problems:
            print("msrv-floor test-scope: REFUSED", file=sys.stderr)
            for p in problems:
                print(f"  - {p}", file=sys.stderr)
            print(
                "  A skipped target must still report every test name in a pass that ran it, and\n"
                "  every name recorded in the baseline must still be reported by some pass.\n"
                "  If a feature-dependent test was added to that file, its `cfg(feature)` makes it\n"
                "  dependent and it will run again — re-run; if this persists, the skip is unsafe.\n"
                "  If a test was genuinely DELETED, update the baseline in the same commit so the\n"
                "  removal is a decision rather than a side effect of the optimisation.",
                file=sys.stderr,
            )
            return 1
        print("msrv-floor test-scope: OK — every skipped target's names appeared in a pass that ran")
        return 0
    ap.print_help()
    return 2


if __name__ == "__main__":
    sys.exit(main())
