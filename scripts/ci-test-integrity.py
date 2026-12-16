#!/usr/bin/env python3
"""#578 — a green `test` job must mean THIS tree's tests ran.

On 2026-11-13 the jack-runner's /cache moved from a per-slot anonymous volume to a shared host
directory (/opt/data2/jack-ci-cache), so one branch's cargo `target/` is visible to a concurrent
job on another branch. Combined with a cache key that names only `Cargo.lock`, a commit that adds
tests without moving a dependency restores an archive built from a DIFFERENT tree. Cargo's
freshness check is mtime-based and the cache is extracted AFTER the checkout (measured on
pipeline 10156: checkout 12:21:17, "Successfully extracted cache" 12:22:58), so the restored
artifacts look newer than the just-checked-out sources: cargo does no work (`0` `Compiling`
lines, `Finished in 0.49s`) and runs a binary it never built.

Measured consequence, job 239340 (pipeline 10156, commit 6ab98ccf, MR !1453): `agents.rs` in that
tree defines 60 `agents::*` test fns; the job ran 58 — the count of `8d22f4d1`, main *before* the
MR. The two absent names were the two the MR added, so they merged green having never executed.

Two facts make a run trustworthy, both from evidence the job already has:

  1. CONSISTENCY — every crate whose sources changed must have been recompiled. A changed
     `crates/<c>/src/*.rs` with no `Compiling <c>` line is a stale-cache run by definition.
     (Recompiling changed sources is not optional, so this cannot false-red.)
  2. EXECUTION — every test fn this change ADDS must report a result line. A name the source
     defines and the binary never mentions is exactly the #578 shape. Found by set difference:
     test names at HEAD minus test names at the diff base, so cfg-gated arms that exist on both
     sides cancel out and cannot false-red.

Neither check reads a timestamp: mtimes are the very thing the cache extractor rewrites.
"""

from __future__ import annotations

import argparse
import io
import re
import subprocess
import sys
import tempfile
from pathlib import Path

ANSI = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")
# `#[test]`, `#[tokio::test]`, and the 14 in-tree arms that take arguments —
# `#[tokio::test(flavor = "multi_thread")]`. Requiring a bare `]` would have missed those, so a
# new test written that way would never be demanded to run.
TEST_ATTR = re.compile(r"^\s*#\[(?:tokio::)?test\b[^\]]*\]")
# The same two attributes, unanchored and `]`-free, for matching inside a joined attribute block
# (`#[allow(dead_code)] #[test]`, or a multi-line `#[tokio::test(flavor = …)]`).
TEST_ATTR_ANY = re.compile(r"#\[(?:tokio::)?test\b")
CFG_ANY = re.compile(r"#\[cfg[!(]")
FN_DECL = re.compile(r"^\s*(?:pub\s+)?(?:async\s+)?fn\s+([A-Za-z0-9_]+)")
COMPILING = re.compile(r"\sCompiling\s+([A-Za-z0-9_-]+)\s+v\d")
# A result line: `test <name> ... ok`. Both gaps are HORIZONTAL whitespace only, and that is the
# whole point — `\s` includes `\n`, so the previous `\stest\s+(.+?)` could start its match at the
# word "test" that ENDS the `running N tests` announcement and then swallow the NEXT line up to its
# ` ... ok`, capturing `2026-…Z 01O test <real_name>` instead of `<real_name>`. A captured name
# that is a timestamp never equals the bare fn name, so the test looked unrun.
#
# Leftmost match wins, so this hit the FIRST result line of EVERY test binary — not integration
# tests only, and not this one test: pipeline 11093 (job 274016) lost 22 distinct names that way
# (`install_rewrites_a_stale_embed_record`, `a_fold_keeps_…`, …) and demanded a red for
# `the_sixth_sanity_text_is_reproduced_by_jacks_own_renderers`, whose line the trace plainly
# carries. `(?:^|[^\S\n])` is "start of line, or a non-newline space", which keeps the column-0
# form cargo actually prints (`test foo ... ok`, no timestamp prefix) matchable while refusing to
# let the match run across a line break.
#
# #301: a test body that WRITES to stderr glues its witness between the two halves — libtest
# announces the arm as `test <name> ... ` with NO newline, the body's write lands on that same
# line, and only then does `ok` follow. The whole-line rule above then refuses the break, so
# EVERY printing test vanished from the gate. Measured on the `--test-cmd` this job runs, a
# 3-test binary read as 1 and `a_plugin_builder_agent_call_runs_the_builder` was demanded as
# "never ran" while the trace plainly carried it. So the STATUS half may cross AT MOST ONE break,
# and only into a tab/space-indented continuation. Still bounded, not `\s`: a break allowed before
# the NAME keeps swallowing the `running N tests` announcement the comment above describes.
RESULT = re.compile(
    r"(?:^|[^\S\n])test[ \t]+([^\n]+?)[ \t]+\.\.\.[ \t]+(?:(?:[^\n]*\n)[ \t]*)?(?:ok|ignored|FAILED)",
    re.MULTILINE,
)
ALL_ZERO = re.compile(r"^0+$")


def git(*args: str) -> str:
    proc = subprocess.run(["git", *args], capture_output=True, text=True)
    return proc.stdout if proc.returncode == 0 else ""


