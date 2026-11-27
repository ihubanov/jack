#!/usr/bin/env python3
"""#578 — a feature-gated test module must be REACHABLE by a job that is required to pass.

The hole this closes, measured twice on 2026-11-16:

`mod grep` is `#[cfg(feature = "grep-tool")]` (`crates/jack-tools/src/lib.rs:465`). The required
`test` job runs `cargo test --workspace --features jack-tui/tui`, which does NOT enable
`grep-tool`, so that job compiles `grep.rs` to ZERO tests and still exits 0. On !1530 the `test`
job went green while grepping its full trace for `a_build_cache_is_pruned_and_its_binary_is_never
_read` returned 0 hits. The same class is already on record in-tree: `feature-live-transport`
carries a comment that before its `changes:` list existed, "dynmem's live-transport tests ran in
NO job".

So a green `test` badge is not evidence for any module gated behind a feature that job does not
enable. Whether such a module is covered at all has, until now, rested on hand-maintained
`changes:` path lists in `.gitlab-ci.yml` — a list a lane must remember to update, which is not an
invariant.

WHAT IS DERIVED, NOT LISTED
    * the gated modules, from the Rust source (`#[cfg(feature = "X")] mod Y;`, and the whole-file
      `#![cfg(...)]` form on integration tests);
    * which of them actually contain tests (a gated module with no tests cannot be vacuous);
    * which features CI enables, parsed from `.gitlab-ci.yml` — without importing `yaml`, because
      the `test` job's image is `rust:1-bookworm`, which carries no PyYAML. A missing parser
      dependency must never silently pass; `parse_ci_jobs` FAILS LOUDLY if it finds no jobs;
    * which paths would TRIGGER those jobs, from the same file's `rules: changes:` globs, with the
      `*rust-inputs`-style anchors resolved and git-glob semantics applied. A job that enables a
      feature but does not trigger on the module's path runs none of its tests when that file
      changes, so enabling alone is not coverage.

WHAT IT DOES AND DOES NOT PROVE
    It proves REACHABILITY: some job that is required to pass enables the module's feature. It
    does NOT prove that job ran on this particular pipeline, nor that the module's tests executed.
    Execution is the separate arm in `scripts/ci-test-integrity.py`, which reads the trace. The two
    are complementary and neither subsumes the other; this file says so rather than implying more.

THE DECLARED-GAP FILE is the point, following `ops/surface-coverage-gate.sh`: a threshold rots the
first time someone bumps it, whereas requiring each gap to be DECLARED ITEM BY ITEM forces a
visible edit. RED when a gated module with tests is uncovered and undeclared; RED when a declared
gap is no longer a gap (its declaration is stale); GREEN only when the two agree exactly. This is
what lets the gate land green on a `main` that already has real gaps (`herdr`, `provider-msg`)
without pretending those gaps are acceptable.

Exit: 0 GREEN; 1 RED; 2 usage/precondition error.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

# `#[cfg(feature = "grep-tool")]` immediately above a `mod` declaration, at most 3 lines up — the
# same window `ci-test-integrity.py` uses, so the two gates agree on what "gated" means.
CFG_FEATURE = re.compile(r'#\[cfg\(\s*feature\s*=\s*"([A-Za-z0-9_-]+)"')
MOD_DECL = re.compile(r"^\s*(?:pub\s+)?mod\s+([A-Za-z0-9_]+)\s*;")
# A whole integration-test file behind `#![cfg(all(feature = "tui", unix))]`.
FILE_CFG_FEATURE = re.compile(r'^\s*#!\[cfg[!(].*?feature\s*=\s*"([A-Za-z0-9_-]+)"')
TEST_ATTR = re.compile(r"^\s*#\[(?:tokio::)?test\b")

# `--features a,b` and `--features=a,b`, but NOT `--all-features`: an `--all-features` job does
# enable every feature, and is handled separately because it names none of them.
FEATURES_ARG = re.compile(r"--features?[=\s]+([A-Za-z0-9_/,.-]+)")
ALL_FEATURES_ARG = re.compile(r"--all-features\b")
# A top-level YAML key: column 0, ends with a colon, no indentation.
JOB_KEY = re.compile(r"^([A-Za-z0-9_.-]+):\s*$")


def count_tests(text: str) -> int:
    """`#[test]` / `#[tokio::test]` attributes in one file's text."""
    return sum(1 for line in text.splitlines() if TEST_ATTR.match(line))


