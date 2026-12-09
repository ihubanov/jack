#!/usr/bin/env python3
"""#879 — the pipeline-shaped DRY RUN for feature-gated test compilation.

THE HOLE. Main pipeline 13470 went red on `msrv-floor` after !2062 merged GREEN. !2062 added a
`#[cfg(feature = "tui")]` test double that did not compile (E0195, E0559). Nothing on the MR
compiled it: `test` and `fmt-clippy` build the default features, and the one job that builds
`--all-targets --features tui` (`msrv-floor`) is path-gated on manifests only, so a source edit
never created it. Feature-gated test code could therefore reach `main` uncompiled.

WHAT CHANGED SINCE THE ISSUE WAS FILED, and why this tool is not the whole fix: #884 folded
`feature-tui`/`feature-live-transport` into `test`, which now runs a union compile
(`cargo build -p jack-cli --features tui --tests --bins`) on any `crates/**` change. So the `tui`
and `live-transport` legs of jack-cli ARE reached on an MR today.

WHAT IS STILL OPEN, and what `feature-compile` (the job this tool plans) closes: the OTHER four
legs — `jack-tools` `webfetch`, `jack-tools` `grep-tool`, `jack-sandbox` `linux-sandbox`,
`jack-mcp` `remote-transport` — are created only by their own crate's paths. A change to a crate
they depend on (`jack-core`, `jack-graph`, `jack-tools` for the sandbox leg, …) compiles none of
them, so gated test code there can merge uncompiled exactly as !2062 did.

WHAT THIS PROVES, and how. The affected legs are DERIVED from the tree, not listed here: a leg is
affected by a changed path when the path is in a crate that carries `cfg(feature = "<leg>")` code,
or in a crate that crate depends on (its dependency closure). The judgement of whether the job is
CREATED is read from `.gitlab-ci.yml`'s own `rules:`/`changes:` globs, with the anchors resolved —
the same parser shape as `ops/gated-test-coverage.py`, and for the same reason: a hand-listed set
rots the first time a path moves.

It proves REACHABILITY and CREATION. It does not compile anything itself — the job does. The three
proofs the issue demands are `--assert` modes, so they can be re-run rather than trusted:

    --assert tui-only-compiles     a `tui_pty.rs`-only change plans the `tui` leg AND creates the job
    --assert docs-only-adds-nothing  a docs-only change plans no leg and creates no job
    --assert-parity                the job's rules are identical on the MR and main shapes, so a
                                   main-shaped pipeline is not narrowed (ci-shape-parity RULE B)

`--self-test` replays the !2062 shape against a throwaway tree and requires the derivation to name
`tui`, so a tool that can only ever agree with itself is not mistaken for a gate (§6.4.1).

Exit: 0 OK; 1 RED/assertion failure; 2 usage or precondition error.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
CI_REL = ".gitlab-ci.yml"

# The seven sets `msrv-floor` owns, as (crate, feature). Kept as data because each is a real build
# variant; the CONSUMER crates for each are derived below, never listed.
LEGS: list[tuple[str, str]] = [
    ("jack-cli", ""),
    ("jack-cli", "live-transport"),
    ("jack-cli", "tui"),
    ("jack-sandbox", "linux-sandbox"),
    ("jack-tools", "webfetch"),
    ("jack-tools", "grep-tool"),
    ("jack-mcp", "remote-transport"),
]

JOB = "feature-compile"

ANCHOR_DEF = re.compile(r"^\.([A-Za-z0-9_-]+):\s*&\1\s*$")
JOB_KEY = re.compile(r"^([A-Za-z0-9_.-]+):\s*$")
# The `(?:-\s*)?` prefix is load-bearing: an arm may be written as a list item (`- changes:`) or as
# a plain key, and matching only the latter read every real `rules:` arm as unrestricted.
ANCHOR_REF = re.compile(r"^\s*(?:-\s*)?changes:\s*\*([A-Za-z0-9_-]+)\s*$")
CHANGES_INLINE = re.compile(r"^\s*(?:-\s*)?changes:\s*\[(.*)\]\s*$")
CHANGES_BLOCK = re.compile(r"^\s*(?:-\s*)?changes:\s*$")
LIST_ITEM = re.compile(r"^\s*-\s*(.+?)\s*$")
# A `rules:` list can exist only under that key, and each arm starts with a mapping key. Both are
# needed to tell a rule arm from the job's own `stage:`/`extends:` lines.
RULES_KEY = re.compile(r"^  rules:\s*$")
ARM_START = re.compile(r"^\s+-\s*(if|changes|exists|when|allow_failure)\s*:(.*)$")
QUOTED = re.compile(r"\"([^\"]*)\"|'([^']*)'")


def strip_yaml_comment(line: str) -> str:
    out, quote = [], ""
    for ch in line:
        if quote:
            if ch == quote:
                quote = ""
        elif ch in "\"'":
            quote = ch
        elif ch == "#":
            break
        out.append(ch)
    return "".join(out).rstrip()


def glob_to_regex(glob: str) -> re.Pattern:
    """Git's `changes:` semantics, not `fnmatch`'s — under fnmatch `*` crosses `/`."""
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


def job_rules(ci_text: str, job: str) -> list[dict]:
    """The job's rule arms, in file order: each `{"if": str|None, "changes": [glob]|None}`.

    `changes` None means the arm carries no path restriction (it matches on the `if:` alone).
    """
    arms: list[dict] = []
    anchors: dict[str, list[str]] = {}
    cur_job: str | None = None
    cur_anchor: str | None = None
    mode = ""
    in_rules = False
    arm: dict | None = None
    for raw in ci_text.splitlines():
        line = strip_yaml_comment(raw)
        if not line.strip():
            continue
        m = ANCHOR_DEF.match(line)
        if m:
            cur_anchor = m.group(1)
            cur_job = None
            anchors.setdefault(cur_anchor, [])
            mode = "anchor"
            in_rules = False
            continue
        m = JOB_KEY.match(line)
        if m:
            cur_job = m.group(1)
            cur_anchor = None
            mode = "job"
            in_rules = False
            arm = None
            continue
        if mode == "anchor" and cur_anchor:
            item = LIST_ITEM.match(line)
            if item:
                for q in QUOTED.finditer(item.group(1)):
                    anchors[cur_anchor].append(q.group(1) or q.group(2))
            continue
        if cur_job != job:
            continue
        # An arm exists ONLY under `rules:`. Reading earlier, a job's `extends:`/`stage:` lines and
        # a fabricated unrestricted arm made every job look unconditional — which credited
        # `msrv-floor` (manifest-only `changes:`) for a pure `src` change and left this job with an
        # empty plan, i.e. hollow exactly where it is needed.
        if RULES_KEY.match(line):
            in_rules = True
            mode = "job"
            continue
        if not in_rules:
            continue
        start = ARM_START.match(line)
        if start:
            # A `- <key>:` line OPENS an arm. The `changes` value is taken here, on the same line,
            # because this branch `continue`s: handling it only in the code below would never run
            # for the `- changes:` spelling, and every such arm would read back as unrestricted.
            key = start.group(1)
            rest = (start.group(2) or "").strip()
            arm = {"if": rest if key == "if" else None, "changes": None}
            arms.append(arm)
            mode = "arm"
            if key == "changes":
                if rest.startswith("*"):
                    arm["changes"] = list(anchors.get(rest[1:].strip(), []))
                    mode = "changes"
                elif rest.startswith("["):
                    arm["changes"] = [q.group(1) or q.group(2) for q in QUOTED.finditer(rest)]
                    mode = "changes"
                elif rest:
                    arm["changes"] = [rest.strip("'\"")]
                    mode = "changes"
                else:
                    arm["changes"] = []
                    mode = "changes"
            continue
        if arm is None:
            continue
        if mode == "changes":
            item = LIST_ITEM.match(line)
            if item:
                for q in QUOTED.finditer(item.group(1)):
                    arm["changes"].append(q.group(1) or q.group(2))
                continue
            mode = "arm"
        m = ANCHOR_REF.match(line)
        if m:
            arm["changes"] = list(anchors.get(m.group(1), []))
            mode = "arm"
            continue
        m = CHANGES_INLINE.match(line)
        if m:
            arm["changes"] = [q.group(1) or q.group(2) for q in QUOTED.finditer(m.group(1))]
            mode = "changes"
            continue
        if CHANGES_BLOCK.match(line):
            arm["changes"] = []
            mode = "changes"
            continue
    return arms


def arm_fires(arm: dict, shape: str, paths: list[str]) -> bool:
    """GitLab is FIRST-match; one firing arm is enough to create the job.

    `CI_DEFAULT_BRANCH` is the main-only arm; an arm with no `if:` runs on both shapes. An `if:`
    naming `merge_request_event` is MR-only, and a `CI_COMMIT_TAG` arm is tags-only — neither shape
    this gate reasons about. Reading the tag arm as unrestricted credited `msrv-floor` for MR diffs
    it is never created for, which is how this job's plan went hollow.
    """
    cond = arm["if"] or ""
    if "CI_COMMIT_TAG" in cond:
        return False
    if "CI_DEFAULT_BRANCH" in cond and shape != "main":
        return False
    if "merge_request_event" in cond and shape != "mr":
        return False
    changes = arm["changes"]
    if changes is None:
        return True
    pats = [glob_to_regex(g) for g in changes]
    return any(p.match(path) for p in pats for path in paths)


def created_on(ci_text: str, shape: str, paths: list[str]) -> bool:
    return any(arm_fires(a, shape, paths) for a in job_rules(ci_text, JOB))


def all_jobs(ci_text: str) -> list[str]:
    return [m.group(1) for line in ci_text.splitlines() for m in [JOB_KEY.match(strip_yaml_comment(line))] if m]


def covered_elsewhere(ci_text: str, shape: str, paths: list[str], feature: str) -> list[str]:
    """Jobs OTHER than this one that already compile `feature` for this exact diff.

    "Without adding a heavy job to every MR" needs this: `test` (#884) union-compiles
    `jack-cli/tui`, and `feature-webfetch`-style jobs run their own leg on their own crate's paths.
    Re-compiling a leg that a created job already builds is paid twice, so the job skips those and
    this tool says which — a skip is only safe while it is PRINTED (#111).
    """
    out: list[str] = []
    for job in all_jobs(ci_text):
        if job == JOB:
            continue
        arms = job_rules(ci_text, job)
        if not arms or not any(arm_fires(a, shape, paths) for a in arms):
            continue
        body = job_body(ci_text, job)
        if feature and (f"--features {feature}" in body or f"features {feature}" in body):
            out.append(job)
        elif not feature and re.search(r"cargo test[^\n]*-p jack-cli\b", body):
            out.append(job)
    return out


def job_body(ci_text: str, job: str) -> str:
    """The job's own lines, up to the next top-level key."""
    out: list[str] = []
    inside = False
    for raw in ci_text.splitlines():
        line = strip_yaml_comment(raw)
        if JOB_KEY.match(line) or ANCHOR_DEF.match(line):
            if inside:
                break
            inside = line.startswith(job + ":")
            continue
        if inside:
            out.append(line)
    return "\n".join(out)


def crate_deps(crates: Path) -> dict[str, set[str]]:
    """Declared workspace deps per crate, from the manifests (never from `cargo metadata`, which
    needs a cargo on PATH the coverage job's image may not have)."""
    deps: dict[str, set[str]] = {}
    for manifest in sorted(crates.glob("*/Cargo.toml")):
        text = manifest.read_text(errors="replace")
        names = set(re.findall(r"^(jack-[a-z0-9-]+)\s*[.=]", text, re.MULTILINE))
        deps[manifest.parent.name] = {n for n in names if n != manifest.parent.name}
    return deps


def consumers(crates: Path, feature: str) -> set[str]:
    """Crates carrying `cfg(feature = "<feature>")` code — the crates a change can break.

    The whole source+test surface is scanned, not just `mod` declarations: a leg's breakage shows
    up wherever the gated code sits, and !2062's was inside a test double in a `src/` module.
    """
    needle = re.compile(r'feature\s*=\s*"%s"' % re.escape(feature))
    out: set[str] = set()
    for path in crates.rglob("*.rs"):
        parts = path.relative_to(crates).parts
        if not parts or parts[-1] == "target":
            continue
        if needle.search(path.read_text(errors="replace")):
            out.add(parts[0])
    return out


def affected_legs(crates: Path, paths: list[str]) -> list[tuple[str, str, set[str]]]:
    """Legs whose gated code this change can reach: same crate, or a crate it depends on."""
    deps = crate_deps(crates)
    changed_crates = {p.split("/")[1] for p in paths if p.startswith("crates/") and "/" in p[5:]}
    # Reverse closure: a crate whose DEPENDENCY changed is itself affected.
    widened = set(changed_crates)
    for crate, ds in deps.items():
        if ds & changed_crates:
            widened.add(crate)
            continue
        if any(d in changed_crates for d in deps.get(crate, ())):
            widened.add(crate)
    hits: list[tuple[str, str, set[str]]] = []
    for crate, feature in LEGS:
        if not feature:
            continue
        cons = consumers(crates, feature)
        reached = cons & widened
        if reached:
            hits.append((crate, feature, reached))
    return hits


def label(crate: str, feature: str) -> str:
    return f"{crate} --features {feature}" if feature else f"{crate} (default)"


def plan(crates: Path, ci_text: str, shape: str, paths: list[str]) -> tuple[list, bool]:
    """Affected legs this job must compile, minus any leg a job already created for this diff
    builds. The subtraction is what keeps the job off a diff `test` (#884) already compiles."""
    hits = affected_legs(crates, paths)
    kept = []
    for crate, feature, reached in hits:
        covering = covered_elsewhere(ci_text, shape, paths, feature)
        if covering:
            continue
        kept.append((crate, feature, reached))
    return kept, created_on(ci_text, shape, paths)


def reachability(crates: Path, ci_text: str, shape: str, paths: list[str]) -> dict[str, list[str]]:
    """Per affected leg, the jobs that compile it for THIS diff — including this one.

    The invariant the issue actually wants is "the gated test code is compiled by something on this
    pipeline", not "by this particular job". #884 already put `tui` and `live-transport` into
    `test`, so after the subtraction a tui-only diff legitimately plans ZERO legs here; asserting on
    the plan alone would red the very case the issue names.
    """
    out: dict[str, list[str]] = {}
    for _, feature, _ in affected_legs(crates, paths):
        covering = covered_elsewhere(ci_text, shape, paths, feature)
        out[feature] = (covering + [JOB]) if (covering or created_on(ci_text, shape, paths)) else covering
    return out


def normalise_shape(raw: str) -> str | None:
    """Map a caller's spelling onto the two shapes this gate reasons about.

    The job passes `$CI_PIPELINE_SOURCE` verbatim (`merge_request_event`, `push`, `web`, `schedule`,
    `api`, …), so accepting only the literals `mr`/`main` would exit 2 on EVERY real pipeline —
    a false red on both shapes at once. Anything that is not an MR is default-branch-shaped: it
    runs on the merged tree, where a narrowing would show, so `main` is the safe direction to
    default to.
    """
    s = raw.strip().lower()
    if s in ("mr", "merge_request_event"):
        return "mr"
    if s in ("main", "push", "web", "schedule", "api", "trigger", "pipeline", "tag"):
        return "main"
    return None


def report(crates: Path, ci_text: str, shape: str, paths: list[str]) -> int:
    shape = normalise_shape(shape)
    if shape is None:
        print(f"usage: unknown shape, not mr/main/merge_request_event/push", file=sys.stderr)
        return 2
    hits, created = plan(crates, ci_text, shape, paths)
    reach = reachability(crates, ci_text, shape, paths)
    print(f"shape: {shape}")
    print(f"changed: {len(paths)} path(s)")
    for p in paths[:20]:
        print(f"  {p}")
    if len(paths) > 20:
        print(f"  … {len(paths) - 20} more")
    if not reach:
        print("affected legs: none")
    else:
        print(f"affected legs: {len(reach)}")
        for feature, covering in sorted(reach.items()):
            print(f"  {feature}   (compiled by: {', '.join(covering) or 'NOTHING — RED'})")
    print(f"{JOB} created: {'yes' if created else 'no'}")
    if created:
        print("plan (compile-only, --all-targets):")
        # Only the legs still UNCOVERED here. Falling back to `LEGS` when nothing was hit would
        # compile all seven for a diff that reaches none — the heavy-job-on-every-MR shape this
        # exists to avoid. An empty plan is the honest answer and the job skips on it (#111).
        for crate, feature, _ in hits:
            if not feature:
                continue
            print(f"  cargo build --all-targets -p {crate} --features {feature}")
        if not hits:
            print("  (none — every affected leg is already compiled by a job this diff creates)")
    if reach and not hits and not created:
        print("plan: empty and the job is not created — any leg here is UNCOMPILED")
    uncovered = [f for f, c in reach.items() if not c]
    if uncovered:
        print(f"RED: uncovered leg(s): {', '.join(uncovered)}")
    return 0


def assert_tui_only(crates: Path, ci_text: str) -> list[str]:
    """A `tui_pty.rs`-only change must be COMPILED by some job on the MR — and the job must exist.

    Asserted against reachability, not against this job's own plan: #884 put `tui` into `test`, so
    the plan here is legitimately empty for this diff. Requiring a plan line would red the exact
    case the issue names.
    """
    paths = ["crates/jack-cli/tests/tui_pty.rs"]
    reach = reachability(crates, ci_text, "mr", paths)
    fails = []
    if "tui" not in reach:
        fails.append("a tui-only change reached no tui leg at all")
    elif not reach["tui"]:
        fails.append("a tui-only change was compiled by NO job")
    if not created_on(ci_text, "mr", paths):
        fails.append("a tui-only change did not create the compile job")
    return fails


def assert_docs_only(crates: Path, ci_text: str) -> list[str]:
    """A docs-only change must plan nothing and create nothing — on both shapes.

    The probe must be a doc OUTSIDE `*rust-inputs`: `docs/spec/core/cli-surface.md` and
    `docs/HARNESS_AGENT_PROMPTS.md` ARE in the anchor, so using one would assert the opposite of
    the truth (the job is correctly created for them, and the assertion would red).
    """
    fails = []
    for path in ("docs/install.md", "docs/operator-decisions.md"):
        if path in rust_inputs_globs(ci_text):
            continue
        for shape in ("mr", "main"):
            hits, created = plan(crates, ci_text, shape, [path])
            if hits:
                fails.append(f"{shape}: a {path} change planned {len(hits)} leg(s)")
            if created:
                fails.append(f"{shape}: a {path} change created {JOB}")
    return fails


def rust_inputs_globs(ci_text: str) -> set[str]:
    """The literal entries of the `rust-inputs` anchor, so a probe can be checked against it."""
    out: set[str] = set()
    inside = False
    for raw in ci_text.splitlines():
        line = strip_yaml_comment(raw)
        if ANCHOR_DEF.match(line):
            inside = line.startswith(".rust-inputs:")
            continue
        if inside:
            m = LIST_ITEM.match(line)
            if not m:
                break
            for q in QUOTED.finditer(m.group(1)):
                out.add(q.group(1) or q.group(2))
    return out


def assert_parity(ci_path: Path) -> list[str]:
    """RULE B: the job must be created for the same paths on both shapes, or main is narrowed."""
    ci_text = ci_path.read_text()
    probes = [f"crates/{c}/src/lib.rs" for c in ("jack-cli", "jack-tools", "jack-sandbox", "jack-core")]
    probes += ["Cargo.toml", ".gitlab-ci.yml", f"ops/{Path(__file__).name}"]
    fails = []
    for p in probes:
        if created_on(ci_text, "main", [p]) != created_on(ci_text, "mr", [p]):
            fails.append(f"{JOB} creation differs by shape for {p}")
    return fails


def self_test() -> int:
    """Replay the !2062 shape against a throwaway tree: the derivation must name `tui`."""
    import tempfile

    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        crates = root / "crates"
        (crates / "jack-cli" / "src").mkdir(parents=True)
        (crates / "jack-cli" / "Cargo.toml").write_text("[features]\ntui = []\n")
        # The !2062 shape: a gated test double that does not compile, in a src/ module.
        (crates / "jack-cli" / "src" / "interactive.rs").write_text(
            '#[cfg(feature = "tui")]\n#[async_trait]\ntrait RecordingUi {}\n'
        )
        (root / CI_REL).write_text(
            f"{JOB}:\n  rules:\n    - changes:\n        - \"crates/**/*\"\n  script:\n"
            "    - cargo build -p jack-cli --features tui --all-targets\n"
        )
        got = consumers(crates, "tui")
        if "jack-cli" not in got:
            print(f"self-test FAIL: derivation did not name jack-cli for a gated module: {got}")
            return 1
        hits, created = plan(crates, (root / CI_REL).read_text(), "mr", ["crates/jack-cli/src/interactive.rs"])
        if not hits or not created:
            print("self-test FAIL: the !2062 shape planned no tui compile")
            return 1
        # And the negative: a docs-only change must stay empty.
        if plan(crates, (root / CI_REL).read_text(), "mr", ["docs/x.md"])[1]:
            print("self-test FAIL: a docs-only change created the job")
            return 1
        # A crate DEPENDING on the broken one must also be reached.
        (crates / "jack-other" / "src").mkdir(parents=True)
        (crates / "jack-other" / "Cargo.toml").write_text("[dependencies]\njack-cli = { path = \"../jack-cli\" }\n")
        (crates / "jack-other" / "src" / "lib.rs").write_text("")
        reached = affected_legs(crates, ["crates/jack-cli/src/interactive.rs"])
        if not reached:
            print("self-test FAIL: dependency direction lost")
            return 1
    print("self-test OK: the !2062 shape plans a tui compile, a docs-only change does not")
    return 0


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(add_help=True)
    ap.add_argument("--changed", nargs="*", default=[])
    ap.add_argument("--changed-file", help="read changed paths from this file, one per line")
    ap.add_argument("--shape", default="mr")
    ap.add_argument("--assert", dest="assert_", choices=["tui-only-compiles", "docs-only-adds-nothing"])
    ap.add_argument("--assert-parity", action="store_true")
    ap.add_argument("--self-test", action="store_true")
    ap.add_argument("--root", default=str(REPO))
    args = ap.parse_args(argv)

    root = Path(args.root)
    crates, ci = root / "crates", root / CI_REL
    if not crates.is_dir():
        print(f"FAIL: {crates} is not a directory", file=sys.stderr)
        return 2
    if not ci.is_file():
        print(f"FAIL: {ci} missing — cannot plan", file=sys.stderr)
        return 2

    if args.self_test:
        return self_test()
    if args.assert_parity:
        fails = assert_parity(ci)
        for f in fails:
            print(f"RED {f}", file=sys.stderr)
        if fails:
            return 1
        print(f"OK: {JOB} is created for the same paths on mr and main")
        return 0
    if args.assert_:
        reader = ki = assert_tui_only if args.assert_ == "tui-only-compiles" else assert_docs_only
        fails = ki(crates, ci.read_text())
        for f in fails:
            print(f"RED {f}", file=sys.stderr)
        if fails:
            return 1
        print(f"OK: {args.assert_}")
        return 0

    paths = list(args.changed)
    if args.changed_file:
        paths += [ln.strip() for ln in Path(args.changed_file).read_text().splitlines() if ln.strip()]
    if not paths:
        print("usage: pass --changed <paths...> or --changed-file <file>", file=sys.stderr)
        return 2
    return report(crates, ci.read_text(), args.shape, paths)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
