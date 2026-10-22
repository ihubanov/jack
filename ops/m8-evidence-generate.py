#!/usr/bin/env python3
"""Regenerate / drift-check the five DERIVABLE fields of the M8 clean-container evidence (#198).

    ops/m8-evidence-generate.py --write        # regenerate the five fields in place
    ops/m8-evidence-generate.py --check        # fail if the committed five fields drift
    ops/m8-evidence-generate.py --self-test    # negative control: a hand-edit MUST be caught

TWO KINDS OF WRONG, with different remedies (#198 ruling, operator, 2026-10-14). `--check` does not
return one verdict; it distinguishes:
  * DRIFT  = FALSIFICATION — a GIT-AXIS field (`gate_sha`, `gate_runner_sha`) disagrees with what THIS
    tree derives: the evidence asserts a git fact that is false. `--write` fixes it with no measurement.
  * STALE  = STALENESS — ONLY the artifact trio disagrees: the evidence is still TRUE about the artifact
    it was MEASURED against, merely stale for the one just built. The remedy is NOT `--write`: that
    rewrites the trio while PRESERVING `nonce` and `container_image`, so it would assert a PASS for an
    artifact the A5 gate never saw — a fresh A5 run against THIS artifact is the only honest clear.

Since `rules:allow_failure` accepts only a boolean, the two kinds are carried by **two CI jobs**, each
scoping `--check` with `--only`: `m8-evidence-drift` (`--only git`) BLOCKS everywhere;
`m8-evidence-staleness` (`--only artifact`) is `allow_failure` off-tag and BLOCKING on a tag (and the
tags-only publish path). A single job with `allow_failure.exit_codes` was tried and does not work: the
object is IGNORED when `rules:` is present. `ci_wiring_ok()` gates that wiring.

**A GREEN LINE THAT ASSERTS A COMPARISON IT DID NOT TAKE IS THE SAME DEFECT CLASS** (on pipeline 5636,
2026-10-22). Two live instances: `--only git` compared its two keys and still printed "no artifact
this pipeline" on a main push whose sibling `m8-evidence-staleness` job had just derived the artifact
trio from the SAME workspace (jobs 70572 vs 70573); and `--only artifact` with zero keys printed OK,
which is the #198 flaw-2 skip on an evidence-only commit but a BROKEN BUILD on a tag. Both were hidden
because the wording lived inline in `main()`, where no negative control could reach it. So `report()`
is now the single pure function deciding `(exit_code, message)` from `(scope, pipeline kind, dist
state, keys compared)`, and `--self-test` asserts every reachable cell by substring — including what
each line must NOT say.

WHY (#198, operator ruling 2026-10-14). `docs/gates/m8-clean-container-gate.evidence` is a GENERATED
file nobody was generating, and it went stale FOUR times in one day — hand-maintaining a mirror of a
moving target. Five of its values are derivable from the pipeline that built the artifact, so they
are generated and drift-checked here in that pipeline, reusing the pattern `ip-provenance-report`
already uses (generate, then `git diff --exit-code`). `nonce` stays a manual re-run: a gate proving a
real model turn happened must not be synthesisable from git metadata. `container_image` joins it: the
recorded value is the RESOLVED digest of the base image, which only a container engine can produce —
see `derive()` for why pinning it as a string would defeat the purpose (#198 flaw 3).

The drift-check needs NO model endpoint and runs anywhere — which is the point, because this repo is
meant to be published and a check a public mirror can never satisfy is not a check for them.

NOT this script's job: the LIVE TURN. `ops/m8-clean-container-gate.sh` still HARD-FAILS on an unset
or unreachable endpoint (A0); it must never skip to get a pipeline green (#106). See
`docs/gates/m8-clean-container-gate.md` — the live-turn gate is the INTERNAL release check and
requires an endpoint.

The hand-edit negative control is mandatory: `--self-test` perturbs one generated field in a temp copy
and proves `--check` catches it.
"""
from __future__ import annotations

import argparse
import os
import pathlib
import re
import subprocess
import sys
import tempfile

EVIDENCE = "docs/gates/m8-clean-container-gate.evidence"
# Axis 1: the release surface whose newest change `gate_sha` must descend from.
SUBJECT_FILES = ["install.sh", "bootstrap.sh", "ops/release.sh", "Cargo.toml", "licensing"]
# Axis 2: the gate runner whose newest commit is the `gate_runner_sha` value.
RUNNER_FILES = ["ops/m8_clean_container_gate.py", "ops/m8-clean-container-gate.sh"]
# The five fields this script owns. `nonce`, `container_image` (both MEASURED by the gate — see
# below) and any prose are left EXACTLY as committed.
GENERATED = (
    "gate_sha",
    "artifact",
    "artifact_sha256",
    "artifact_source_sha",
    "gate_runner_sha",
)
_KEY = re.compile(r"^([a-z0-9_]+):\s*(.*)$")