def attached_attributes(lines: list[str], i: int) -> list[str]:
    """The attribute lines attached to the item declared at line `i`.

    Walks BACKWARDS over contiguous attribute lines and doc comments only, stopping at the first
    other line — because that is exactly what an attribute applies to in Rust: the single next
    item. A fixed-size lookback window is WRONG and this gate proved it the hard way: on
    `crates/jack-tui/src/lib.rs`

        #[cfg(feature = "herdr")]       <- 43, gates ONLY the next item
        pub mod herdr;                  <- 44
        pub mod highlight;              <- 45  NOT gated
        pub mod keymap;                 <- 46  NOT gated
        #[cfg(feature = "tui")]
        pub mod tui;

    a 3-line window attributed `herdr` to `highlight` and `keymap`, reporting 34 tests as
    uncovered that the required `test` job's trace shows DID run (`highlight::` 7, `keymap::` 27).
    A gate that reds a green tree is worse than no gate, so the association is now exact.
    """
    attrs: list[str] = []
    j = i - 1
    while j >= 0:
        stripped = lines[j].strip()
        if not stripped or stripped.startswith("//"):
            # A comment between attributes and the item does not detach them; a blank line ends
            # nothing either (rustfmt keeps attribute blocks tight, and a doc comment may sit
            # inside one). Continue, but never cross a real code line.
            if stripped.startswith("//") or not stripped:
                j -= 1
                continue
        if stripped.startswith("#["):
            attrs.append(stripped)
            j -= 1
            continue
        break
    return attrs


def gated_module_tests(crates_dir: Path) -> dict[tuple[str, str, str], int]:
    """`(crate, feature, module) -> test count` for every gated module that declares tests.

    A gated module with zero tests is EXCLUDED: nothing can fail to execute in it, so demanding
    job coverage for it would be noise, and noise is what gets a gate disabled.
    """
    found: dict[tuple[str, str, str], int] = {}
    for crate_dir in sorted(p for p in crates_dir.glob("*/") if p.is_dir()):
        crate = crate_dir.name
        for root_name in ("lib.rs", "main.rs"):
            root = crate_dir / "src" / root_name
            if not root.is_file():
                continue
            lines = root.read_text(errors="replace").splitlines()
            for i, line in enumerate(lines):
                decl = MOD_DECL.match(line)
                if not decl:
                    continue
                cfg = CFG_FEATURE.search(" ".join(attached_attributes(lines, i)))
                if not cfg:
                    continue
                module = decl.group(1)
                mod_file = crate_dir / "src" / f"{module}.rs"
                if not mod_file.is_file():
                    mod_dir = crate_dir / "src" / module / "mod.rs"
                    mod_file = mod_dir if mod_dir.is_file() else None
                if mod_file is None:
                    continue
                n = count_tests(mod_file.read_text(errors="replace"))
                if n:
                    found[(crate, cfg.group(1), module)] = n
    return found


def file_gated_test_files(crates_dir: Path) -> dict[tuple[str, str, str], int]:
    """`(crate, feature, stem) -> test count` for integration tests gated by a whole-file `#![cfg]`."""
    found: dict[tuple[str, str, str], int] = {}
    for path in sorted(crates_dir.glob("*/tests/*.rs")):
        crate = path.parent.parent.name
        text = path.read_text(errors="replace")
        cfg = None
        for line in text.splitlines():
            stripped = line.strip()
            if not stripped:
                continue
            m = FILE_CFG_FEATURE.match(stripped)
            if m:
                cfg = m.group(1)
                break
            # Only the inner-attribute zone at the top is legal; stop at the first real code line
            # so a `#![cfg]` quoted further down cannot be mistaken for the file's own gate.
            if not (stripped.startswith("//") or stripped.startswith("#![")):
                break
        if not cfg:
            continue
        n = count_tests(text)
        if n:
            found[(crate, cfg, path.stem)] = n
    return found


