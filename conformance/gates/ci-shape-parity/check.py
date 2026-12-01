#!/usr/bin/env python3
"""ci-shape-parity gate (#602) — what an MR pipeline proves must not be strictly less than main.

WHY THIS EXISTS. On 2026-11-17 `main` broke TWICE in one night while every merge request looked
green. Two different mechanisms, and only one of them is gateable here:

  1. !1552 / `275e9712`. `msrv-floor` HAD an MR arm that printed `MSRV_TEST_MODE=compile` and then
     `exit 0` — it COMPILED the test targets and never RAN them, while its non-MR arm ran them. So
     the merge request proved "these targets compile at rustc 1.86" and main proved "... and they
     pass", and main is where the difference showed: job 250143 failed `144 passed; 1 failed` on
     `gate12_a_tool_calling_turn_renders_whole_under_the_pane`. The MR pipeline could not have seen
     it: no MR-side job executes at the MSRV.
     THIS IS NOW HISTORY, and it is kept because it is the case this gate was built for. #309 made
     `msrv-floor` compile-only on EVERY shape (so the asymmetry above no longer exists and its
     `C` declaration is retired), and `c936fb74c` re-diagnosed `gate12` itself as a frame-read race
     — the same sha passed in `feature-tui` 250148 — rather than a 1.86-only failure. The MECHANISM
     this gate catches is unchanged and still live; only this instance of it was paid down.

  2. !1553 / `36b72db3`. Each MR compiled against its own base; `build` was green on MR pipeline
     10442 and failed on main 10447 with `error[E0063]: missing field reasoning_tokens`. !1552 added
     a field to `Event`, !1553's constructors do not set it. Neither tree is wrong alone and only
     the MERGE is. That is what a Merged Results Pipeline exists to test, and this GitLab is
     Community Edition (`/version` reports `enterprise: false`; `GET /projects/13` omits
     `merge_pipelines_enabled` and `merge_trains_enabled` entirely), so merged results are NOT
     AVAILABLE. A merge-order compile race is therefore out of reach of any per-MR check and this
     gate does not pretend otherwise. It is stated here, at the top, so the residual risk is
     recorded where the gate is read rather than assumed closed.

WHAT THIS GATE CHECKS, mechanically, from `.gitlab-ci.yml` alone:

  RULE A — COVERAGE. For each pipeline SHAPE (`mr`, `main`), every workspace crate must be covered
  "fully" by at least one job that is CREATED on that shape. If a crate is not, an edit to it starts
  no compilation anywhere on that shape and the shape cannot fail for it at all. This is the
  capability-present/surface-absent family (#140 #181 #187 #188 #147) applied to CI scope: the
  build exists, nothing runs it.

  RULE B — CREATION PARITY. For each job, compare the set of crates its arms create it for on main
  with the same set on MR. Any crate created-for on main but not on MR is a path where the job
  proves nothing before merge and something after it. `msrv-floor`/`msrv-tightness` have exactly
  this shape: the default-branch arm matches `crates/**/*`, the arm without an `if:` matches only
  `crates/*/Cargo.toml`, so an MR touching `crates/jack-cli/src/foo.rs` and nothing else never
  creates the job at all. Such an asymmetry may be a deliberate cost trade-off, but it must be
  DECLARED (see below) — the defect is the invisibility, not the trade-off.

  RULE C — EXECUTION PARITY. A job whose script branches on `merge_request_event` and `exit 0`s
  inside that branch reduces what it PROVES on the review pipeline. That is incident 1's exact
  mechanism, and it was documented in a comment in the job body that no reviewer is obliged to read
  in a diff. Also declarable.

"FULLY" is conservative ON PURPOSE. A glob proves a crate only if it can match a file at ARBITRARY
depth inside it — `crates/**/*`, `crates/**`, `crates/jack-cli/**/*`. A glob naming a file
(`crates/*/Cargo.toml`) or a fixed shallow directory (`crates/jack-cli/src/*.rs`) does NOT count:
claiming coverage from it would be exactly the vacuous green this gate exists to deny. A pattern
this gate cannot classify is treated as NOT full, so an unfamiliar shape fails closed.

DECLARATIONS — `conformance/gates/ci-shape-parity/declared-gaps.txt`. Rule letter, job name, then a
reason after `#`:

    B msrv-floor  # why the MR arm may be narrower

A declaration with NO reason is RED, not a silencer — the same rule `gate-wiring/manual-only.txt`
enforces, for the same reason: a list without reasons becomes a place to hide things. Rule letters
are part of the key so that declaring a CREATION gap does not also silence an EXECUTION gap on the
same job; they are separate claims about separate proofs.

READER. The CI image does not guarantee PyYAML, so the parser here is stdlib-only and is the code
path every run exercises (`ci-artifact-paths` takes the same stance). It understands the YAML subset
this file uses — block/flow sequences, nested mappings, block scalars, `extends` — and anything it
cannot read is a RED, never a skip. `--self-test` cross-checks it against PyYAML on the real
`.gitlab-ci.yml` whenever PyYAML is importable, so the two readers cannot drift apart silently.

  check.py              # PASS(0) / FAIL(1)
  check.py --self-test  # prove RED is reachable for A, B and C, then run the real check
  check.py --cross-check
"""

import re
import sys
import tempfile
from pathlib import Path

CI_REL = ".gitlab-ci.yml"
DECL_REL = "conformance/gates/ci-shape-parity/declared-gaps.txt"
BASELINE_REL = "conformance/gates/ci-shape-parity/dep-baseline.txt"
CRATES_REL = "crates"