def _sh(root: pathlib.Path, *args: str) -> str:
    return subprocess.run(
        ["git", "-C", str(root), *args], capture_output=True, text=True, check=True
    ).stdout.strip()


def pipeline_kind() -> str:
    """WHICH kind of pipeline this is: 'tag' | 'default' | 'branch' | 'mr' | 'local'.

    `shipping_pipeline()` says WHETHER the artifact trio is compared; this says WHICH case, because a
    single boolean conflates states with OPPOSITE meanings when zero keys are derived: a tag is
    GUARANTEED a build (`.release-inputs` matches every tag), a default-branch commit may be
    evidence-only (the diff missed `.release-inputs`, so no build ran — #198 flaw 2), a branch/MR
    tarball is a THROWAWAY built from its own commit, and a local run built nothing unless the caller
    did. "Zero artifact keys" is a broken build in the first case and a normal skip in the others.
    """
    if os.environ.get("CI_COMMIT_TAG"):
        return "tag"
    branch = os.environ.get("CI_COMMIT_BRANCH")
    if branch is not None:
        return "default" if branch == os.environ.get("CI_DEFAULT_BRANCH") else "branch"
    if os.environ.get("CI"):
        # On an MR pipeline GitLab leaves `CI_COMMIT_BRANCH` UNSET (the source branch lives in
        # `CI_MERGE_REQUEST_SOURCE_BRANCH_NAME`), so "no branch" in CI means a NON-SHIPPING pipeline —
        # never "no CI". Only a genuinely LOCAL run has no `CI` at all.
        return "mr"
    return "local"


def shipping_pipeline() -> bool:
    """Is THIS pipeline the one whose artifact SHIPS (the default branch, a tag, or a local run)?

    The artifact-bound fields describe the SHIPPING artifact. A branch/MR pipeline rebuilds the
    tarball from its OWN commit (`version = v<ver>-g<short-sha>`, ops/release.sh:92), so its artifact
    is a throwaway that can NEVER equal the committed one — comparing it there would red every code
    MR, which is the wall #196 removed. Only the default branch and tags produce the artifact the
    evidence is about; everywhere else the check is the git-derived fields alone.

    Derived from `pipeline_kind()` so the two can never disagree about what "shipping" means.
    """
    return pipeline_kind() in ("tag", "default", "local")


def _dist_scan(root: pathlib.Path) -> tuple[list[pathlib.Path], str]:
    """`(tarballs, state)` with state 'complete' | 'partial' | 'absent'.

    Read from the WORKSPACE, never from the `--only`-filtered dict: the filtered view drops the
    artifact key on `--only git`, which is precisely the job whose message must not claim the
    artifact was absent (live case: job 70572 said "no artifact this pipeline" while its sibling
    derived the trio from the same `dist/`).

    'partial' is a REAL failure worth separating from 'absent': the build wrote a tarball but no
    `.sha256` sidecar, so no artifact key can be derived. That is the same zero-key shape as "no
    build ran" with the opposite meaning, and the exit code must differ (see `report`).
    """
    dist = root / "dist"
    tarballs = sorted(dist.glob("jack-*-linux-x64.tar.gz")) if dist.is_dir() else []
    if not tarballs:
        return tarballs, "absent"
    sidecar = dist / (tarballs[-1].name + ".sha256")
    return tarballs, "complete" if sidecar.is_file() else "partial"