def strip_yaml_comment(line: str) -> str:
    """Drop a trailing `#` comment, respecting simple quoting.

    Load-bearing: `.gitlab-ci.yml` discusses features in PROSE. Line 1932's neighbourhood explains
    the dynmem hole in a comment, and the release job's comment mentions
    `cargo build --workspace --all-features`. Counting a comment as coverage would make this gate
    vacuously green — the exact failure mode it exists to catch.
    """
    out: list[str] = []
    in_single = in_double = False
    for i, ch in enumerate(line):
        if ch == "'" and not in_double:
            in_single = not in_single
        elif ch == '"' and not in_single:
            in_double = not in_double
        elif ch == "#" and not in_single and not in_double and (i == 0 or line[i - 1] in " \t"):
            break
        out.append(ch)
    return "".join(out)


# A command that RUNS tests. A `cargo build --features X` job compiles X but executes nothing, so
# it is not coverage: the module's tests still never run. Only these lines may contribute.
TEST_RUN = re.compile(r"\bcargo\s+(?:test|nextest)\b")
# `--no-run` builds the test BINARIES and executes none of their tests, so it is the same false
# green as `cargo build`: the module compiles and every one of its tests stays unexecuted. It
# matches TEST_RUN, so excluding it has to be explicit — `export-test-compile` consists solely of
# `cargo test --no-run --workspace --features jack-tui/tui` and was credited for the 147
# `jack-tui/tui` tests it never ran.
NO_RUN = re.compile(r"--no-run\b")
# `jack-dynmem = { path = "...", features = ["provider-msg"] }` — a DEPENDENCY declaration. Its
# features are enabled for every build of the depending crate, with no CLI flag involved, which is
# why reading `--features` alone under-reports coverage (it false-redded `resident` on the trace:
# jack-core and jack-cli both declare `jack-dynmem` with `provider-msg`, so its 13 tests DO run).
DEP_FEATURES = re.compile(r"features\s*=\s*\[([^\]]*)\]")


def dependency_declared_features(crates_dir: Path, workspace_root: Path) -> set[str]:
    """Features enabled by a DEPENDENCY declaration in any workspace member's Cargo.toml.

    Every workspace member is built by `cargo test --workspace`, so a feature any member turns on
    for a path dependency is genuinely compiled and its tests genuinely run. The trace is the
    arbiter: it shows 13 `resident::` tests in the required job, which is what makes this rule
    evidence rather than inference.
    """
    features: set[str] = set()
    manifests = list(crates_dir.glob("*/Cargo.toml"))
    root = workspace_root / "Cargo.toml"
    if root.is_file():
        manifests.append(root)
    for manifest in manifests:
        for line in manifest.read_text(errors="replace").splitlines():
            code = strip_yaml_comment(line)
            if "=" not in code:
                continue
            for m in DEP_FEATURES.finditer(code):
                for token in m.group(1).split(","):
                    token = token.strip().strip("'\"`")
                    if token and not token.startswith("-"):
                        features.add(token)
    return features


# `changes:` entries that name paths, in all four shapes `.gitlab-ci.yml` actually uses:
#   changes: *rust-inputs              (an anchor ref)
#   - changes: *rust-inputs            (an anchor ref inside a `rules:` list)
#   changes: ["crates/**/*", ...]      (inline)
#   - changes: ["crates/**/*", ...]    (inline inside a `rules:` list)
#   changes:                           (block list on the following lines)
# The optional leading `- ` is load-bearing: EVERY rule form in this file is a list item, so a
# pattern anchored tightly to `^\s*changes:` parsed none of them and left `changes=None`, which
# this gate reads as "triggers on any path" — silently permissive, the wrong direction to fail.
ANCHOR_DEF = re.compile(r"^([.A-Za-z0-9_-]+):\s*&([A-Za-z0-9_-]+)\s*$")
ANCHOR_REF = re.compile(r"^\s*(?:-\s*)?changes:\s*\*([A-Za-z0-9_-]+)\s*$")
CHANGES_INLINE = re.compile(r"^\s*(?:-\s*)?changes:\s*\[(.*)\]\s*$")
CHANGES_BLOCK = re.compile(r"^\s*(?:-\s*)?changes:\s*$")
LIST_ITEM = re.compile(r"^\s*-\s*(.+?)\s*$")
QUOTED = re.compile(r'"([^"]*)"|\'([^\']*)\'')
# Only a LITERAL `--workspace` builds every member, which is the premise of the dependency-declared
# credit below. `-p jack-cli` builds ONE crate and runs only its test targets, so it cannot turn a
# dependency declaration into coverage; matching `-p` here credited `jack-dynmem/resident` to
# single-package runs that never compiled the module under the only feature its tests need.
WORKSPACE_ARG = re.compile(r"--workspace\b")