# top-level keys that are not jobs
NON_JOB = {
    "stages", "variables", "default", "workflow", "include", "image", "services",
    "cache", "before_script", "after_script", "pages",
}

BLOCK_SCALARS = {"|", "|-", "|+", ">", ">-", ">+"}


# ---------------------------------------------------------------------------------------------
# Reader 1 — stdlib YAML subset: just enough of the grammar to read this repo's CI file.
# ---------------------------------------------------------------------------------------------
def _strip_comment(line):
    """Drop a trailing ` #...` comment, respecting single and double quotes."""
    out, q = [], None
    for i, ch in enumerate(line):
        if q:
            out.append(ch)
            if ch == q:
                q = None
            continue
        if ch in "'\"":
            q = ch
            out.append(ch)
            continue
        if ch == "#" and (i == 0 or line[i - 1] in " \t"):
            break
        out.append(ch)
    return "".join(out).rstrip()


def _indent(line):
    return len(line) - len(line.lstrip(" "))


def _tokenize(text):
    toks = []
    for raw in text.splitlines():
        line = _strip_comment(raw)
        if not line.strip():
            continue
        toks.append((_indent(line), line.strip()))
    return toks


def _unquote(s):
    s = s.strip()
    if len(s) >= 2 and s[0] == s[-1] and s[0] in "'\"":
        return s[1:-1]
    return s


# A key may begin with `.` — that is how this file spells its `extends:` templates
# (`.cargo-job`, `.evidence-shared`). Without the dot a template read as an unknown token and the
# enclosing map broke there, silently dropping every job defined after it: the cross-check against
# PyYAML caught 78 missing jobs, which is exactly the vacuous-green shape this gate forbids.
# `<<` is the YAML merge key (`<<: *evidence-shared`), which this file uses twice.
KEY_RE = re.compile(r"^(<{2}|[A-Za-z_.][A-Za-z0-9_.-]*)\s*:(?:\s|$)")


class _Alias:
    """A `*name` reference, resolved after the whole document is read."""

    __slots__ = ("name",)

    def __init__(self, name):
        self.name = name

    def __repr__(self):
        return "*%s" % self.name


_ANCHORS = {}


def _resolve(node, _depth=0):
    """Replace `*alias` references with their anchored nodes, and apply `<<` merge keys.

    Both matter for the RULES this gate judges: `.artifact-gate` carries `rules: &release-inputs`
    as a sequence and every release job then writes `rules: *release-inputs`. Unresolved, those
    jobs parse with ZERO rules — which this gate would read as "runs in every pipeline, covers
    everything", the most permissive thing it could conclude from the least information. Caught by
    the PyYAML cross-check, not by the self-test, because the self-test's fixtures are literal.
    """
    if _depth > 20:
        return node
    if isinstance(node, _Alias):
        target = _ANCHORS.get(node.name)
        return None if target is None else _resolve(target, _depth + 1)
    if isinstance(node, dict):
        out = {}
        if "<<" in node:
            merged = _resolve(node["<<"], _depth + 1)
            for src in (merged if isinstance(merged, list) else [merged]):
                if isinstance(src, dict):
                    out.update({k: _resolve(v, _depth + 1) for k, v in src.items()})
        for k, v in node.items():
            if k != "<<":
                out[k] = _resolve(v, _depth + 1)
        return out
    if isinstance(node, list):
        return [_resolve(x, _depth + 1) for x in node]
    return node


def _key_of(text):
    m = KEY_RE.match(text)
    return m.group(1) if m else None


def _flow_list(text):
    inner = text.strip()
    if inner.startswith("["):
        inner = inner[1:]
    if inner.endswith("]"):
        inner = inner[:-1]
    return [_unquote(p) for p in inner.split(",") if p.strip()]


def _scalar(text):
    text = text.strip()
    if text.startswith("[") and text.endswith("]"):
        return _flow_list(text)
    return _unquote(text)


def _parse_node(toks, i, indent):
    if i >= len(toks):
        return None, i
    content = toks[i][1]
    if content == "-" or content.startswith("- "):
        return _parse_seq(toks, i, indent)
    return _parse_map(toks, i, indent)


def _split_indicator(rest):
    """Peel leading `&anchor` / `!tag` indicators off a value, returning (anchor_name, rest).

    The indicator is not the value. `before_script: &egress-proxy-env` opens a block below exactly
    like a bare `before_script:`, and `- &release-inputs-rule-draft` opens a mapping below the
    dash. Reading the indicator as a scalar left the deeper tokens unclaimed, which broke the
    enclosing collection and truncated the parse.
    """
    anchor = None
    while True:
        m = re.match(r"^&([A-Za-z0-9_.:-]+)\s*(.*)$", rest)
        if m:
            anchor = m.group(1)
            rest = m.group(2).strip()
            continue
        m = re.match(r"^![A-Za-z0-9_.:/!-]*\s*(.*)$", rest)
        if m:
            rest = m.group(1).strip()
            continue
        break
    return anchor, rest