def derive(root: pathlib.Path, commit: str, include_artifact: bool = True) -> dict[str, str]:
    """The derivable values, from the git tree and (when present) the artifact the pipeline BUILT.

    **`gate_sha` is NOT the pipeline's own commit (#198 flaw 1).** Setting it to `commit` is
    self-referential — recording the value changes the value: `--write` puts A in the file, the
    commit moves the tree to B, the next pipeline derives B and reads A -> RED; `--write` gives B,
    commit -> C, RED at C. Green exactly once, on the pipeline before the commit, red for ever after.
    The STABLE choice with the SAME meaning ("a commit descending from the newest change on BOTH
    axes") is the **newest commit touching EITHER axis**: it changes exactly when the surface or the
    runner changes — precisely when the evidence SHOULD go stale — and committing the evidence does
    not perturb it.

    **The artifact-bound fields are OMITTED when no artifact is present**, so a pipeline that did not
    build (a commit touching only the evidence) still runs `--check` against the git-derived fields
    and leaves the artifact fields exactly as committed — instead of being unrunnable (#198 flaw 2).

    **`container_image` is NOT derivable here either (#198 flaw 3).** The runner records the RESOLVED
    digest of the base image (`image_digest()` -> `engine image inspect`, ops/m8_clean_container_gate.py
    :404), which needs a container engine and a registry the drift job has NOTHING of — the job's whole
    value is that it runs with no engine and no endpoint. Editing the runner to pin the digest as a
    string would defeat the point (the digest is recorded precisely to catch the mutable TAG resolving
    differently). So the digest is a MEASUREMENT of the run environment, taken by the gate at A5 and
    recorded beside the nonce — manual, like the nonce, for the same reason.

    **The artifact-bound fields are derived only on the SHIPPING pipeline** (`include_artifact`,
    set from `shipping_pipeline()`): a branch/MR build's tarball is a throwaway built from its own
    commit, so comparing it to the committed evidence would red every code MR. See `shipping_pipeline`.

    **The two shas are read with `--no-merges` (#198 flaw 4).** `git log -1 -- <path>` is
    CHECKOUT-DEPENDENT: history simplification can report a merge that merely combines two branches as
    the newest "touch" of a path in a merge-result/shallow graph and not in a local one — the same tree
    giving two answers, a RED that cannot be fixed from the branch (exactly what CI hit). Excluding
    merges makes each value the newest commit that actually CHANGED the file, stable across checkouts.
    """
    # `--no-merges` (#198 flaw 4): `git log -1 -- <path>` is CHECKOUT-DEPENDENT, because it applies
    # history SIMPLIFICATION — a merge that merely combines two branches can be reported as the newest
    # "touch" of a path in one graph and not another. CI checks out a merge-result/shallow graph, so it
    # resolved a merge commit that does not touch the runner at all (`git show --stat <merge> -- <path>`
    # is EMPTY) while a local checkout resolved the real commit — the same tree, two answers, a RED that
    # cannot be fixed from the branch. Excluding merges makes the value the newest commit that actually
    # CHANGED the file, identical in every graph that contains the history.
    fields = {
        "gate_sha": _sh(
            root, "log", "-1", "--no-merges", "--format=%H", "--", *SUBJECT_FILES, *RUNNER_FILES
        ),
        "gate_runner_sha": _sh(root, "log", "-1", "--no-merges", "--format=%H", "--", *RUNNER_FILES),
    }
    tarballs, state = _dist_scan(root)
    if state == "complete" and include_artifact:
        tarball = tarballs[-1]
        sha_file = root / "dist" / (tarball.name + ".sha256")
        fields["artifact"] = tarball.name
        fields["artifact_sha256"] = sha_file.read_text().split()[0]
        # The commit the ARTIFACT was built from — stable across evidence-only commits, because
        # those do not rebuild (the evidence is not a build input).
        fields["artifact_source_sha"] = commit
    return fields


def render(committed: str, fields: dict[str, str]) -> str:
    """Replace ONLY the generated fields; comments, `nonce`, `container_image` and the rest are untouched."""
    out = []
    for line in committed.splitlines():
        m = _KEY.match(line)
        if m and m.group(1) in fields:
            out.append(f"{m.group(1)}: {fields[m.group(1)]}")
        else:
            out.append(line)
    return "\n".join(out) + "\n"


def drift(committed: str, fields: dict[str, str]) -> str | None:
    """The first generated field that disagrees with `fields`, or None if all agree."""
    want = render(committed, fields)
    if want == committed:
        return None
    for a, b in zip(committed.splitlines(), want.splitlines()):
        if a != b:
            return f"  committed: {a}\n  derived:   {b}"
    return "  (line-count differs)"


# The GIT AXES: fields derived purely from the tree, no measurement. A disagreement here is a FALSE
# claim about git and is fixed for free. The ARTIFACT TRIO names an artifact; a disagreement there is
# the evidence being STALE, not false. They are different wrongs with different remedies (#198 ruling).
GIT_AXES = ("gate_sha", "gate_runner_sha")

# The two CI jobs that carry this check, one per KIND of wrong. A job per kind, because
# `rules:allow_failure` takes only a boolean and the job-level `allow_failure.exit_codes` object is
# IGNORED when `rules:` is present (measured on main: the drift job failed with allow_failure=False).
FALSIFICATION_JOB = "m8-evidence-drift"        # --only git       -> BLOCKING everywhere
STALENESS_JOB = "m8-evidence-staleness"        # --only artifact  -> allow_failure off-tag; blocks on a tag