def glob_to_regex(glob: str) -> re.Pattern:
    """Translate a `.gitlab-ci.yml` `changes:` glob into a regex over repo-relative paths.

    `**/` matches zero or more directories (so `crates/**/*` covers `crates/jack-tools/src/a.rs`
    AND a hypothetical `crates/a.rs`), `*` matches within one path segment, `?` one character. Git's
    own semantics, not `fnmatch`'s: under `fnmatch` a `*` would cross `/` and every glob would match
    everything, silently turning this whole arm green.
    """
    out: list[str] = []
    i = 0
    while i < len(glob):
        if glob.startswith("**/", i):
            out.append("(?:.*/)?")
            i += 3
        elif glob.startswith("**", i):
            out.append(".*")
            i += 2
        elif glob[i] == "*":
            out.append("[^/]*")
            i += 1
        elif glob[i] == "?":
            out.append("[^/]")
            i += 1
        else:
            out.append(re.escape(glob[i]))
            i += 1
    return re.compile("^" + "".join(out) + "$")


def triggers(changes: list[str] | None, paths: list[str]) -> bool:
    """Does a job with this `changes:` list run when one of `paths` changes?

    `None` means the job has no `changes:` restriction and runs on every pipeline. An empty list is
    the degenerate `changes:` that never matches, which is correctly NOT a trigger.
    """
    if changes is None:
        return True
    patterns = [glob_to_regex(g) for g in changes]
    return any(p.match(path) for p in patterns for path in paths)


def module_paths(crates_dir: Path, crate: str, name: str, *, is_file: bool) -> list[str]:
    """Repo-relative source paths whose change should re-run this module's tests."""
    if is_file:
        return [f"crates/{crate}/tests/{name}.rs"]
    candidates = [f"crates/{crate}/src/{name}.rs"]
    mod_dir = crates_dir / crate / "src" / name
    if mod_dir.is_dir():
        candidates += [f"crates/{crate}/src/{name}/{p.name}" for p in sorted(mod_dir.glob("*.rs"))]
    return candidates