def _parse_map(toks, i, indent):
    out, n = {}, len(toks)
    while i < n:
        ind, content = toks[i]
        if ind != indent or content == "-" or content.startswith("- "):
            break
        key = _key_of(content)
        if key is None:
            i += 1
            continue
        rest = content[content.index(":") + 1:].strip()
        i += 1
        # An anchor or tag indicator is NOT a value: `before_script: &egress-proxy-env` opens a
        # block below, exactly like a bare `before_script:`. Treating the indicator as the scalar
        # left the deeper tokens unclaimed, which broke the enclosing map and truncated the parse
        # at that line — the cross-check against PyYAML caught this as 73 silently missing jobs.
        # The anchor NAME is kept so a later `*name` can resolve to this value.
        anchor, rest = _split_indicator(rest)
        if rest in BLOCK_SCALARS:
            lines = []
            while i < n and toks[i][0] > indent:
                lines.append(toks[i][1])
                i += 1
            value = "\n".join(lines)
        elif rest:
            value = _parse_value(rest)
        elif i < n and toks[i][0] > indent:
            value, i = _parse_node(toks, i, toks[i][0])
        else:
            value = None
        if anchor:
            _ANCHORS[anchor] = value
        out[key] = value
    return out, i


def _parse_value(rest):
    """A scalar on the same line as its key: flow sequence, alias, or plain string."""
    rest = rest.strip()
    if rest.startswith("*"):
        return _Alias(rest[1:].strip())
    return _scalar(rest)


def _absorb_continuation(toks, i, indent, value):
    """Fold deeper lines into a plain scalar.

    A `script:` item can be a shell command split across lines without any block indicator —

        - CLAUDE_LOCAL_NO_AUTO_UPDATE=1 /tmp/ptyenv/bin/python <gate>.py
          --baseline conformance/fixtures/tui/parity
          --jack "$CI_PROJECT_DIR/target/debug/jack"

    In YAML those deeper lines CONTINUE the same scalar. Leaving them unconsumed made the enclosing
    map see an unexpected indent and stop, which truncated the parse at `tui-parity` and silently
    lost every job after it — again caught by the PyYAML cross-check, not by the self-test.
    """
    n = len(toks)
    while i < n and toks[i][0] > indent:
        value = (value + " " + toks[i][1]).strip()
        i += 1
    return value, i


def _parse_seq(toks, i, indent):
    out, n = [], len(toks)
    while i < n:
        ind, content = toks[i]
        if ind != indent or not (content == "-" or content.startswith("- ")):
            break
        rest = content[1:].strip() if content != "-" else ""
        i += 1
        anchor, rest = _split_indicator(rest)
        if rest in BLOCK_SCALARS:
            lines = []
            while i < n and toks[i][0] > indent:
                lines.append(toks[i][1])
                i += 1
            val = "\n".join(lines)
        elif not rest:
            if i < n and toks[i][0] > indent:
                val, i = _parse_node(toks, i, toks[i][0])
            else:
                val = None
        elif _key_of(rest):
            # `- key: value` opens a mapping whose siblings sit below the dash
            sub = [(indent + 2, rest)]
            while i < n and toks[i][0] > indent:
                sub.append(toks[i])
                i += 1
            val, _ = _parse_map(sub, 0, indent + 2)
        else:
            val, i = _absorb_continuation(toks, i, indent, _scalar(rest))
        # Element anchors matter: `.release-inputs` anchors each rule at the item level
        # (`- &release-inputs-rule-draft`) so a job can compose them individually.
        if anchor:
            _ANCHORS[anchor] = val
        out.append(val)
    return out, i


def _read_stdlib(text):
    _ANCHORS.clear()  # per-parse state: a previous document's anchors must never leak into this one
    toks = _tokenize(text)
    data, _ = _parse_map(toks, 0, 0) if toks else ({}, 0)
    if not isinstance(data, dict):
        raise ValueError("top level parsed as %r, not a mapping" % type(data).__name__)
    return _normalise(_resolve(data))


# ---------------------------------------------------------------------------------------------
# Reader 2 — PyYAML, only for --cross-check / --self-test when importable.
# ---------------------------------------------------------------------------------------------
def _read_yaml(text):
    import yaml  # noqa: PLC0415 — optional by design

    data = yaml.safe_load(text)
    if not isinstance(data, dict):
        raise ValueError("top level is %r, not a mapping" % type(data).__name__)
    return _normalise(data)


def _normalise(data):
    """{job: {rules, changes, script}}, with `extends` resolved one chain deep."""
    templates = {k: v for k, v in data.items() if isinstance(v, dict) and k.startswith(".")}
    jobs = {}
    for name, body in data.items():
        if not isinstance(body, dict) or name in NON_JOB or name.startswith("."):
            continue
        merged = dict(body)
        ext = body.get("extends")
        chain = ext if isinstance(ext, list) else ([ext] if isinstance(ext, str) else [])
        inherited = {}
        for t in chain:
            base = templates.get(t) or (data.get(t) if isinstance(data.get(t), dict) else None)
            if not isinstance(base, dict):
                continue
            for k, v in base.items():
                inherited.setdefault(k, v)
        for k, v in inherited.items():
            merged.setdefault(k, v)

        rules = []
        for r in (merged.get("rules") or []):
            if not isinstance(r, dict):
                continue
            ch = r.get("changes")
            rules.append({
                "if": str(r.get("if") or ""),
                "when": str(r.get("when") or ""),
                "changes": ([str(x) for x in ch] if isinstance(ch, list)
                            else ([str(ch)] if isinstance(ch, str) else None)),
            })
        ch = merged.get("changes")
        changes = ([str(x) for x in ch] if isinstance(ch, list)
                   else ([str(ch)] if isinstance(ch, str) else []))
        scr = merged.get("script")
        script = "\n".join(str(x) for x in scr) if isinstance(scr, list) else str(scr or "")
        jobs[name] = {"rules": rules, "changes": changes, "script": script}
    return jobs