def classify(committed: str, fields: dict[str, str]) -> tuple[str, str | None]:
    """('OK', None) | ('DRIFT', detail) | ('STALE', detail) — the #198 split.

    **DRIFT = FALSIFICATION**: a GIT-AXIS field disagrees with what THIS tree derives. The evidence
    asserts a git fact that is false; regenerating (`--write`) fixes it with no measurement -> BLOCKING.
    **STALE = STALENESS**: ONLY the artifact trio disagrees. The evidence is still TRUE about the
    artifact it was measured against, merely stale for the one just built -> report-only off-tag.
    """
    want = render(committed, fields)
    if want == committed:
        return ("OK", None)
    diffs = [(a, b) for a, b in zip(committed.splitlines(), want.splitlines()) if a != b]
    if not diffs:
        return ("DRIFT", "  (line-count differs)")
    keys = {line.split(":", 1)[0].strip() for line, _ in diffs}
    verdict = "DRIFT" if keys & set(GIT_AXES) else "STALE"
    return (verdict, f"  committed: {diffs[0][0]}\n  derived:   {diffs[0][1]}")


def remedy(verdict: str, detail: str) -> str:
    """The message for a NON-OK verdict. The STALE remedy must NOT name the writer: `--write` PRESERVES
    nonce + container_image, so on the trio it FABRICATES — a PASS asserted for an artifact the A5 gate
    never saw. Only a fresh A5 run against THIS artifact can clear STALENESS."""
    if verdict == "STALE":
        return (
            "STALE (#198): this pipeline built a DIFFERENT artifact than the evidence names. The\n"
            "evidence is still TRUE about the artifact it was measured against — stale, not wrong.\n"
            "It CANNOT be cleared by regenerating the fields: that rewrites the artifact trio while\n"
            "PRESERVING nonce and container_image, asserting a PASS for an artifact the A5 gate never saw.\n"
            "  fix: re-run the A5 gate against THIS artifact, and record nonce + container_image from that run.\n"
            + detail
        )
    return (
        "DRIFT (#198): a GIT-AXIS field disagrees with what this tree derives — a false git claim.\n"
        "  regenerate: ops/m8-evidence-generate.py --write, then commit the result.\n" + detail
    )


def _artifact_desc(state: str) -> str:
    return {
        "complete": "artifact present",
        "partial": "artifact INCOMPLETE (tarball, no .sha256)",
        "absent": "artifact absent",
    }[state]


def report(scope: str, kind: str, state: str, n_git: int, n_art: int) -> tuple[int, str]:
    """`(exit_code, line)` for a `--check` run: the ONE place the wording and code are decided.

    Every line names BOTH quantities — how many keys were compared, split by axis, and whether an
    artifact was present — because the defect this replaces was a line asserting one while measuring
    the other. The three inputs that actually decide the outcome are `scope` (`--only`), `kind`
    (`pipeline_kind()`), and `state` (`_dist_scan`); none alone suffices:
      * `scope` alone cannot: `--only artifact` on a shipping pipeline compares zero keys for two
        opposite reasons — no build ran (N/A) vs a partial build (BROKEN).
      * `shipping` alone cannot: a non-shipping pipeline derives zero artifact keys BY DESIGN.
      * the compared count alone cannot: 0 keys is healthy in three cells and a defect in two.
    """
    counts = (
        f"{n_git + n_art} key(s) compared (git: {n_git}, artifact: {n_art}); "
        f"{_artifact_desc(state)}"
    )
    if n_art:
        return 0, f"OK — {counts}"
    if scope == "git":
        # The artifact axis is out of scope BY FLAG, not absent. Never "no artifact this pipeline":
        # on job 70572 (main push, build 70561 green) the artifact existed and that line denied it.
        return 0, f"OK — {counts}; artifact axis out of scope (--only git)"
    if kind == "tag":
        return 1, (
            f"ERROR — {counts}: the build is guaranteed on a tag (.release-inputs matches every tag), "
            "so zero artifact keys means a missing or PARTIAL dist/ — a broken build, not a skip"
        )
    if kind == "default" and state == "partial":
        return 1, (
            f"ERROR — partial build: {counts}: dist/ holds a tarball with no .sha256 sidecar, so no "
            "artifact key can be derived — the build broke, it did not skip"
        )
    if kind == "default":
        return 0, (
            f"N/A — {counts}: no artifact this commit (the diff missed .release-inputs, so no build "
            "ran); the artifact lines stay as committed"
        )
    if kind == "local":
        return 0, (
            f"N/A — {counts}: local run with nothing in dist/ — build the release to compare the trio; "
            "the artifact lines stay as committed"
        )
    return 0, (
        f"N/A — {counts}: non-shipping pipeline — a branch/MR tarball is a throwaway built from its "
        "own commit and is never compared"
    )


def _job_block(src: str, name: str) -> str | None:
    m = re.search(rf"^{re.escape(name)}:\n(.*?)(?=^\S)", src, re.M | re.S)
    return m.group(1) if m else None