def parse_ci_jobs(ci_text: str) -> dict[str, dict]:
    """Per job: `features` enabled by its TEST commands, `allow_failure`, and `changes` globs.

    `changes is None` means the job carries no `changes:` restriction — it runs on every pipeline,
    so it triggers on any path. `changes` as a list is the resolved path set, with the
    `*rust-inputs`-style anchor expanded: a hand-parse that treated `*rust-inputs` as an opaque
    string would conclude the job never triggers, which is the opposite of the truth and would red
    every job that uses the anchor.

    Why this exists at all (#578, second arm): enabling a feature is not enough. A job that enables
    `grep-tool` but whose `changes:` excludes `crates/jack-tools/**` will NOT run when `grep.rs`
    changes, so the module changes and its tests never execute — the same false green, reached
    through `rules:` instead of through the feature table. Both arms are derived from the tree.
    """
    jobs: dict[str, dict] = {}
    anchors: dict[str, list[str]] = {}
    job: str | None = None
    anchor: str | None = None
    mode = ""
    for raw in ci_text.splitlines():
        line = strip_yaml_comment(raw)
        if not line.strip():
            continue
        anchor_def = ANCHOR_DEF.match(line)
        if anchor_def and not line.startswith(" "):
            anchor, job, mode = anchor_def.group(2), None, "anchor"
            anchors.setdefault(anchor, [])
            continue
        key = JOB_KEY.match(line)
        if key:
            job, anchor, mode = key.group(1), None, "job"
            jobs.setdefault(
                job, {"features": set(), "allow_failure": False, "changes": None, "workspace": False}
            )
            continue
        if mode == "anchor":
            item = LIST_ITEM.match(line)
            if item:
                for q in QUOTED.finditer(item.group(1)):
                    anchors[anchor].append(q.group(1) or q.group(2))
            continue
        if job is None:
            continue
        rec = jobs[job]
        if re.match(r"^\s+allow_failure:\s*true\b", line):
            rec["allow_failure"] = True
        ref = ANCHOR_REF.match(line)
        if ref:
            rec["changes"] = list(anchors.get(ref.group(1), []))
            mode = "job"
            continue
        inline = CHANGES_INLINE.match(line)
        if inline:
            rec["changes"] = [q.group(1) or q.group(2) for q in QUOTED.finditer(inline.group(1))]
            mode = "changes"
            continue
        if CHANGES_BLOCK.match(line):
            rec["changes"] = []
            mode = "changes"
            continue
        if mode == "changes":
            item = LIST_ITEM.match(line)
            if item:
                for q in QUOTED.finditer(item.group(1)):
                    rec["changes"].append(q.group(1) or q.group(2))
                continue
            mode = "job"
        if TEST_RUN.search(line) and not NO_RUN.search(line):
            # `--workspace` (or `-p` naming several packages) is what makes a DEPENDENCY-declared
            # feature reach this module: the run builds every member. A `-p <one crate>` run does
            # not, so it cannot be credited by the implicit rule in `check()`.
            if WORKSPACE_ARG.search(line):
                rec["workspace"] = True
            if ALL_FEATURES_ARG.search(line):
                rec["features"].add("*")
            for m in FEATURES_ARG.finditer(line):
                for token in m.group(1).split(","):
                    token = token.strip().strip("`'\"")
                    if not token or token.startswith("-"):
                        continue
                    # `jack-tui/tui` names a feature on another crate; keep the feature half too,
                    # so both spellings match a `(crate, feature)` pair.
                    rec["features"].add(token)
                    if "/" in token:
                        rec["features"].add(token.split("/", 1)[1])
    if not any(r["features"] for r in jobs.values()):
        raise RuntimeError(
            "no `cargo test`/`cargo nextest` --features command found in .gitlab-ci.yml — the "
            "parser is reading a file it does not understand, so it cannot judge coverage "
            "(refusing to pass silently)"
        )
    return jobs


def read_gaps(path: Path) -> set[tuple[str, str, str]]:
    """Declared gaps: `crate<TAB>feature<TAB>name<TAB>reason`, `#` comments and blanks ignored."""
    gaps: set[tuple[str, str, str]] = set()
    if not path.is_file():
        return gaps
    for raw in path.read_text().splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split("\t")
        if len(parts) < 3:
            raise SystemExit(
                f"gated-coverage: malformed declaration in {path}: {raw!r} — expected "
                "crate<TAB>feature<TAB>name<TAB>reason"
            )
        gaps.add((parts[0], parts[1], parts[2]))
    return gaps