# ---------------------------------------------------------------------------------------------
# Shapes
# ---------------------------------------------------------------------------------------------
def _arm_shapes(rule):
    """Which pipeline SHAPES a rule item can CREATE the job on. Both when it names no `if:`."""
    if rule.get("when") == "never":
        return set()
    cond = rule.get("if") or ""
    if not cond:
        return {"mr", "main"}
    shapes = set()
    if "merge_request_event" in cond:
        shapes.add("mr")
    if ("CI_DEFAULT_BRANCH" in cond or 'CI_COMMIT_BRANCH == "main"' in cond
            or "CI_COMMIT_BRANCH == 'main'" in cond):
        shapes.add("main")
    if "CI_COMMIT_TAG" in cond:
        shapes.add("main")  # a tag pipelines the merged tree, like main
    if not shapes:
        # an `if:` this gate cannot classify: treat as both, so an unknown arm can never be the
        # silent reason a job looks absent from review.
        shapes = {"mr", "main"}
    return shapes


def _job_scope(job, shape):
    """Union of globs over the arms creating this job on `shape`. None = it runs on every path."""
    rules = job.get("rules") or []
    if not rules:
        return set(job.get("changes") or []) or None
    globs, any_arm = set(), False
    for r in rules:
        if shape not in _arm_shapes(r):
            continue
        any_arm = True
        ch = r.get("changes")
        if ch is None:
            return None
        globs |= set(ch)
    return globs if any_arm else None


def _glob_full_crates(pattern, crates):
    """Crates a glob proves 'fully': it must match a file at ARBITRARY depth inside the crate."""
    p = pattern.strip().strip("'\"")
    if not p.startswith(CRATES_REL + "/"):
        return set()
    rest = p[len(CRATES_REL) + 1:]
    if not rest or "**" not in rest:
        return set()          # shallow or file-only: does not prove the crate
    head = rest.split("/")[0]
    if head in ("*", "**"):
        return set(crates)
    return {head} & set(crates)


def _covered(job, shape, crates):
    scope = _job_scope(job, shape)
    if scope is None:
        return set()
    out = set()
    for g in scope:
        out |= _glob_full_crates(g, crates)
    return out


# ---------------------------------------------------------------------------------------------
# Crate graph, from the manifests (no cargo: the gate must run in any image)
# ---------------------------------------------------------------------------------------------
def _read_crates(root):
    """{crate: set(direct local deps)} from the manifests, WITHOUT shelling out to cargo.

    Inheritance is the DEFAULT form in this tree: a member writes `jack-core.workspace = true`
    (or `jack-provider = { workspace = true, optional = true }`) and the `path` lives in the root
    `[workspace.dependencies]`. A reader that only greps `path = "../x"` inside member manifests
    finds 19 of this tree's 38 edges and misses EVERY edge `jack-cli` has — including
    `jack-cli -> jack-core`, which is precisely the edge !1543 was about. That reader would have
    certified the incident-1 tree as clean, so it is the one bug here that matters most.

    Verified edge-for-edge against `cargo metadata --no-deps` (38/38, all 18 crates). lint-gates
    asserts no cargo, so this reader is what runs in CI.
    """
    base = Path(root) / CRATES_REL
    if not base.is_dir():
        return None
    names = {d.name for d in base.iterdir() if d.is_dir()}
    workspace = {}
    root_manifest = Path(root) / "Cargo.toml"
    if not root_manifest.is_file():
        # Missing root manifest means every inherited edge disappears, which yields FEWER findings
        # — the vacuous-green direction. Refuse rather than certify a tree whose graph is partial.
        return None
    txt = root_manifest.read_text(encoding="utf-8", errors="replace")
    for m in re.finditer(
            r"^([A-Za-z0-9_-]+)\s*=\s*\{[^}]*?path\s*=\s*[\"']([^\"']+)", txt, re.M):
        path = m.group(2)
        if path.startswith(CRATES_REL + "/"):
            workspace[m.group(1)] = path.split("/")[-1]
    crates = {}
    for name in sorted(names):
        manifest = base / name / "Cargo.toml"
        if not manifest.is_file():
            continue
        txt = manifest.read_text(encoding="utf-8", errors="replace")
        deps = set()
        # inherited:  name = { workspace = true[, optional = true] }   and   name.workspace = true
        for m in re.finditer(r"^([A-Za-z0-9_-]+)\s*=\s*\{[^}]*workspace\s*=\s*true", txt, re.M):
            if m.group(1) in workspace:
                deps.add(workspace[m.group(1)])
        for m in re.finditer(r"^([A-Za-z0-9_-]+)\.workspace\s*=\s*true", txt, re.M):
            if m.group(1) in workspace:
                deps.add(workspace[m.group(1)])
        # inline path
        for m in re.finditer(r"path\s*=\s*[\"']\.\./([A-Za-z0-9_-]+)", txt):
            deps.add(m.group(1))
        crates[name] = deps & names
    return crates


def _tested_crates(job, crates):
    """Crates a job's `script` names: `-p X`, `--workspace`, or `cargo ... -pX`."""
    script = job.get("script") or ""
    if isinstance(script, list):
        script = "\n".join(str(s) for s in script)
    tested = set()
    if re.search(r"--workspace\b", script):
        tested |= set(crates)
    for m in re.finditer(r"-p\s+([A-Za-z0-9_-]+)", script):
        if m.group(1) in crates:
            tested.add(m.group(1))
    return tested