def ci_wiring_ok() -> bool:
    """Gate the gate's own wiring (#198 ruling): ONE job per KIND of wrong.

    * `m8-evidence-drift` runs `--only git` and BLOCKS everywhere (no `allow_failure: true`).
    * `m8-evidence-staleness` runs `--only artifact`, is `allow_failure: true` off-tag, and BLOCKS on
      a tag via its own `$CI_COMMIT_TAG` rule with `allow_failure: false`.
    A job whose own wiring cannot be checked is reviewed on a promise (#194)."""
    src = (pathlib.Path(__file__).resolve().parent.parent / ".gitlab-ci.yml").read_text()
    fals = _job_block(src, FALSIFICATION_JOB)
    stale = _job_block(src, STALENESS_JOB)
    if fals is None or stale is None:
        return False
    fals_blocking = "--only git" in fals and "allow_failure: true" not in fals
    stale_ok = (
        "--only artifact" in stale
        and "allow_failure: true" in stale
        and bool(re.search(r"\$CI_COMMIT_TAG", stale))
        and "allow_failure: false" in stale
    )
    return fals_blocking and stale_ok


def self_test() -> int:
    """Negative control (#198): a hand-edited generated field MUST be caught; a clean file must not."""
    fails = 0
    good = (
        f"{EVIDENCE} placeholder header\n"
        "gate_sha: aaaa\nartifact: jack-v0.2.0-gaaaa-linux-x64.tar.gz\nartifact_sha256: 11\n"
        "artifact_source_sha: aaaa\ncontainer_image: debian@sha256:22\n"
        "gate_runner_sha: bbbb\nnonce: M8-keepme\n"
    )
    fields = {
        "gate_sha": "aaaa",
        "artifact": "jack-v0.2.0-gaaaa-linux-x64.tar.gz",
        "artifact_sha256": "11",
        "artifact_source_sha": "aaaa",
        "gate_runner_sha": "bbbb",
    }

    def ok(m):
        print(f"  ok:   {m}")

    def bad(m):
        nonlocal fails
        print(f"  FAIL: {m}", file=sys.stderr)
        fails += 1

    if drift(good, fields) is None:
        ok("clean file: no drift")
    else:
        bad("clean file must NOT be flagged")

    # A HAND-EDIT to a generated field must be caught — the field is derived, so a hand value drifts.
    hand = good.replace("artifact_sha256: 11", "artifact_sha256: HANDEDITED")
    if drift(hand, fields) is not None:
        ok("hand-edited generated field: drift CAUGHT")
    else:
        bad("a hand-edited generated field must be flagged as drift")

    # `nonce` is NOT generated — editing it MUST NOT be reported as drift.
    nonce_edit = good.replace("nonce: M8-keepme", "nonce: M8-fresh")
    if drift(nonce_edit, fields) is None:
        ok("nonce is preserved, never drift")
    else:
        bad("a changed nonce must not be drift — nonce is manual")

    # FLAW 3 (#198): `container_image` is NOT generated either — its value is the RESOLVED digest the
    # gate measured, which the no-engine drift job cannot reproduce. Editing it MUST NOT be drift.
    image_edit = good.replace("container_image: debian@sha256:22", "container_image: debian@sha256:99")
    if drift(image_edit, fields) is None:
        ok("container_image is preserved, never drift")
    else:
        bad("a changed container_image must not be drift — it is measured by the gate")

    # RULING (operator, 2026-10-14): a wrong field is one of TWO KINDS, with different remedies.
    #   DRIFT (falsification): a GIT-AXIS field disagrees with what THIS tree derives -> the evidence
    #     asserts a git fact that is FALSE; regenerating costs nothing (no measurement) -> BLOCKING.
    #   STALE (staleness): ONLY the artifact TRIO disagrees -> the evidence is still TRUE about the
    #     artifact it was measured against, merely stale for the one just built -> report-only.
    # The remedy differs because --write FABRICATES on the trio: it rewrites artifact/… while
    # PRESERVING nonce + container_image, asserting a PASS for an artifact the A5 gate never saw.
    trio_stale = (
        f"{EVIDENCE} placeholder header\n"
        "gate_sha: aaaa\nartifact: jack-v0.2.0-gAAAA-linux-x64.tar.gz\nartifact_sha256: 11\n"
        "artifact_source_sha: AAAA\ncontainer_image: debian@sha256:22\n"
        "gate_runner_sha: bbbb\nnonce: M8-oldrun\n"
    )
    fields_newart = {
        "gate_sha": "aaaa", "gate_runner_sha": "bbbb",
        "artifact": "jack-v0.2.0-gBBBB-linux-x64.tar.gz", "artifact_sha256": "22",
        "artifact_source_sha": "BBBB",
    }
    v, _ = classify(trio_stale, fields_newart)
    if v == "STALE":
        ok("git axes agree, trio differs -> STALE (not DRIFT)")
    else:
        bad(f"a stale trio must be STALE, got {v!r}")
    if "--write" not in remedy("STALE", "x"):
        ok("the STALE remedy does NOT recommend --write (which would fabricate on the trio)")
    else:
        bad("the STALE remedy must not recommend --write")

    # A GIT-AXIS disagreement is DRIFT (falsification) — its remedy IS --write.
    v2, _ = classify(trio_stale.replace("gate_sha: aaaa", "gate_sha: zzzz"), fields_newart)
    if v2 == "DRIFT":
        ok("a git-axis disagreement -> DRIFT (falsification)")
    else:
        bad(f"a git-axis disagreement must be DRIFT, got {v2!r}")
    if "--write" in remedy("DRIFT", "x"):
        ok("the DRIFT remedy recommends --write")
    else:
        bad("the DRIFT remedy must recommend --write")

    # THE GREEN-LINE CELLS. A line that asserts a comparison it did NOT take is the same defect as a
    # wrong red. Every reachable cell is asserted by EXACT substring, including what it must NOT say:
    # the first cell is the live 70572 case — a main push that BUILT, whose sibling job derived the
    # artifact trio from the same dist/, while this line claimed "no artifact this pipeline".
    for desc, cell, want_code, musts, must_not in (
        (
            "--only git on a pipeline that BUILT (live 70572)",
            ("git", "default", "complete", 2, 0), 0,
            ("2 key(s) compared (git: 2, artifact: 0); artifact present",
             "artifact axis out of scope (--only git)"),
            "no artifact this pipeline",
        ),
        (
            "--only git, no build this commit",
            ("git", "default", "absent", 2, 0), 0,
            ("2 key(s) compared (git: 2, artifact: 0); artifact absent",),
            "artifact present",
        ),
        (
            "--only artifact with the trio compared",
            ("artifact", "default", "complete", 0, 3), 0,
            ("OK — 3 key(s) compared (git: 0, artifact: 3); artifact present",),
            "five",
        ),
        (
            "branch/MR: zero keys is a THROWAWAY, not a broken build",
            ("artifact", "mr", "complete", 0, 0), 0,
            ("N/A — 0 key(s) compared (git: 0, artifact: 0); artifact present",
             "a branch/MR tarball is a throwaway"),
            "ERROR",
        ),
        (
            "evidence-only commit on main: no build ran",
            ("artifact", "default", "absent", 0, 0), 0,
            ("N/A — 0 key(s) compared", "the diff missed .release-inputs"),
            "ERROR",
        ),
        (
            "partial build on main: tarball without a sidecar is BROKEN",
            ("artifact", "default", "partial", 0, 0), 1,
            ("ERROR — partial build", "no .sha256 sidecar"),
            "N/A",
        ),
        (
            "a TAG with zero artifact keys: the build is guaranteed, so it BROKE",
            ("artifact", "tag", "absent", 0, 0), 1,
            ("ERROR — 0 key(s) compared (git: 0, artifact: 0); artifact absent",
             "a broken build, not a skip"),
            "N/A",
        ),
        (
            "local run, nothing built: N/A, never a green artifact claim",
            ("artifact", "local", "absent", 0, 0), 0,
            ("N/A — 0 key(s) compared", "local run with nothing in dist/"),
            "OK",
        ),
        (
            "--only both, artifact present: names all five",
            ("both", "default", "complete", 2, 3), 0,
            ("OK — 5 key(s) compared (git: 2, artifact: 3); artifact present",),
            "",
        ),
    ):
        code, line = report(*cell)
        missing = [m for m in musts if m not in line]
        if code != want_code:
            bad(f"report {desc}: exit {code}, want {want_code} — {line!r}")
        elif missing:
            bad(f"report {desc}: message lacks {missing!r} — got {line!r}")
        elif must_not and must_not in line:
            bad(f"report {desc}: message MUST NOT say {must_not!r} — got {line!r}")
        else:
            ok(f"report: {desc}")

    # WIRING GATE (#198 ruling): ONE job per kind — falsification BLOCKS, staleness REPORTS off-tag.
    if ci_wiring_ok():
        ok(".gitlab-ci.yml: drift job blocks; staleness job is allow_failure off-tag, blocks on a tag")
    else:
        bad(".gitlab-ci.yml: the two-job allow_failure wiring is wrong")

    # FLAW 2 (#198): a pipeline with NO artifact derives only the git-derived fields; the artifact
    # lines are left EXACTLY as committed -> no drift, so the check is satisfiable without a build.
    partial = {"gate_sha": "aaaa", "gate_runner_sha": "bbbb"}
    if drift(good, partial) is None:
        ok("no artifact this pipeline: artifact lines untouched, no drift")
    else:
        bad("a no-artifact pipeline must not drift the artifact lines")

    # FLAW 1 (#198): the ITERATION. `--write` at A, commit (the tree moves to B), `--check` at B must
    # be GREEN. Proved on a real throwaway repo: `gate_sha` is the newest commit touching an AXIS, so
    # committing the evidence does not perturb it. (The old `gate_sha = commit` was green once and
    # red for ever after.)
    try:
        d = pathlib.Path(tempfile.mkdtemp())
        p = d / "ops"
        p.mkdir()
        (p / "m8_clean_container_gate.py").write_text('DEFAULT_IMAGE = "debian@sha256:22"\n')
        (d / "install.sh").write_text("x\n")

        def g(*a):
            return subprocess.run(
                ["git", "-C", str(d), *a], capture_output=True, text=True, check=True
            ).stdout.strip()

        g("init", "-q")
        g("config", "user.email", "t@t")
        g("config", "user.name", "t")
        g("add", "-A")
        g("commit", "-qm", "surface v1")
        a = g("rev-parse", "HEAD")
        if derive(d, a)["gate_sha"] != a:
            bad("gate_sha must be the newest AXIS commit")
        else:
            ok("gate_sha = the newest axis commit")
        # an EVIDENCE-ONLY commit (touches no axis file) must NOT move gate_sha
        (d / "note").write_text("e\n")
        g("add", "-A")
        g("commit", "-qm", "evidence only")
        if derive(d, g("rev-parse", "HEAD"))["gate_sha"] == a:
            ok("iteration: gate_sha is stable across an evidence-only commit (no self-reference)")
        else:
            bad("gate_sha moved on an evidence-only commit — self-referential")

        # FLAW 4 (#198): a MERGE commit that touches NO axis file must NOT be chosen. CI checks out a
        # merge-result graph, where history simplification reported such a merge as the newest "touch"
        # of the runner path (a RED that cannot be fixed from a branch). `--no-merges` excludes it.
        main_branch = g("rev-parse", "--abbrev-ref", "HEAD")
        g("checkout", "-q", "-b", "side")
        (d / "unrelated").write_text("u\n")
        g("add", "-A")
        g("commit", "-qm", "side change, no axis file")
        g("checkout", "-q", main_branch)
        g("merge", "-q", "--no-ff", "-m", "merge side (no axis file)", "side")
        if derive(d, g("rev-parse", "HEAD"))["gate_sha"] == a:
            ok("a MERGE that touches no axis file is NOT chosen (--no-merges)")
        else:
            bad("a merge commit was chosen as gate_sha — git log is checkout-dependent")

        # A branch/MR pipeline (`include_artifact=False`) rebuilds a THROWAWAY tarball from its own
        # commit, so its artifact fields must be OMITTED even when dist/ is present — else every code
        # MR would red on an artifact that can never match the committed evidence.
        ddist = d / "dist"
        ddist.mkdir()
        (ddist / "jack-v0.2.0-gdeadbee-linux-x64.tar.gz").write_text("t\n")
        (ddist / "jack-v0.2.0-gdeadbee-linux-x64.tar.gz.sha256").write_text("d" * 64 + "\n")
        if "artifact" in derive(d, a, include_artifact=True):
            ok("shipping pipeline: artifact fields derived from dist/")
        else:
            bad("shipping pipeline must derive the artifact fields")
        if "artifact" not in derive(d, a, include_artifact=False):
            ok("MR pipeline: artifact fields OMITTED (no wall on a throwaway build)")
        else:
            bad("an MR pipeline must not derive artifact fields from its throwaway tarball")
    except Exception as exc:  # noqa: BLE001 — a self-test infrastructure failure is a FAIL
        bad(f"iteration proof errored: {exc}")

    # `shipping_pipeline()` decides whether the artifact fields are compared AT ALL — a wrong answer
    # either reds every MR (a false True) or silently skips the real check on main (a false False).
    # Exercise the CI env matrix directly: no git, no build, no engine needed.
    saved = dict(os.environ)

    def ships(**env: str) -> tuple[bool, str]:
        for k in ("CI_COMMIT_TAG", "CI_COMMIT_BRANCH", "CI_DEFAULT_BRANCH", "CI", "CI_PIPELINE_SOURCE"):
            os.environ.pop(k, None)
        os.environ.update(env)
        return shipping_pipeline(), pipeline_kind()

    SHIPPING_KINDS = ("tag", "default", "local")
    try:
        for name, env, want, want_kind in (
            ("a tag", dict(CI_COMMIT_TAG="v1", CI="true"), True, "tag"),
            ("the default branch", dict(CI_COMMIT_BRANCH="main", CI_DEFAULT_BRANCH="main", CI="true"), True, "default"),
            ("a feature branch", dict(CI_COMMIT_BRANCH="feat", CI_DEFAULT_BRANCH="main", CI="true"), False, "branch"),
            ("a merge-request pipeline", dict(CI="true", CI_PIPELINE_SOURCE="merge_request_event"), False, "mr"),
            ("a local run", {}, True, "local"),
        ):
            got, got_kind = ships(**env)
            if got == want and got_kind == want_kind:
                ok(f"shipping_pipeline: {name} -> {got} ({got_kind})")
            else:
                bad(f"shipping_pipeline: {name} want {want}/{want_kind}, got {got}/{got_kind}")
            # The two must not disagree about what "shipping" MEANS — `report` keys its wording on
            # `kind` while `derive` keys its artifact comparison on `shipping`.
            if got != (got_kind in SHIPPING_KINDS):
                bad(f"shipping_pipeline and pipeline_kind disagree for {name}: {got} vs {got_kind}")
    finally:
        os.environ.clear()
        os.environ.update(saved)

    if fails:
        print(f"SELF-TEST FAIL: {fails} case(s)", file=sys.stderr)
        return 1
    print(
        "SELF-TEST PASS: hand-edit RED; nonce AND container_image preserved; "
        "no-artifact satisfiable; gate_sha stable."
    )
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description="Regenerate/drift-check the M8 evidence (#198)")
    g = ap.add_mutually_exclusive_group(required=True)
    g.add_argument("--write", action="store_true", help="regenerate the generated fields in place")
    g.add_argument("--check", action="store_true", help="fail if the committed fields drift")
    g.add_argument("--self-test", action="store_true", help="negative-controlled self-check")
    ap.add_argument(
        "--only", choices=("both", "git", "artifact"), default="both",
        help="scope --check to one KIND of wrong: `git` (falsification) or `artifact` (staleness). "
             "The two CI jobs use this so each can carry its own allow_failure; `both` is for local use.",
    )
    args = ap.parse_args()

    if args.self_test:
        return self_test()

    root = pathlib.Path(__file__).resolve().parent.parent
    ev = root / EVIDENCE
    if not ev.is_file():
        print(f"ERROR: {EVIDENCE} not found", file=sys.stderr)
        return 1
    commit = subprocess.run(
        ["git", "-C", str(root), "rev-parse", "HEAD"], capture_output=True, text=True
    ).stdout.strip()
    # CI carries the built commit; prefer it so a detached CI checkout is exact.
    if ci := os.environ.get("CI_COMMIT_SHA"):
        commit = ci

    kind = pipeline_kind()
    # BOTH inputs read BEFORE the `--only` filter: the filter drops the artifact key on `--only git`,
    # so anything read off the filtered dict would report "no artifact" in exactly the job that must
    # describe the artifact it is not comparing.
    state = _dist_scan(root)[1]
    fields = derive(root, commit, include_artifact=shipping_pipeline())
    # Scope to ONE kind of wrong (the two CI jobs). A scoped check exits 1 on its own failure, so the
    # job that owns the kind can carry a boolean allow_failure — `rules:allow_failure` takes only a
    # boolean, and the job-level `allow_failure.exit_codes` object was IGNORED under `rules:` (#198).
    if args.only == "git":
        fields = {k: v for k, v in fields.items() if k in GIT_AXES}
    elif args.only == "artifact":
        fields = {k: v for k, v in fields.items() if k not in GIT_AXES}
    n_git = sum(1 for k in fields if k in GIT_AXES)
    n_art = len(fields) - n_git
    committed = ev.read_text()
    if args.write:
        # --write clears the GIT AXES only. It PRESERVES nonce + container_image, so it must never be
        # used to "clear" a stale artifact trio: that would assert a PASS the A5 gate never took.
        ev.write_text(render(committed, fields))
        print(
            f"regenerated {len(fields)} of {len(GENERATED)} generated fields in {EVIDENCE} "
            f"(nonce/container_image preserved)"
        )
        return 0
    # ZERO artifact keys (and artifact is in scope): `classify` would say OK for the trivial reason
    # that the artifact lines are not in `fields` — it never looked at them. That green line is the
    # defect; the code and the wording come from `report`, which distinguishes the skip from the break.
    if args.only != "git" and n_art == 0:
        code, line = report(args.only, kind, state, n_git, n_art)
        print(f"{EVIDENCE}: {line}", file=sys.stderr if code else sys.stdout)
        return code
    _, line = report(args.only, kind, state, n_git, n_art)
    verdict, detail = classify(committed, fields)
    if verdict == "OK":
        print(f"{EVIDENCE}: {line}")
        return 0
    # Non-OK => exit 1. WHICH job runs this decides what a failure means (#198 ruling): the
    # FALSIFICATION job (`--only git`) BLOCKS everywhere; the STALENESS job (`--only artifact`) is
    # `allow_failure` off-tag and blocking on a tag. The verdict itself (DRIFT/STALE) is in the message.
    print(f"{EVIDENCE} — {line}", file=sys.stderr)
    print(remedy(verdict, detail), file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