def test_names_in_source(text: str) -> set[str]:
    """Test fn names declared in one file's text: a fn whose OWN attribute block carries a test
    attribute.

    The block is the run of attributes and doc comments immediately above the fn. It ends at the
    first line of CODE — the previous item's declaration, its closing brace, or any other statement
    — because Rust attaches an attribute to the item that follows it and to nothing else. A
    forward pass is what makes "immediately above" exact; an earlier version matched any `#[test]`
    within a fixed 5-line window, which ran past the end of the previous item and turned a helper
    fn into a demanded test (#578). The live false red was !1546's
    `agent::tests::…::tool_round`, a nested helper returning `Vec<Event>` defined a few lines under
    a short `#[tokio::test]` fn: it inherited that test's attribute, so the guard demanded a result
    line the harness never prints, and the same red hit !1545 and !1547.

    Attributes may span several lines (`#[tokio::test(` … `)]`, `#[cfg(all(` … `))]`), so a block
    is held open until its brackets balance and is matched as ONE string — matching line by line
    would miss the multi-line arms the first version already knew about.

    A test carrying `#[cfg(...)]` is EXCLUDED: whether it compiles depends on the feature set the
    job was given, so demanding it ran would false-red a correct run. Only unconditionally
    compiled tests are gated.
    """
    names: set[str] = set()
    pending: list[str] = []
    depth = 0
    for line in text.splitlines():
        stripped = line.strip()
        if depth > 0:
            # Mid-attribute: keep collecting until the brackets balance.
            pending.append(stripped)
            depth = max(0, depth + stripped.count("[") - stripped.count("]"))
            continue
        if not stripped or stripped.startswith(("//", "/*", "*", "*/")):
            continue
        if stripped.startswith("#"):
            pending.append(stripped)
            depth = max(0, stripped.count("[") - stripped.count("]"))
            continue
        decl = FN_DECL.match(line)
        if decl and pending:
            # Join the block so a multi-line attribute matches as one string, and search rather
            # than match: `TEST_ATTR` is `^`-anchored, so a test attribute that follows another
            # (`#[allow(dead_code)] #[test]`) would otherwise be missed and the test silently
            # ungated — the false green this whole gate exists to stop.
            attrs = " ".join(pending)
            if TEST_ATTR_ANY.search(attrs) and not CFG_ANY.search(attrs):
                names.add(decl.group(1))
        # Any other line of code ends the block: attributes belong to the item directly below.
        pending = []
    return names


def test_names_at(rev: str, path: str) -> set[str]:
    """Test names in `path` as of `rev`. A path absent at that rev contributes nothing."""
    return test_names_in_source(git("show", f"{rev}:{path}"))