def _read_baseline(root):
    """{(job, crate)} of KNOWN Rule D violations — the debt already on main, ratcheted.

    No reason column: a baseline line is not a justification, it is a measurement. The stale-entry
    check above is what forces it to shrink — pay a violation down and the line must go, or the
    gate reds. That is deliberately the opposite of `declared-gaps.txt`, where an asymmetry is a
    decision someone made and the reason is the point.
    """
    path = Path(root) / BASELINE_REL
    out, bad = set(), []
    if not path.is_file():
        return out, bad
    for line in path.read_text(encoding="utf-8").splitlines():
        body = line.split("#", 1)[0].strip()
        if not body:
            continue
        toks = body.split()
        if len(toks) != 2:
            bad.append("malformed baseline entry (want `<job> <crate>`): %r" % line)
            continue
        out.add((toks[0], toks[1]))
    return out, bad


def _declarations(root):
    """{('B','job'): reason}; reasonless or malformed entries are findings, never silencers."""
    path = Path(root) / DECL_REL
    out, bad = {}, []
    if not path.is_file():
        return out, bad
    for line in path.read_text(encoding="utf-8").splitlines():
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        left, sep, reason = line.partition("#")
        toks = left.split()
        if len(toks) != 2:
            bad.append("malformed declaration (want `<A|B|C> <job>  # reason`): %r" % line)
            continue
        rule, job = toks[0].upper(), toks[1]
        if rule not in ("A", "B", "C"):
            bad.append("unknown rule letter %r in: %r" % (rule, line))
            continue
        if not sep or not reason.strip():
            bad.append("declaration for %s %s carries NO reason — add one after `#`" % (rule, job))
            continue
        out[(rule, job)] = reason.strip()
    return out, bad


# ---------------------------------------------------------------------------------------------
# The judge
# ---------------------------------------------------------------------------------------------
def judge(text, root, label=CI_REL, jobs=None):
    """Return (ok, findings). Findings are strings so the caller can print and count them."""
    findings = []
    crates = _read_crates(root)
    if crates is None:
        # name the ACTUAL missing file, or the message misleads: a tree with crates/ but no root
        # manifest sends a reader looking for the wrong thing, and that is the state in which the
        # dependency graph is silently partial (see _read_crates).
        why = ("root manifest is missing — every inherited dependency edge would vanish"
               if (Path(root) / "Cargo.toml").is_file() is False
               else "%s is missing" % CRATES_REL)
        return False, ["FAIL: %s — cannot judge crate coverage" % why]
    if not crates:
        return False, ["FAIL: %s holds no crate with a Cargo.toml — refusing a vacuous pass"
                       % CRATES_REL]

    if jobs is None:
        try:
            jobs = _read_stdlib(text)
        except Exception as exc:                     # a reader that cannot read must never pass
            return False, ["FAIL: cannot parse %s (%s: %s)" % (label, type(exc).__name__, exc)]
    if not jobs:
        return False, ["FAIL: %s parsed to ZERO jobs — a reader that sees nothing green-lights "
                       "nothing" % label]

    decl, bad = _declarations(root)
    findings.extend("DECLARATION: " + b for b in bad)
    baseline, bbad = _read_baseline(root)
    findings.extend("BASELINE: " + b for b in bbad)

    # --- RULE A: every crate covered on every shape ---------------------------------------
    for shape in ("mr", "main"):
        cov = set()
        for job in jobs.values():
            cov |= _covered(job, shape, crates)
        missing = set(crates) - cov
        if missing:
            findings.append(
                "A: on the %s shape NO job compiles %s — an edit there starts no build on that shape"
                % (shape, ", ".join(sorted(missing))))

    # --- RULE B: creation parity, main vs mr ----------------------------------------------
    for name, job in sorted(jobs.items()):
        if not (job.get("rules") or []):
            continue
        gap = _covered(job, "main", crates) - _covered(job, "mr", crates)
        if gap and ("B", name) not in decl:
            findings.append(
                "B: %s is created on main for %s but NOT on an MR — nothing it proves runs "
                "before merge" % (name, ", ".join(sorted(gap))))

    # --- RULE D: a job must trigger on the crates it COMPILES, not just the one it names -------
    # This is the rule that catches incident 1 (!1543): `feature-live-transport` tests jack-cli,
    # whose direct dep is jack-core. Before !1552 the job's `changes:` named jack-cli but not
    # jack-core, so a jack-core edit compiled that job's tests on main and never SCHEDULED it on
    # the MR. Rule B cannot see this — the omission is symmetric, absent on BOTH shapes — which is
    # why a shape-parity gate alone would have passed the !1543 tree. Direct edges only:
    # transitive closure would flag every job that names jack-cli for all 17 of its crates and is
    # not falsifiable by a `changes:` list.
    for name, job in sorted(jobs.items()):
        tested = _tested_crates(job, crates)
        if not tested:
            continue
        need = set(tested)
        for t in tested:
            need |= crates.get(t, set())
        for shape in ("mr", "main"):
            scope = _job_scope(job, shape)
            if scope is None:
                continue                      # no `changes:` filter: always runs, cannot miss
            matched = set()
            for g in scope:
                matched |= _glob_full_crates(g, crates)
                # a job scoped to a manifest glob matches no crate SOURCE: it does not trigger
                # on an edit to the crate at all, which is the msrv-floor MR arm exactly.
            missing = sorted(need - matched)
            for crate in missing:
                # RATCHET, not a waiver. Rule D's debt is real and already on main (163 pairs
                # across 14 jobs, all cost decisions recorded on #602), so shipping it blocking
                # would red main on day one — the !1531 failure mode this gate exists to prevent.
                # Instead the CURRENT violations are baselined, and any violation NOT in the
                # baseline is a RED. That is what closes the gap: before !1552, the missing pair
                # `feature-live-transport / jack-core` was a violation, and it is absent from the
                # baseline precisely because it was FIXED — so replaying the !1543 tree against
                # this baseline reds. New debt cannot enter; old debt must be paid down visibly.
                if (name, crate) in baseline:
                    continue
                if ("D", name) in decl:
                    continue
                findings.append(
                    "D: on the %s shape %s compiles %s but its `changes:` never triggers on %s — "
                    "an edit there changes what it builds and the job is not scheduled"
                    % (shape, name, ", ".join(sorted(tested)), crate))

    # a baseline entry that is no longer a violation is stale: pay it down by deleting the line
    for (job, crate) in sorted(baseline):
        if job not in jobs:
            findings.append(
                "BASELINE: %s / %s names a job not in %s — remove the stale entry"
                % (job, crate, label))
            continue
        tested = _tested_crates(jobs[job], crates)
        if not tested:
            findings.append(
                "BASELINE: %s / %s names a job that compiles no crate — remove the stale entry"
                % (job, crate))
            continue
        need = set(tested)
        for t in tested:
            need |= crates.get(t, set())
        still = False
        for shape in ("mr", "main"):
            scope = _job_scope(jobs[job], shape)
            if scope is None:
                continue
            matched = set()
            for g in scope:
                matched |= _glob_full_crates(g, crates)
            if crate in (need - matched):
                still = True
        if not still:
            findings.append(
                "BASELINE: %s / %s is no longer a violation — delete the line, the debt is paid"
                % (job, crate))

    # --- RULE C: execution parity ---------------------------------------------------------
    for name, job in sorted(jobs.items()):
        script = job.get("script") or ""
        if "merge_request_event" in script and re.search(r"^\s*exit\s+0\b", script, re.M):
            if ("C", name) not in decl:
                findings.append(
                    "C: %s skips work behind a merge_request_event guard and `exit 0`s — the MR "
                    "shape proves strictly less than main" % name)

    # --- RULE E: a `changes:` list may not repeat a path ---------------------------------
    # #662 found `tui-parity`'s rule listing `capture-160x40-u3-fault/**/*` twice. Harmless as a
    # set-membership test, but it is a SECOND source of truth for the same path: the day the two
    # copies disagree (one edited, one not) the list stops meaning what a reader thinks it means,
    # and nothing says so. This gate already refuses to accept that class for `needs:`; the same
    # refusal belongs here. Checked over EVERY arm, not just the first, because a job may carry a
    # list per `rules:` item and the duplicate can be inside any one of them.
    for name, job in sorted(jobs.items()):
        seen_lists = []
        if job.get("changes"):
            seen_lists.append(("changes", job["changes"]))
        for i, r in enumerate(job.get("rules") or []):
            if r.get("changes"):
                seen_lists.append(("rules[%d].changes" % i, r["changes"]))
        for field, paths in seen_lists:
            seen, dups = set(), []
            for p in paths:
                if p in seen and p not in dups:
                    dups.append(p)
                seen.add(p)
            if dups:
                findings.append(
                    "E: %s %s lists %s more than once — a repeated path is a second source of "
                    "truth for the same trigger; delete the extra copy"
                    % (name, field, ", ".join(sorted(dups))))

    # a declaration for a job that no longer exists is stale guidance, not coverage
    for (rule, job) in sorted(set(decl) - {(r, n) for r in "ABC" for n in jobs}):
        findings.append("DECLARATION: %s %s names a job not in %s — remove the stale entry"
                        % (rule, job, label))

    return (not findings), findings