def check(crates_dir: Path, ci_path: Path, gaps_path: Path) -> list[str]:
    """Findings that make coverage unproven; empty means the declared gap list is exact.

    A module counts as covered when SOME REQUIRED job satisfies BOTH arms, both derived:

      1. it enables the module's feature — on a test-running command line, or implicitly by a
         dependency declaration plus `--workspace` (see `dependency_declared_features`);
      2. it TRIGGERS on the module's own source path. Enabling a feature is worthless if the job's
         `changes:` globs exclude that path: the file changes, the job does not run, and the tests
         never execute — the same false green reached through `rules:` instead of the feature table.
         This arm is what the supervisor asked for in place of a hand-maintained list.
    """
    jobs = parse_ci_jobs(ci_path.read_text(errors="replace"))
    dep_features = dependency_declared_features(crates_dir, crates_dir.parent)
    modules = gated_module_tests(crates_dir)
    files = file_gated_test_files(crates_dir)
    declared = read_gaps(gaps_path)

    uncovered: dict[tuple[str, str, str], str] = {}
    for key in sorted(set(modules) | set(files)):
        crate, feature, name = key
        n = modules.get(key) or files.get(key) or 0
        paths = module_paths(crates_dir, crate, name, is_file=key in files)

        enabling: list[str] = []
        for job_name, rec in jobs.items():
            if rec["allow_failure"]:
                continue
            explicit = "*" in rec["features"] or feature in rec["features"] or (
                f"{crate}/{feature}" in rec["features"]
            )
            # A dependency declaration turns the feature on for a workspace-wide test run: that
            # build compiles the module and runs the depending workspace's test targets. It does
            # NOT cover a `-p <other-crate>` job, which runs only that crate's tests.
            implicit = feature in dep_features and rec["workspace"]
            if explicit or implicit:
                enabling.append(job_name)

        if not enabling:
            uncovered[key] = (
                f"no required CI job enables feature \"{feature}\""
            )
            continue
        if not any(triggers(jobs[j]["changes"], paths) for j in enabling):
            changing = sorted(
                j for j in enabling if jobs[j]["changes"] is not None
            )
            shown = ", ".join(f"`{j}`" for j in changing) or "the enabling job"
            uncovered[key] = (
                f"job(s) enabling \"{feature}\" ({shown}) never trigger on {paths[0]}, so changing "
                "that file runs none of these tests"
            )

    problems: list[str] = []
    for crate, feature, name in sorted(set(uncovered) - declared):
        n = modules.get((crate, feature, name)) or files.get((crate, feature, name)) or 0
        problems.append(
            f"gated-coverage: UNCOVERED — {crate} gated module '{name}' holds {n} test(s) but "
            f"{uncovered[(crate, feature, name)]}; they compile to zero (or run nowhere) and a "
            "green job says nothing about them (#578)"
        )
    for crate, feature, name in sorted(declared - set(uncovered)):
        problems.append(
            f"gated-coverage: STALE declaration — {crate} '{name}' (feature \"{feature}\") is no "
            "longer an uncovered gap; remove it from the declared-gap file"
        )
    return problems