def changed_files(base: str, root: str) -> list[str] | None:
    """`.rs` files this change touches under `root`, or None when the diff itself failed.

    None and [] are NOT the same finding, which is why this does not reuse `git()`: a failed
    `git diff` ALSO produces no output, so returning [] would make both checks below pass
    VACUOUSLY — an empty change set has nothing to violate. That is the same false green this
    gate exists to stop, reached by a different road (#578).
    """
    proc = subprocess.run(
        ["git", "diff", "--name-only", f"{base}", "HEAD", "--", root],
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        return None
    return [p for p in proc.stdout.splitlines() if p.endswith(".rs")]


def changed_crates(files: list[str], root: str) -> list[str]:
    crates = set()
    for path in files:
        parts = Path(path).parts
        if len(parts) >= 2 and parts[0] == Path(root).parts[0]:
            crates.add(parts[1])
    return sorted(crates)


MOD_DECL = re.compile(r"^\s*(?:pub\s+)?mod\s+([A-Za-z0-9_]+)\s*;")
MOD_RESULT = re.compile(r"\stest\s+([A-Za-z0-9_]+)::")


def added_tests(base: str, files: list[str]) -> dict[str, str]:
    """Test fns this change introduces, as `name -> file`: names at HEAD the base did not have."""
    added: dict[str, str] = {}
    for path in files:
        here = test_names_in_source(Path(path).read_text(errors="replace")) if Path(path).is_file() else set()
        for name in here - test_names_at(base, path):
            added[name] = path
    return added


def gated_modules(crate_root: Path) -> set[str]:
    """Module names a crate declares behind `#[cfg(...)]` — e.g. `#[cfg(feature = "tui")]
    mod worktree_tools;` in main.rs.

    Such a module is compiled ONLY when the feature set includes it, so a test inside one may be
    unreachable in a given job. Whether it actually was is decided by the TRACE, not here: `tui`
    is cfg-gated yet the test job enables `--features jack-tui/tui`, and job 239340's trace shows
    146 `tui::` tests. Excusing every gated module would excuse a test that did run.
    """
    gated: set[str] = set()
    for root in ("lib.rs", "main.rs"):
        f = crate_root / "src" / root
        if not f.is_file():
            continue
        lines = f.read_text(errors="replace").splitlines()
        for i, line in enumerate(lines):
            decl = MOD_DECL.match(line)
            if not decl:
                continue
            window = [w.strip() for w in lines[max(0, i - 3) : i]]
            if any(w.startswith("#[cfg(") or w.startswith("#[cfg!") for w in window):
                gated.add(decl.group(1))
    return gated


# An INNER attribute gating a whole file: `#![cfg(all(feature = "tui", unix))]`.
FILE_CFG = re.compile(r"^\s*#!\[cfg[!(]")


def file_gated_test_files(crate_root: Path) -> set[str]:
    """Test-BINARY stems whose whole file is behind `#![cfg(...)]` — `tests/tui_pty.rs` is the
    live case, gated `#![cfg(all(feature = "tui", unix))]`.

    Why this is separate from [`gated_modules`]: that one scans `mod` DECLARATIONS in `src/lib.rs`
    and `src/main.rs`, so it is structurally blind to an integration test's own file-level gate. The
    false red that blindness produced is on record — !1463's pipeline 10188: the `test` job compiles
    `tests/tui_pty.rs` with `--features jack-tui/tui` (which does NOT enable `jack-cli/tui`), so the
    binary reported `running 0 tests`, and the gate demanded a test that job could not run. The
    `feature-tui` job, which does enable it, reported `144 tests` and the same test there.

    A test binary is keyed by its stem because that is what `Running tests/<stem>.rs` and every
    `test <test>::...` line name. Stems are unique across this workspace (verified: 67 files, no
    duplicate basenames), and a duplicate would only ever ADD a gate, never excuse one wrongly —
    the trace check below still has to prove the file's tests ran.
    """
    gated: set[str] = set()
    tests = crate_root / "tests"
    if not tests.is_dir():
        return gated
    for path in tests.glob("*.rs"):
        for line in path.read_text(errors="replace").splitlines():
            stripped = line.strip()
            # Only the inner-attribute zone at the top of a file is legal Rust, but stop at the
            # first non-comment, non-attribute line so a `#![cfg]` quoted in a string literal
            # further down cannot be mistaken for the file's own gate.
            if not stripped:
                continue
            if FILE_CFG.match(stripped):
                gated.add(path.stem)
                break
            if not (stripped.startswith("//") or stripped.startswith("#![")):
                break
    return gated


def compiled_crates(trace: str) -> set[str]:
    return set(COMPILING.findall(ANSI.sub("", trace)))


def ran_tests(trace: str) -> set[str]:
    """Leaf test names that reported a result line (module path stripped)."""
    return {m.rsplit("::", 1)[-1] for m in RESULT.findall(ANSI.sub("", trace))}


def ran_modules(trace: str) -> set[str]:
    """Module names that reported at least one test — PROOF the module was compiled and ran.

    GLOBAL across every crate in the trace. Kept for callers that want the whole picture; the
    gated-module excusal in `check()` must NOT use it (see `ran_modules_by_crate`).
    """
    return set(MOD_RESULT.findall(ANSI.sub("", trace)))


# The artifact path of a compiled test binary: `(target/debug/deps/<stem>-<hash>)`. The stem is
# the package name with `-`→`_` (or a declared `[[bin]]`/`[lib]` name), so it identifies WHICH
# crate's sources produced this binary — the fact `ran_modules` alone throws away.
DEP_BINARY = re.compile(r"target/debug/deps/([A-Za-z0-9_]+)-[0-9a-f]{6,}")


def toml_parser():
    """The TOML reader this gate needs, or `None` when the interpreter has none.

    `tomllib` is stdlib from Python 3.11; `tomli` is the same API as a backport for 3.10. There is
    deliberately NO hand-rolled fallback: this parse decides which CRATE a test binary belongs to,
    and a half-parser that quietly returns wrong (or no) stems is worse than a loud refusal to
    vouch (#709).

    Why it is load-bearing rather than a nicety: without a parser `crate_binary_stems` returns
    `{}`, `ran_modules_by_crate` cannot attribute anything, and the gate silently reverts to the
    old GLOBAL module-name matching — which is exactly the #591 false red. That degradation was
    silent, so on the fleet's `/usr/bin/python3` (3.10.12, no `tomllib`) the self-test went red
    at fixture K with no hint that the interpreter was the cause (shadow run 47529272929).
    """
    try:
        import tomllib
    except ModuleNotFoundError:
        try:
            import tomli as tomllib
        except ModuleNotFoundError:
            return None
    return tomllib


def crate_binary_stems(root: str) -> dict[str, str]:
    """Map a test-binary stem to its crate DIRECTORY (`jack_cli` → `jack-cli`).

    A stem is the package name underscored, plus any declared `[lib]`/`[[bin]]` name. `jack-cli`
    declares `[[bin]] name = "jack"`, which is why the binary is `jack-<hash>` and not
    `jack_cli-<hash>`; both spellings map back to the same crate.

    Returns `{}` when no TOML parser is importable (see `toml_parser`): the caller then falls back
    to the old global behaviour rather than crashing the gate. `check()` names the degradation on
    stderr and the self-test refuses to pass without a parser, so it can never be silent again.
    """
    tomllib = toml_parser()
    if tomllib is None:
        return {}
    stems: dict[str, str] = {}
    for manifest in sorted(Path(root).glob("*/Cargo.toml")):
        crate = manifest.parent.name
        try:
            data = tomllib.loads(manifest.read_text(errors="replace"))
        except Exception:
            continue
        package = str((data.get("package") or {}).get("name") or "")
        if not package:
            continue
        lib = data.get("lib") or {}
        declared = [package, str(lib.get("name") or "")]
        declared += [str(b.get("name") or "") for b in (data.get("bin") or [])]
        for name in declared:
            if name:
                stems[name] = crate
                stems[name.replace("-", "_")] = crate
    return stems


def ran_modules_by_crate(trace: str, stems: dict[str, str]) -> tuple[dict[str, set[str]], set[str]]:
    """Modules that ran, attributed to the crate whose binary printed the result line.

    Why this exists (#591 / pipeline 10471): `ran_modules` matches the bare module stem anywhere
    in the trace, and module names are NOT unique across a workspace. `jack-provider` has a `turn`
    module and `jack-cli` has a `turn` module; the `test` job runs `--workspace --features
    jack-tui/tui`, which CANNOT compile jack-cli's `turn` (it is `#[cfg(feature =
    "live-transport")]`, `main.rs:81`). Because jack-provider's 20 `turn::tests::` lines were in
    the same trace, the gated-module excusal below saw `"turn" in seen` and demanded a test this
    job could not run — a false red that failed the whole `test` job for a test that genuinely
    passed in `feature-live-transport`.

    Attribution is the fix: a result line counts for the crate only when the binary that printed
    it belongs to that crate. Anything whose binary cannot be resolved is returned as
    `unattributed` and is still treated as global, so this change can only ever narrow the proof
    for a crate we positively identified — never invent a demand the old code would not have made.
    """
    by_crate: dict[str, set[str]] = {}
    unattributed: set[str] = set()
    current: str | None = None
    for raw in ANSI.sub("", trace).splitlines():
        if "Running" in raw:
            found = DEP_BINARY.search(raw)
            current = stems.get(found.group(1)) if found else None
            continue
        module = MOD_RESULT.search(raw)
        if not module:
            continue
        if current is None:
            unattributed.add(module.group(1))
        else:
            by_crate.setdefault(current, set()).add(module.group(1))
    return by_crate, unattributed


BINARY_RUNNING = re.compile(r"Running\s+[^\s]*tests/([A-Za-z0-9_]+)\.rs")
BINARY_COUNT = re.compile(r"(?:^|\s)running (\d+) tests?$")


def live_binaries(trace: str) -> set[str]:
    """Test-binary stems that ran at least ONE test.

    Deliberately not "the binary was invoked": a file gated `#![cfg(all(feature = "tui", unix))]`
    is still built and still announces itself when the feature is off — job 240988 printed
    `Running tests/tui_pty.rs` and then `running 0 tests`. Treating that announcement as proof the
    file compiled would demand an arm the job cannot run (the !1463 false red). Counting the tests
    is what distinguishes "this job compiled the file" from "the binary exists and did nothing",
    and it is the same test the module arm applies via `ran_modules`.
    """
    live: set[str] = set()
    current: str | None = None
    for raw in ANSI.sub("", trace).splitlines():
        line = raw.strip()
        running = BINARY_RUNNING.search(line)
        if running:
            current = running.group(1)
            continue
        count = BINARY_COUNT.search(line)
        if count and current is not None:
            if int(count.group(1)) > 0:
                live.add(current)
            current = None
    return live


def resolve_base(base: str) -> str:
    """A usable diff base, or "" when none can be obtained."""
    if base and ALL_ZERO.match(base):
        # `CI_COMMIT_BEFORE_SHA` is all-zeroes on a branch's first push.
        base = ""
    if not base:
        # First push of a branch: the parent is the only meaningful comparison.
        base = git("rev-parse", "HEAD~1").strip()
    if not base:
        return ""
    if not _missing(base):
        return base
    # Shallow CI clones (git depth 20) may not carry the diff base; ask for it explicitly.
    git("fetch", "--depth=1", "origin", base)
    return "" if _missing(base) else base


def _missing(rev: str) -> bool:
    proc = subprocess.run(
        ["git", "cat-file", "-e", f"{rev}^{{commit}}"], capture_output=True, text=True
    )
    return proc.returncode != 0


def check(base: str, trace_path: str, root: str) -> list[str]:
    """Findings that make this run untrustworthy; empty means it may be believed."""
    problems: list[str] = []
    trace_file = Path(trace_path)
    if not trace_file.is_file():
        return [f"integrity: no trace at {trace_path}"]

    trace = trace_file.read_text(errors="replace")

    if not base:
        return [
            "integrity: no usable diff base — this gate cannot tell what changed, so it cannot "
            "vouch for the run (refusing to pass silently)"
        ]

    files = changed_files(base, root)
    if files is None:
        return [
            f"integrity: `git diff {base} HEAD` failed, so this gate cannot tell what changed — "
            "refusing to pass silently (an empty change set is not evidence of a clean run)"
        ]

    compiled = compiled_crates(trace)
    for crate in changed_crates(files, root):
        if crate not in compiled:
            problems.append(
                f"integrity: STALE — '{root}/{crate}' has changed sources but the trace has no "
                f"'Compiling {crate}' line (the job ran a binary it did not build)"
            )

    ran = ran_tests(trace)
    # Module names are NOT unique across a workspace: `jack-provider` and `jack-cli` both have a
    # `turn` module. Attribute each result line to the crate whose binary printed it, so one
    # crate's module can never vouch for another's (#591 / pipeline 10471).
    stems = crate_binary_stems(root)
    if not stems:
        # Say it out loud. The silent version of this cost a whole shadow run: the only symptom
        # was fixture K of the self-test failing with a message about crate scoping, while the
        # real cause was the interpreter (#709, shadow run 47529272929 — fleet python 3.10.12).
        print(
            "integrity: NO TOML PARSER (no `tomllib` and no `tomli`; needs Python >= 3.11) — "
            "falling back to GLOBAL module-name matching, so a same-named module in another crate "
            "can vouch for a gated one (#591). Run this gate under an interpreter that has "
            "`tomllib`.",
            file=sys.stderr,
        )
    seen_by_crate, seen_global = ran_modules_by_crate(trace, stems)
    # Test-binary stems this trace PROVED actually executed at least one test.
    live = live_binaries(trace)
    skipped: list[str] = []
    for name, path in sorted(added_tests(base, files).items()):
        if name in ran:
            continue
        # A test in a `#[cfg(...)]` module that this job provably did NOT compile cannot run, so
        # demanding it would red every MR — the false red this gate must never produce.
        #
        # The proof is the TRACE, not the declaration: `tui` is also cfg-gated, yet the job enables
        # `--features jack-tui/tui` and job 239340 shows 146 `tui::` tests. Excusing on the
        # declaration alone would excuse a test that actually ran. `subagents` is the live case for
        # absence: no feature enables `jack-cli/live-transport`, and that trace has zero
        # `subagents::` lines. Reported as unproven — named on stderr, neither passed nor failed.
        #
        # The proof must be scoped to THIS crate. `jack-cli/turn` is gated behind `live-transport`
        # and cannot compile in the `test` job, but `jack-provider/turn` runs there and printed 20
        # `turn::tests::` lines — so a global module-name match treated the gated module as proven
        # and demanded a test this job cannot run (#591 / pipeline 10471, a false red). A module
        # that could not be attributed to a crate's binary still counts, so this can only narrow a
        # wrongly-global proof, never invent a new demand.
        parts = Path(path).parts
        crate = parts[1] if len(parts) > 1 else ""
        module = Path(path).stem
        crate_dir = Path(root) / crate
        proven = seen_by_crate.get(crate, set()) | seen_global
        if module in gated_modules(crate_dir) and module not in proven:
            skipped.append(f"{name} ({crate}/{path.split('src/', 1)[-1]})")
            continue
        # The same rule for an integration test whose whole FILE is gated `#![cfg(...)]`, and for
        # the same reason — decided by the trace, never by the declaration alone.
        #
        # The live case (!1463 / pipeline 10188): `tests/tui_pty.rs` opens with
        # `#![cfg(all(feature = "tui", unix))]`. The `test` job runs `--features jack-tui/tui`,
        # which does NOT enable `jack-cli/tui`, so that binary reported `running 0 tests` there
        # while `feature-tui` reported 144. Demanding the new arm here red the whole test job for
        # a test this job cannot compile — a false red, not a #578 shape.
        #
        # The guard against over-excusing: if the trace PROVES this binary executed tests, the
        # missing test must be demanded. A file whose gate this job DOES satisfy is exactly the
        # case that must still fail — excusing on the `#![cfg]` alone is how a false-red fix turns
        # into a false green, the mistake fixture G already pins for the module arm.
        binary = module
        rel = path.split("src/", 1)[-1]
        if parts[2:3] == ("tests",):
            rel = f"tests/{module}.rs"
        if binary in file_gated_test_files(crate_dir) and binary not in live:
            skipped.append(f"{name} ({crate}/{rel})")
            continue
        problems.append(
            f"integrity: NOT RUN — '{name}' is defined by this change but reported no result line"
        )

    for entry in skipped:
        print(
            f"integrity: not gated — '{entry}' lives behind a #[cfg] module or file gate this "
            "job's feature set does not compile (its binary ran no tests); it is unproven here, "
            "not wrong",
            file=sys.stderr,
        )
    return problems


def self_test(quiet: bool = False) -> int:
    """Prove both arms over a real throwaway repo: the #578 shape REJECTED, a good run ACCEPTED.

    `quiet` silences the fixtures' `not gated` lines. Those lines go to stderr from `check()`,
    which the fixtures call on purpose — but in CI this self-test runs INSIDE the `test` job, so
    without `quiet` they land in the job log and read as real verdicts about real files. They did
    exactly that: job 240988's log carries
    `not gated — 'added_behind_the_feature (jack-cli/behind_a_feature.rs)'`, echoing a fixture
    path that does not exist in the tree, and it was mistaken for a verdict when that job was
    triaged. A guard's self-test must not be able to produce output its reader cannot tell from
    the guard's findings.
    """
    tmp = Path(tempfile.mkdtemp())
    cwd = Path.cwd()
    real_stderr = sys.stderr
    # Refuse to run the fixtures without a TOML parser. Every fixture below would still "pass" the
    # ones it can and only fixture K would fail — with a message about crate scoping, which points
    # at the wrong thing. Naming the interpreter here turns a confusing red into a one-line fix
    # (#709: the fleet's /usr/bin/python3 is 3.10.12 and has no `tomllib`).
    if toml_parser() is None:
        print(
            "SELFTEST FAILED: no TOML parser — `tomllib` (Python >= 3.11) and the `tomli` backport "
            f"are both missing, so this gate would run blind (interpreter: {sys.version.split()[0]} "
            f"at {sys.executable}). Run the self-test under python >= 3.11."
        )
        return 1
    if quiet:
        # The fixtures call `check()` on purpose, and its `not gated` lines go to stderr. In CI
        # this self-test runs inside the `test` job, so those lines would read as verdicts about
        # real files; one did (job 240988, a fixture path absent from the tree).
        sys.stderr = io.StringIO()
    try:
        import os

        os.chdir(tmp)
        git("init", "-q", ".")
        git("config", "user.email", "t@example.com")
        git("config", "user.name", "t")
        (tmp / "crates/jack-core/src").mkdir(parents=True)
        (tmp / "crates/jack-core/src/lib.rs").write_text("fn a() {}\n")
        git("add", "-A")
        git("commit", "-qm", "base")

        new_test = "a_promoted_childs_report_reaches_the_lead_on_its_next_turn"
        with (tmp / "crates/jack-core/src/lib.rs").open("a") as fh:
            fh.write(f"#[tokio::test]\nasync fn {new_test}() {{}}\n")
        git("add", "-A")
        git("commit", "-qm", "add a test")
        base = git("rev-parse", "HEAD~1").strip()

        # Fixture A: the #578 shape — crate never recompiled, new test absent from the trace.
        stale = (
            "2026-11-15T12:25:15Z 01O     Finished `test` profile in 0.49s\n"
            "2026-11-15T12:28:57Z 01O test agents::tests::some_old_test ... ok\n"
        )
        (tmp / "a.log").write_text(stale)
        problems = check(base, "a.log", "crates")
        if not problems:
            print("SELFTEST FAILED: accepted a stale run with an unexecuted new test")
            return 1
        if not any("STALE" in p and "jack-core" in p for p in problems):
            print("SELFTEST FAILED: did not name the uncompiled changed crate")
            return 1
        if not any(new_test in p for p in problems):
            print("SELFTEST FAILED: did not name the test that never ran")
            return 1
        print("self-test ok: rejects the #578 shape (stale crate + unexecuted new test)")

        # Fixture B: same change, compiled and run -> accepted (no false red).
        good = (
            "2026-11-15T12:25:15Z 01E    Compiling jack-core v0.2.0 (/builds/x/crates/jack-core)\n"
            f"2026-11-15T12:28:57Z 01O test agents::tests::{new_test} ... ok\n"
        )
        (tmp / "b.log").write_text(good)
        if check(base, "b.log", "crates"):
            print("SELFTEST FAILED: rejected a correct run (false red):")
            for p in check(base, "b.log", "crates"):
                print("   ", p)
            return 1
        print("self-test ok: accepts a compiled run that executed the new test")

        # Fixture M: the same correct run, but the test PRINTS — its own stderr witness is glued
        # between `... ` and `ok`. libtest announces an arm with no newline, so a body that writes
        # puts its witness on the same line and `ok` only follows on the next. Measured on a real
        # 3-test binary: the whole-line rule read that as 1 test and demanded the printer as
        # "never ran". A greened gate must accept it, and must still not swallow the
        # `running N tests` announcement.
        glued = (
            "2026-11-15T12:25:15Z 01E    Compiling jack-core v0.2.0 (/builds/x/crates/jack-core)\n"
            "     Running tests/thing.rs (/builds/x/target/debug/deps/thing-abc123)\n"
            "running 2 tests\n"
            f"test agents::tests::{new_test} ... jack: trusted /tmp/x (recorded in /tmp/x/y.json)\n"
            "ok\n"
            "test agents::tests::some_other_test ... ok\n"
        )
        (tmp / "m.log").write_text(glued)
        seen = ran_tests(glued)
        if new_test not in seen:
            print(f"SELFTEST FAILED: lost a result line with a glued stderr witness: {sorted(seen)}")
            return 1
        if "x" in seen or "tests" in seen:
            print(f"SELFTEST FAILED: swallowed the running-announcement: {sorted(seen)}")
            return 1
        if check(base, "m.log", "crates"):
            print("SELFTEST FAILED: rejected a run whose test merely printed:")
            for p in check(base, "m.log", "crates"):
                print("   ", p)
            return 1
        print("self-test ok: reads a result line whose witness is glued between the halves")

        # Fixture L: the new test is the FIRST result line of its binary, so it directly follows
        # the `running 1 test` announcement — the shape that false-redded pipeline 11093 (job
        # 274016). `\s` in the old `\stest\s+(.+?)` matched the NEWLINE, so the match began at the
        # "test" ending that announcement and captured `test <name>` (with the announcement's tail)
        # instead of `<name>`; a name that is not the bare fn never matches, so a test the trace
        # plainly shows passing was demanded as NOT RUN. Pinned in the RAW cargo form the gate
        # really reads (`test foo ... ok` at column 0), not the timestamped GitLab rendering, so
        # the fixture cannot pass for the wrong reason.
        first_line = (
            "    Running unittests src/lib.rs (target/debug/deps/jack_core-abc123def456)\n"
            "running 1 test\n"
            f"test {new_test} ... ok\n"
            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n"
        )
        (tmp / "l.log").write_text(
            "2026-11-15T12:25:15Z 01E    Compiling jack-core v0.2.0 (/builds/x/crates/jack-core)\n"
            + first_line
        )
        if new_test not in ran_tests(first_line):
            print(
                "SELFTEST FAILED: the result-line matcher did not read a test that directly "
                "follows the `running N test` announcement (the #578 false red of job 274016)"
            )
            return 1
        problems = check(base, "l.log", "crates")
        if problems:
            print("SELFTEST FAILED: false-redded a first-result-line test that did run:")
            for p in problems:
                print("   ", p)
            return 1
        print(
            "self-test ok: reads a first-result-line test that follows the announcement "
            "(no false NOT RUN)"
        )

        # Fixture C: no diff base -> refused rather than silently green.
        if not check("", "b.log", "crates"):
            print("SELFTEST FAILED: accepted a run with no diff base")
            return 1
        print("self-test ok: refuses a run it cannot compare against a base")

        # Fixture D: a cfg-gated arm must not be demanded (no false red) — whether it exists on
        # both sides (committed into the base) or is newly added by this change.
        (tmp / "crates/jack-core/src/gated.rs").write_text(
            "#[cfg(feature = \"tui\")]\n#[test]\nfn only_behind_a_feature() {}\n"
            "#[cfg(unix)]\n#[test]\nfn second_gated() {}\n"
        )
        git("add", "-A")
        git("commit", "-qm", "add gated tests")
        gated_base = git("rev-parse", "HEAD").strip()
        with (tmp / "crates/jack-core/src/lib.rs").open("a") as fh:
            fh.write("#[test]\nfn unrelated_addition() {}\n")
        git("add", "-A")
        git("commit", "-qm", "unrelated")
        (tmp / "d.log").write_text(good + "2026-11-15T12:29:00Z 01O test unrelated_addition ... ok\n"
                                   "2026-11-15T12:29:00Z 01E    Compiling jack-core v0.2.0 (/x)\n")
        problems = check(gated_base, "d.log", "crates")
        if any("only_behind_a_feature" in p or "second_gated" in p for p in problems):
            print("SELFTEST FAILED: demanded a cfg-gated arm that exists on both sides")
            return 1
        print("self-test ok: does not demand arms that exist on both sides of the diff")

        # Fixture F: a test in a `#[cfg(feature = ...)]` MODULE this job does not compile must be
        # reported as unproven, not failed. This is the live case — `mod subagents` in
        # jack-cli/main.rs is behind `live-transport`, the test job enables only `jack-tui/tui`,
        # and job 239340's trace has no `subagents` line at all. Demanding it would red every MR.
        (tmp / "crates/jack-cli/src").mkdir(parents=True)
        (tmp / "crates/jack-cli/src/main.rs").write_text(
            "#[cfg(feature = \"live-transport\")]\nmod behind_a_feature;\nmod plain;\n"
        )
        (tmp / "crates/jack-cli/src/behind_a_feature.rs").write_text(
            "#[test]\nfn only_in_the_gated_module() {}\n"
        )
        git("add", "-A")
        git("commit", "-qm", "base for the gated-module case")
        feature_base = git("rev-parse", "HEAD").strip()
        with (tmp / "crates/jack-cli/src/behind_a_feature.rs").open("a") as fh:
            fh.write("#[test]\nfn added_behind_the_feature() {}\n")
        git("add", "-A")
        git("commit", "-qm", "add a gated test")
        (tmp / "f.log").write_text(
            "2026-11-15T12:25:15Z 01E    Compiling jack-cli v0.2.0 (/x)\n"
            "2026-11-15T12:28:57Z 01O test plain::tests::something ... ok\n"
        )
        problems = check(feature_base, "f.log", "crates")
        if any("added_behind_the_feature" in p for p in problems):
            print("SELFTEST FAILED: demanded a test from a module the job never compiled")
            return 1
        print("self-test ok: reports a test behind an uncompiled #[cfg] module as unproven")

        # Fixture G: the SAME gated declaration, but the trace PROVES the module ran (as `tui`
        # does — 146 `tui::` tests in job 239340). Excusing on the declaration alone would turn
        # this false-red fix into a false green, so a missing test here must still fail.
        (tmp / "g.log").write_text(
            "2026-11-15T12:25:15Z 01E    Compiling jack-cli v0.2.0 (/x)\n"
            "2026-11-15T12:28:57Z 01O test behind_a_feature::tests::something_else ... ok\n"
        )
        problems = check(feature_base, "g.log", "crates")
        if not any("added_behind_the_feature" in p for p in problems):
            print("SELFTEST FAILED: excused a test from a gated module the trace proves RAN")
            return 1
        print("self-test ok: still demands the test when the trace proves the module ran")

        # Fixture H: a test in a file gated `#![cfg(feature = ...)]` that this job compiled to
        # ZERO tests must not be demanded — the !1463 false red (pipeline 10188, job 240988:
        # `Running tests/tui_pty.rs` then `running 0 tests`). The binary ANNOUNCING itself is not
        # proof it executed anything, which is why the excusal keys on the test COUNT.
        (tmp / "crates/jack-cli/tests").mkdir(parents=True, exist_ok=True)
        gated_file = tmp / "crates/jack-cli/tests/tui_pty.rs"
        gated_file.write_text(
            '//! A gated integration test, the `tui_pty.rs` shape.\n'
            '#![cfg(all(feature = "tui", unix))]\n\n'
            "#[test]\nfn an_existing_pty_gate() {}\n"
        )
        git("add", "-A")
        git("commit", "-qm", "base for the file-gated case")
        file_base = git("rev-parse", "HEAD").strip()
        with gated_file.open("a") as fh:
            fh.write("\n#[test]\nfn added_behind_the_file_gate() {}\n")
        git("add", "-A")
        git("commit", "-qm", "add a test behind the file gate")
        empty_tests = (
            "2026-11-15T16:25:15Z 01E    Compiling jack-cli v0.2.0 (/x)\n"
            "2026-11-15T16:35:18Z 01O      Running tests/tui_pty.rs (target/debug/deps/tui_pty-aa)\n"
            "2026-11-15T16:35:18Z 01O \n"
            "2026-11-15T16:35:18Z 01O running 0 tests\n"
            "2026-11-15T16:35:18Z 01O \n"
            "2026-11-15T16:35:18Z 01O test result: ok. 0 passed; 0 failed; 0 ignored\n"
        )
        (tmp / "h.log").write_text(empty_tests)
        problems = check(file_base, "h.log", "crates")
        if any("added_behind_the_file_gate" in p for p in problems):
            print("SELFTEST FAILED: demanded a test from a file the job compiled to zero tests")
            for p in problems:
                print("   ", p)
            return 1
        print("self-test ok: reports a test behind an uncompiled file-level #[cfg] as unproven")

        # Fixture I: the SAME file, but this job's feature set satisfied the gate and the binary
        # ran its tests — so the missing arm must FAIL. Without this, the excusal above would
        # excuse a test that genuinely should have run: the false green this gate exists to stop.
        ran_tests_trace = (
            "2026-11-15T16:25:15Z 01E    Compiling jack-cli v0.2.0 (/x)\n"
            "2026-11-15T16:31:10Z 01O      Running tests/tui_pty.rs (target/debug/deps/tui_pty-bb)\n"
            "2026-11-15T16:31:10Z 01O \n"
            "2026-11-15T16:31:10Z 01O running 144 tests\n"
            "2026-11-15T16:31:10Z 01O \n"
            "2026-11-15T16:31:10Z 01O test an_existing_pty_gate ... ok\n"
        )
        (tmp / "i.log").write_text(ran_tests_trace)
        problems = check(file_base, "i.log", "crates")
        if not any("added_behind_the_file_gate" in p for p in problems):
            print("SELFTEST FAILED: excused a test from a file-gated binary the trace proves RAN")
            return 1
        print("self-test ok: still demands the test when the trace proves the file's binary ran")

        # Fixture J: a helper fn defined a few lines under a short one-line test is NOT a test.
        # This is the live false red on !1545, !1546 and !1547: `test_names_in_source` matched any
        # `#[test]` within a 5-line window, which ran past the end of the preceding item, so
        # `agent::tests::…::tool_round` — a nested helper returning `Vec<Event>`, defined two lines
        # under a doc comment inside a `#[tokio::test]` fn — was demanded to report a result line
        # the harness never prints for a non-test.
        #
        # Both directions matter: the helper must be EXCUSED, and the real test above it must
        # still be DEMANDED (otherwise this fix would silently stop gating short tests).
        (tmp / "crates/jack-core/src/helper.rs").write_text(
            "#[test]\nfn a_real_test_above_the_helper() {}\n\n"
            "/// A doc comment on the helper.\n"
            "fn helper_right_after_a_short_test() -> Vec<u8> {\n"
            "    vec![]\n"
            "}\n"
        )
        git("add", "-A")
        git("commit", "-qm", "base for the helper-window case")
        helper_base = git("rev-parse", "HEAD").strip()
        (tmp / "crates/jack-core/src/helper.rs").write_text(
            "#[test]\nfn a_real_test_above_the_helper() {}\n\n"
            "/// A doc comment on the helper.\n"
            "fn helper_right_after_a_short_test() -> Vec<u8> {\n"
            "    vec![]\n"
            "}\n\n"
            "#[test]\nfn a_new_test_beside_the_helper() {}\n"
        )
        git("add", "-A")
        git("commit", "-qm", "add a test beside the helper")
        (tmp / "j.log").write_text(
            "2026-11-15T12:25:15Z 01E    Compiling jack-core v0.2.0 (/x)\n"
            "2026-11-15T12:28:57Z 01O test helper::a_new_test_beside_the_helper ... ok\n"
            "2026-11-15T12:28:57Z 01O test helper::a_real_test_above_the_helper ... ok\n"
        )
        problems = check(helper_base, "j.log", "crates")
        if any("helper_right_after_a_short_test" in p for p in problems):
            print("SELFTEST FAILED: counted a helper fn under a short test as a test (the !1546 shape)")
            for p in problems:
                print("   ", p)
            return 1
        # And the real test next to the helper must still be gated: omit it from the trace.
        (tmp / "j2.log").write_text(
            "2026-11-15T12:25:15Z 01E    Compiling jack-core v0.2.0 (/x)\n"
            "2026-11-15T12:28:57Z 01O test helper::a_real_test_above_the_helper ... ok\n"
        )
        problems = check(helper_base, "j2.log", "crates")
        if not any("a_new_test_beside_the_helper" in p for p in problems):
            print("SELFTEST FAILED: stopped gating a real test that shares a file with a helper")
            return 1
        print("self-test ok: ignores a helper under a short test, still gates the tests beside it")

        # Fixture K: a same-named module in ANOTHER crate must not prove this one compiled.
        # The live false red (#591 / pipeline 10471): the `test` job runs
        # `--workspace --features jack-tui/tui`, which cannot compile jack-cli's `turn`
        # (`#[cfg(feature = "live-transport")]`), but `jack-provider`'s `turn` module DOES run
        # there and printed 20 `turn::tests::` lines. Matching module names globally made the
        # gated jack-cli module look proven and demanded a test the job cannot run, failing the
        # whole `test` job for a test that passed in `feature-live-transport`.
        #
        # Both directions are pinned, because either one alone is a lie about the gate:
        #   (i)  another crate's module does NOT vouch for a gated module here  -> excused
        #   (ii) the SAME crate's module DOES                                -> still demanded
        (tmp / "crates/jack-provider/src").mkdir(parents=True, exist_ok=True)
        (tmp / "crates/jack-cli/Cargo.toml").write_text(
            '[package]\nname = "jack-cli"\nversion = "0.2.0"\n\n'
            '[[bin]]\nname = "jack"\npath = "src/main.rs"\n'
        )
        (tmp / "crates/jack-provider/Cargo.toml").write_text(
            '[package]\nname = "jack-provider"\nversion = "0.2.0"\n'
        )
        (tmp / "crates/jack-provider/src/lib.rs").write_text("fn p() {}\n")
        git("add", "-A")
        git("commit", "-qm", "name the crates so binary stems resolve")

        # (i) jack-provider's binary runs a `behind_a_feature` module; jack-cli's stays uncompiled.
        (tmp / "k1.log").write_text(
            "2026-11-15T12:25:15Z 01E    Compiling jack-cli v0.2.0 (/x)\n"
            "2026-11-15T12:28:57Z 01O      Running unittests src/lib.rs "
            "(target/debug/deps/jack_provider-4835f463dfb1c1c0)\n"
            "2026-11-15T12:28:57Z 01O test behind_a_feature::tests::from_the_other_crate ... ok\n"
        )
        problems = check(feature_base, "k1.log", "crates")
        if any("added_behind_the_feature" in p for p in problems):
            print(
                "SELFTEST FAILED: let jack-provider's module vouch for jack-cli's gated module "
                "(the #591 / pipeline 10471 false red)"
            )
            return 1
        print("self-test ok: a same-named module in another crate does not prove this one ran")

        # (ii) ...but jack-cli's OWN binary running that module still counts: omitting the added
        # test there must fail, or the scoping above would excuse a genuinely un-run test.
        (tmp / "k2.log").write_text(
            "2026-11-15T12:25:15Z 01E    Compiling jack-cli v0.2.0 (/x)\n"
            "2026-11-15T12:28:57Z 01O      Running unittests src/main.rs "
            "(target/debug/deps/jack-4ee5f206cdec0be8)\n"
            "2026-11-15T12:28:57Z 01O test behind_a_feature::tests::something_else ... ok\n"
        )
        problems = check(feature_base, "k2.log", "crates")
        if not any("added_behind_the_feature" in p for p in problems):
            print("SELFTEST FAILED: crate-scoping excused a test the owning crate DID run")
            return 1
        print("self-test ok: still demands the test when the owning crate's binary ran the module")

        # Fixture E: a diff that FAILS must be refused, not read as "nothing changed". Both checks
        # are violations of a change set, so an empty-or-unavailable change set passes them
        # vacuously — the same false green by another road (#578).
        if not check("0" * 40 + "does-not-exist", "b.log", "crates"):
            print("SELFTEST FAILED: treated a failed git diff as a clean run")
            return 1
        print("self-test ok: refuses a run whose diff could not be computed")
        return 0
    finally:
        import os
        import shutil

        sys.stderr = real_stderr
        os.chdir(cwd)
        shutil.rmtree(tmp, ignore_errors=True)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--trace", default="target/test-trace.log")
    ap.add_argument("--base", default="")
    ap.add_argument("--sources", default="crates")
    ap.add_argument("--test-cmd", default="")
    ap.add_argument("--report-only", action="store_true")
    ap.add_argument("--self-test", action="store_true")
    ap.add_argument(
        "--verbose-self-test",
        action="store_true",
        help="let the fixtures' `not gated` lines reach stderr (useful when developing the fixtures)",
    )
    args = ap.parse_args(argv)

    if args.self_test:
        # Quiet by default: this path is what CI runs inside the `test` job, and a fixture's
        # `not gated` line must never be mistakable for a verdict about a real file.
        return self_test(quiet=not args.verbose_self_test)

    base = resolve_base(args.base)

    if args.test_cmd:
        Path(args.trace).parent.mkdir(parents=True, exist_ok=True)
        # `pipefail` semantics: a red suite must not be laundered green by the tee.
        with open(args.trace, "wb") as fh:
            proc = subprocess.run(
                ["bash", "-o", "pipefail", "-c", args.test_cmd], stdout=subprocess.PIPE, stderr=subprocess.STDOUT
            )
            fh.write(proc.stdout)
            sys.stdout.buffer.write(proc.stdout)
        if proc.returncode != 0:
            return proc.returncode
        problems = check(base, args.trace, args.sources)
        if problems:
            # Repair rather than merely report: drop the crates that should have recompiled.
            files = changed_files(base, args.sources) or []
            for crate in changed_crates(files, args.sources):
                print(f"integrity: repairing — cargo clean -p {crate}", flush=True)
                subprocess.run(["cargo", "clean", "-p", crate], check=False)
            with open(args.trace, "wb") as fh:
                proc = subprocess.run(
                    ["bash", "-o", "pipefail", "-c", args.test_cmd],
                    stdout=subprocess.PIPE,
                    stderr=subprocess.STDOUT,
                )
                fh.write(proc.stdout)
                sys.stdout.buffer.write(proc.stdout)
            if proc.returncode != 0:
                return proc.returncode
            problems = check(base, args.trace, args.sources)

        if problems:
            for p in problems:
                print(p, file=sys.stderr)
            print(
                "integrity: refusing to call this run green (#578) — a green here would vouch for "
                "tests that never executed",
                file=sys.stderr,
            )
            return 1
        print("integrity: every changed crate was recompiled and every added test reported a result")
        return 0

    problems = check(base, args.trace, args.sources)
    for p in problems:
        print(p, file=sys.stderr)
    if problems and not args.report_only:
        return 1
    if not problems:
        print("integrity: every changed crate was recompiled and every added test reported a result")
    return 0


if __name__ == "__main__":
    sys.exit(main())