def _cross_check(text, label):
    try:
        import yaml  # noqa: F401,PLC0415
    except ImportError:
        print("cross-check skipped: PyYAML not importable (the stdlib reader is the only one here)")
        return 0
    try:
        a = _read_stdlib(text)
        b = _read_yaml(text)
    except Exception as exc:
        print("FAIL: a reader raised on %s (%s: %s)" % (label, type(exc).__name__, exc),
              file=sys.stderr)
        return 1
    diffs = []
    for k in sorted(set(a) | set(b)):
        if k not in a or k not in b:
            diffs.append("%s: stdlib=%s yaml=%s" % (k, k in a, k in b))
            continue
        for field in ("rules", "changes"):
            if a[k][field] != b[k][field]:
                diffs.append("%s.%s: stdlib=%r yaml=%r" % (k, field, a[k][field], b[k][field]))
    if diffs:
        print("FAIL: the two readers disagree on %s — fix the stdlib reader, not the yaml one"
              % label, file=sys.stderr)
        for d in diffs[:10]:
            print("  " + d, file=sys.stderr)
        return 1
    print("cross-check ok: stdlib and yaml readers agree on %d jobs in %s" % (len(a), label))
    return 0


def self_test():
    """Prove RED is reachable for A, B and C before trusting any green from the real tree."""
    fails = 0

    def tree(ci, crates, decl=None):
        d = Path(tempfile.mkdtemp())
        (d / CRATES_REL).mkdir()
        # The REAL tree always has a root manifest, and the dependency reader requires it: without
        # one every inherited edge vanishes and the gate would find FEWER violations, which is the
        # vacuous-green direction. Fixtures therefore carry one too, so they exercise the same
        # reader the live tree does.
        (d / "Cargo.toml").write_text("[workspace]\n")
        for c, deps in crates.items():
            (d / CRATES_REL / c).mkdir()
            body = '[package]\nname = "%s"\n' % c
            for dep in deps:
                body += '\n[dependencies.%s]\npath = "../%s"\n' % (dep, dep)
            (d / CRATES_REL / c / "Cargo.toml").write_text(body)
        (d / CI_REL).write_text(ci)
        if decl is not None:
            p = d / DECL_REL
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(decl)
        return d

    def expect(label, want_ok, d, want_substr=None):
        nonlocal fails
        ok, f = judge((d / CI_REL).read_text(), str(d), label)
        good = ok == want_ok and (want_substr is None or any(want_substr in x for x in f))
        print("%-54s %s" % (label, "ok" if good else "SELFTEST FAILED"))
        if not good:
            fails += 1
            print("   want_ok=%s got ok=%s findings=%r" % (want_ok, ok, f[:3]))

    C = {"jack-core": set(), "jack-cli": {"jack-core"}}

    wide = """\
build:
  script:
    - cargo build --workspace
  rules:
    - if: $CI_PIPELINE_SOURCE == "merge_request_event"
      changes: ["crates/**/*"]
    - if: $CI_COMMIT_BRANCH == $CI_DEFAULT_BRANCH
      changes: ["crates/**/*"]
"""
    expect("A/B/C: symmetric wide scope is GREEN", True, tree(wide, C))

    # (b) an MR arm narrowed to a manifest glob: the crate is no longer proved before merge.
    # The workspace-wide job is deliberately present so Rule A is satisfied and these cases
    # isolate Rule B — otherwise the fixture, not the gate, would be what reports RED.
    narrowed = wide + """\
msrv-floor:
  script:
    - cargo test --no-run -p jack-cli
  rules:
    - if: $CI_COMMIT_BRANCH == $CI_DEFAULT_BRANCH
      changes: ["crates/**/*"]
    - changes: ["crates/*/Cargo.toml"]
"""
    expect("B: main-wide vs MR-manifest is RED", False, tree(narrowed, C), "B: msrv-floor")
    # baselined for Rule D as well, so this case tests the B declaration and nothing else: a
    # manifest-glob MR arm violates B AND D, and letting D leak in would let a broken B pass.
    b_ok = tree(narrowed, C, "B msrv-floor  # compile-only stance, cost trade-off, see #602\n")
    (b_ok / BASELINE_REL).parent.mkdir(parents=True, exist_ok=True)
    (b_ok / BASELINE_REL).write_text("msrv-floor jack-cli\nmsrv-floor jack-core\n")
    expect("B: ...and a reasoned declaration silences it", True, b_ok)
    expect("B: ...but a reasonless declaration is still RED", False,
           tree(narrowed, C, "B msrv-floor\n"), "NO reason")

    # (c) a crate nobody compiles on a shape: RULE A, the vacuous-coverage family
    orphan = """\
build:
  script:
    - cargo build --workspace
  rules:
    - if: $CI_PIPELINE_SOURCE == "merge_request_event"
      changes: ["crates/jack-core/**/*"]
"""
    expect("A: a crate no job covers is RED", False, tree(orphan, C), "A: on the main shape")

    # (d) the incident-1 mechanism: an MR early exit that proves less
    guarded = """\
msrv-floor:
  script:
    - cargo test --no-run -p jack-cli
    - |
      if [ "$CI_PIPELINE_SOURCE" = "merge_request_event" ]; then
        exit 0
      fi
    - cargo test -p jack-cli
  rules:
    - if: $CI_PIPELINE_SOURCE == "merge_request_event"
      changes: ["crates/**/*"]
    - if: $CI_COMMIT_BRANCH == $CI_DEFAULT_BRANCH
      changes: ["crates/**/*"]
"""
    expect("C: an MR early-exit guard is RED", False, tree(guarded, C), "C: msrv-floor")
    expect("C: ...and a reasoned declaration silences it", True,
           tree(guarded, C, "C msrv-floor  # MR runs compile mode; suites run on main only\n"))

    # (e) a scope that only names manifests must NOT count as coverage (fail closed)
    manifest_only = """\
build:
  script:
    - cargo build --workspace
  rules:
    - changes: ["crates/*/Cargo.toml"]
"""
    expect("A: a manifest-only glob is not coverage", False, tree(manifest_only, C), "A: on the mr")

    # (f) an empty CI file is RED, never green
    d = tree(wide, C)
    (d / CI_REL).write_text("")
    ok, _ = judge("", str(d), "empty")
    print("%-54s %s" % ("A/any: an empty CI file is RED, never green",
                        "ok" if not ok else "SELFTEST FAILED"))
    fails += 0 if not ok else 1

    # (g) a stale declaration is guidance nobody follows
    expect("decl: a stale declaration is RED", False,
           tree(wide, C, "B gone-job  # reason\n"), "not in")

    # (h) RULE D — the incident-1 mechanism, one crate deep. A job tests jack-cli, and jack-cli
    # depends on jack-core, but the job's `changes:` never names jack-core. Symmetric across both
    # shapes, so Rule B CANNOT see it: a shape-parity gate alone passes the !1543 tree. If this
    # case ever goes green, the gate has lost the only rule that catches tonight's actual break.
    dep_tree = {"jack-core": set(), "jack-cli": {"jack-core"}}
    dep_ci = """\
build:
  script:
    - cargo test --workspace
  rules:
    - if: $CI_PIPELINE_SOURCE == "merge_request_event"
      changes: ["crates/**/*"]
    - if: $CI_COMMIT_BRANCH == $CI_DEFAULT_BRANCH
      changes: ["crates/**/*"]
feature-live-transport:
  script:
    - cargo test -p jack-cli
  rules:
    - if: $CI_PIPELINE_SOURCE == "merge_request_event"
      changes: ["crates/jack-cli/**/*"]
    - if: $CI_COMMIT_BRANCH == $CI_DEFAULT_BRANCH
      changes: ["crates/jack-cli/**/*"]
"""
    expect("D: a job ignoring its crate's dep is RED", False,
           tree(dep_ci, dep_tree), "never triggers on jack-core")

    # (i) RATCHET: the same violation, baselined, is GREEN — and a NEW one is still RED. Without
    # the not-baselined arm, the baseline would be a blanket waiver and could never block anything.
    d = tree(dep_ci, dep_tree)
    Path(d, BASELINE_REL).parent.mkdir(parents=True, exist_ok=True)
    Path(d, BASELINE_REL).write_text("feature-live-transport jack-core\n")
    expect("D: ...baselined debt is GREEN (ratchet holds)", True, d)
    d2 = tree(dep_ci, dep_tree)
    Path(d2, BASELINE_REL).parent.mkdir(parents=True, exist_ok=True)
    Path(d2, BASELINE_REL).write_text("build jack-core\n")
    expect("D: ...debt NOT in the baseline is still RED", False, d2, "never triggers on jack-core")

    # (j) the baseline cannot launder: an entry that is no longer a violation is itself a RED, so
    # the file can only shrink.
    d3 = tree(wide, dep_tree)
    Path(d3, BASELINE_REL).parent.mkdir(parents=True, exist_ok=True)
    Path(d3, BASELINE_REL).write_text("build jack-core\n")
    expect("baseline: a PAID-DOWN entry is RED (file can only shrink)", False, d3, "no longer a violation")

    # (k) the ROOT-MANIFEST guard: a tree with no root Cargo.toml must FAIL, never pass. Every
    # inherited edge disappears without it, so the gate would report fewer violations than exist —
    # this exact shape produced a false green while this rule was being written (the replay tree
    # symlinked only `crates/`, so `feature-live-transport -> jack-core` went invisible and the
    # !1543 case looked clean).
    d4 = tree(wide, dep_tree)
    (d4 / "Cargo.toml").unlink()
    expect("root manifest missing => RED, never green", False, d4, "root manifest")

    # (l) RULE E: a `changes:` list that repeats a path is a RED. #662 found `tui-parity` listing
    # `capture-160x40-u3-fault/**/*` twice on main, so this arm replays exactly that shape: the
    # duplicate is real, the job is otherwise well-formed, and the finding must NAME both the job
    # and the repeated path — a RED that does not say which path is a scavenger hunt, not a guard.
    dup_ci = """\
build:
  script:
    - cargo build --workspace
  rules:
    - changes: ["crates/**/*", "conformance/fixtures/x/**/*", "conformance/fixtures/x/**/*"]
"""
    d5 = tree(dup_ci, {"jack-core": set()})
    expect("E: a repeated `changes:` path is RED", False, d5, "more than once")
    ok5, f5 = judge((d5 / CI_REL).read_text(), str(d5), "dup")
    if not any("conformance/fixtures/x/**/*" in x for x in f5):
        print("%-54s %s" % ("E: ...the finding NAMES the repeated path", "SELFTEST FAILED"))
        fails += 1
    else:
        print("%-54s %s" % ("E: ...the finding NAMES the repeated path", "ok"))
    # ...and the control: the same list with the duplicate removed is GREEN on E, so the arm above
    # is proving the duplicate and not merely that any `changes:` list trips the rule.
    d6 = tree(dup_ci.replace(', "conformance/fixtures/x/**/*"', "", 1), {"jack-core": set()})
    ok6, f6 = judge((d6 / CI_REL).read_text(), str(d6), "nodup")
    e6 = [x for x in f6 if x.startswith("E:")]
    if e6:
        print("%-54s %s" % ("E: ...deduped list raises NO E finding", "SELFTEST FAILED"))
        fails += 1
        print("   got=%r" % e6[:2])
    else:
        print("%-54s %s" % ("E: ...deduped list raises NO E finding", "ok"))

    if fails:
        print("SELFTEST FAILED: %d case(s) did not behave — a guard only ever seen to pass is a claim"
              % fails, file=sys.stderr)
        return 1
    print("self-test ok: RED is reachable for A, B and C, and a reasonless declaration is refused")
    return 0


def main(argv):
    root = Path(__file__).resolve().parents[3]
    if "--self-test" in argv and self_test():
        return 1
    ci = root / CI_REL
    if "--cross-check" in argv or "--self-test" in argv:
        if ci.is_file() and _cross_check(ci.read_text(), str(ci)):
            return 1
    if not ci.is_file():
        print("FAIL: %s missing at %s — cannot judge shape parity" % (CI_REL, root), file=sys.stderr)
        return 1
    ok, findings = judge(ci.read_text(), str(root), str(ci))
    for f in findings:
        print(("  " if f.startswith("DECLARATION") else "RED ") + f, file=sys.stderr)
    if not ok:
        print("FAIL: %d shape-parity finding(s) — an MR pipeline proves less than main does"
              % len(findings), file=sys.stderr)
        return 1
    jobs = _read_stdlib(ci.read_text())
    print("OK: %d job(s) — every workspace crate is covered on both shapes, and every main-vs-MR "
          "asymmetry is declared with a reason" % len(jobs))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