def self_test(quiet: bool = False) -> int:  # noqa: ARG001 - kept for CLI symmetry
    """Prove the gate FIRES before trusting it to pass (§6.4.1): a guard only ever seen to pass
    is a claim, not a gate.
    """
    import tempfile

    tmp = Path(tempfile.mkdtemp())
    try:
        crates = tmp / "crates"
        (crates / "jack-tools/src").mkdir(parents=True)
        (crates / "jack-tools/src/lib.rs").write_text(
            '#[cfg(feature = "grep-tool")]\nmod grep;\n'
        )
        (crates / "jack-tools/src/grep.rs").write_text(
            "#[test]\nfn a_pruned_walk_charges_21_bytes() {}\n"
        )
        ci = tmp / ".gitlab-ci.yml"
        ci.write_text(
            "test:\n  script:\n    - cargo test --workspace --features jack-tui/tui\n"
            "feature-grep-tool:\n  script:\n    - cargo test -p jack-tools --features grep-tool\n"
        )
        gaps = tmp / "gaps.txt"
        gaps.write_text("# empty\n")

        # 1. covered by a job that enables the feature -> GREEN.
        if check(crates, ci, gaps):
            print("SELFTEST FAILED: red on a gated module a job does enable")
            for p in check(crates, ci, gaps):
                print("   ", p)
            return 1
        print("self-test ok: a gated module with a covering job is GREEN")

        # 2. the job that enables it disappears -> must RED, naming the module and feature.
        ci.write_text("test:\n  script:\n    - cargo test --workspace --features jack-tui/tui\n")
        problems = check(crates, ci, gaps)
        if not any("grep" in p and "grep-tool" in p and "UNCOVERED" in p for p in problems):
            print("SELFTEST FAILED: did not red an uncovered gated module")
            for p in problems:
                print("   ", p)
            return 1
        print("self-test ok: reds a gated module no job enables")

        # 3. declaring it makes it GREEN (the declared-gap file is honoured) ...
        gaps.write_text("jack-tools\tgrep-tool\tgrep\tdeclared for this fixture\n")
        if check(crates, ci, gaps):
            print("SELFTEST FAILED: a declared gap did not restore GREEN")
            for p in check(crates, ci, gaps):
                print("   ", p)
            return 1
        print("self-test ok: a declared gap is accepted")

        # 4. ... and putting the job BACK makes that declaration STALE -> must RED.
        ci.write_text(
            "feature-grep-tool:\n  script:\n    - cargo test -p jack-tools --features grep-tool\n"
        )
        problems = check(crates, ci, gaps)
        if not any("STALE" in p for p in problems):
            print("SELFTEST FAILED: did not red a declaration whose gap closed")
            for p in problems:
                print("   ", p)
            return 1
        print("self-test ok: reds a stale declaration")

        # 5. an allow_failure job does not count as coverage. `--all-features`, which does cover
        #    everything, is the separate escape hatch and is proven in case 6.
        gaps.write_text("")
        ci.write_text(
            'feature-herdr:\n  allow_failure: true\n  script:\n'
            "    - cargo test -p jack-tui --features herdr\n"
        )
        # `herdr` is a different crate's feature; point the fixture at it to isolate the rule.
        (crates / "jack-tui/src").mkdir(parents=True, exist_ok=True)
        (crates / "jack-tui/src/lib.rs").write_text('#[cfg(feature = "herdr")]\nmod herdr;\n')
        (crates / "jack-tui/src/herdr.rs").write_text("#[test]\nfn one() {}\n")
        problems = check(crates, ci, gaps)
        if not any("herdr" in p and "UNCOVERED" in p for p in problems):
            print("SELFTEST FAILED: counted an allow_failure job as coverage")
            for p in problems:
                print("   ", p)
            return 1
        print("self-test ok: an allow_failure job is not coverage")

        # 6. THE TRIGGER ARM (#578, second half). A job that ENABLES the feature but whose
        #    `changes:` list excludes the module's path never runs when that module changes, so the
        #    edit lands and the tests never execute. Without this case the arm would only ever have
        #    been seen to pass — which is a claim, not a gate.
        gaps.write_text("")
        # Retire case 5's fixture, or it reds here for the wrong reason and this case would pass
        # for a cause it is not testing (observed: it did exactly that).
        (crates / "jack-tui/src/herdr.rs").unlink(missing_ok=True)
        (crates / "jack-tui/src/lib.rs").unlink(missing_ok=True)
        (crates / "jack-tools/src/lib.rs").write_text('#[cfg(feature = "grep-tool")]\nmod grep;\n')
        ci.write_text(
            "feature-grep-tool:\n"
            "  script:\n"
            "    - cargo test -p jack-tools --features grep-tool\n"
            "  rules:\n"
            "    - changes: [\"crates/jack-core/**/*\"]\n"
        )
        problems = check(crates, ci, gaps)
        if not any("UNCOVERED" in p and "never trigger" in p for p in problems):
            print("SELFTEST FAILED: credited a job whose changes: excludes the module path")
            for p in problems:
                print("   ", p)
            return 1
        print("self-test ok: reds an enabling job that never triggers on the module path")

        # 6b. the same job with the module's own path back in `changes:` -> GREEN, so case 6 is
        #     failing for the trigger reason and not because the feature stopped being enabled.
        ci.write_text(
            "feature-grep-tool:\n"
            "  script:\n"
            "    - cargo test -p jack-tools --features grep-tool\n"
            "  rules:\n"
            "    - changes: [\"crates/jack-tools/**/*\"]\n"
        )
        if check(crates, ci, gaps):
            print("SELFTEST FAILED: red on a job that enables the feature AND triggers")
            for p in check(crates, ci, gaps):
                print("   ", p)
            return 1
        print("self-test ok: GREEN once the module path is in the job's changes:")

        # 7. `--no-run` must NOT count as running tests. It matches TEST_RUN, so a job made only of
        #    `cargo test --no-run --workspace --features X` compiled X and executed none of its
        #    tests — `export-test-compile` was credited for all 147 `jack-tui/tui` tests that way.
        gaps.write_text("")
        ci.write_text(
            "test:\n  script:\n"
            "    - cargo test --workspace --features jack-tui/tui\n"
            "export-test-compile:\n  script:\n"
            "    - cargo test --no-run --workspace --features jack-tools/grep-tool\n"
        )
        problems = check(crates, ci, gaps)
        if not any("grep-tool" in p and "UNCOVERED" in p for p in problems):
            print("SELFTEST FAILED: credited a --no-run (compile-only) job as coverage")
            for p in problems:
                print("   ", p)
            return 1
        print("self-test ok: a --no-run (compile-only) job is not coverage")

        # 7b. dropping `--no-run` from the same job -> GREEN, so case 7 fails for the compile-only
        #     reason and not because the job stopped enabling the feature.
        ci.write_text(
            "test:\n  script:\n"
            "    - cargo test --workspace --features jack-tui/tui\n"
            "export-test-compile:\n  script:\n"
            "    - cargo test --workspace --features jack-tools/grep-tool\n"
        )
        if check(crates, ci, gaps):
            print("SELFTEST FAILED: red on the same job once --no-run is gone")
            for p in check(crates, ci, gaps):
                print("   ", p)
            return 1
        print("self-test ok: GREEN once the same job drops --no-run")

        # 8. A dependency-declared feature is credited only for a LITERAL `--workspace` run.
        #    `-p jack-cli` builds one crate and runs only its test targets, so it cannot turn a
        #    dependency declaration into coverage. WORKSPACE_ARG used to match `-p jack-`, which
        #    credited `jack-dynmem/resident` to single-package runs that never compiled it with the
        #    `provider-msg` feature its 13 tests need.
        gaps.write_text("")
        (crates / "jack-tools/src/grep.rs").unlink(missing_ok=True)
        (crates / "jack-tools/src/lib.rs").write_text("")
        (crates / "jack-dynmem/src").mkdir(parents=True, exist_ok=True)
        (crates / "jack-dynmem/src/lib.rs").write_text(
            '#[cfg(feature = "provider-msg")]\nmod resident;\n'
        )
        (crates / "jack-dynmem/src/resident.rs").write_text("#[test]\nfn thirteen() {}\n")
        (crates / "jack-cli").mkdir(parents=True, exist_ok=True)
        (crates / "jack-cli/Cargo.toml").write_text(
            '[dependencies]\njack-dynmem = { path = "../jack-dynmem", features = ["provider-msg"] }\n'
        )
        ci.write_text(
            "feature-tui:\n  script:\n"
            "    - cargo test -p jack-tui --features tui\n"
            "single-package:\n  script:\n"
            "    - cargo test -p jack-cli\n"
        )
        problems = check(crates, ci, gaps)
        if not any("provider-msg" in p and "UNCOVERED" in p for p in problems):
            print("SELFTEST FAILED: credited a dependency-declared feature on a single-package run")
            for p in problems:
                print("   ", p)
            return 1
        print("self-test ok: a single-package run does not credit a dependency-declared feature")

        # 8b. the same run made `--workspace` -> GREEN, which is the premise the credit rests on.
        ci.write_text(
            "feature-tui:\n  script:\n"
            "    - cargo test -p jack-tui --features tui\n"
            "single-package:\n  script:\n"
            "    - cargo test --workspace -p jack-cli\n"
        )
        if check(crates, ci, gaps):
            print("SELFTEST FAILED: red on a real --workspace run of a dependency-declared feature")
            for p in check(crates, ci, gaps):
                print("   ", p)
            return 1
        print("self-test ok: GREEN on a literal --workspace run of a dependency-declared feature")
        return 0
    finally:
        import shutil

        shutil.rmtree(tmp, ignore_errors=True)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--sources", default="crates")
    ap.add_argument("--ci", default=".gitlab-ci.yml")
    ap.add_argument("--gaps", default="ops/gated-coverage-known-gaps.txt")
    ap.add_argument("--self-test", action="store_true")
    args = ap.parse_args(argv)

    if args.self_test:
        return self_test()

    try:
        problems = check(Path(args.sources), Path(args.ci), Path(args.gaps))
    except RuntimeError as exc:
        print(f"gated-coverage: {exc}", file=sys.stderr)
        return 2
    except SystemExit as exc:
        print(exc, file=sys.stderr)
        return 2

    for p in problems:
        print(p, file=sys.stderr)
    if problems:
        print(
            "gated-coverage: refusing to call feature coverage green (#578) — a module gated "
            "behind a feature no required job enables compiles to zero tests",
            file=sys.stderr,
        )
        return 1
    print(
        "gated-coverage: every feature-gated test module is either covered by a required job or "
        "explicitly declared as a known gap"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
