#!/usr/bin/env python3
"""Regenerate / drift-check the five DERIVABLE fields of the M8 clean-container evidence (#198).

    ops/m8-evidence-generate.py --write        # regenerate the five fields in place
    ops/m8-evidence-generate.py --check        # fail if the committed five fields drift
    ops/m8-evidence-generate.py --self-test    # negative control: a hand-edit MUST be caught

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


def shipping_pipeline() -> bool:
    """Is THIS pipeline the one whose artifact SHIPS (the default branch or a tag)?

    The artifact-bound fields describe the SHIPPING artifact. A branch/MR pipeline rebuilds the
    tarball from its OWN commit (`version = v<ver>-g<short-sha>`, ops/release.sh:92), so its artifact
    is a throwaway that can NEVER equal the committed one — comparing it there would red every code
    MR, which is the wall #196 removed. Only the default branch and tags produce the artifact the
    evidence is about; everywhere else the check is the git-derived fields alone.

    On an MR pipeline GitLab leaves `CI_COMMIT_BRANCH` UNSET (the source branch lives in
    `CI_MERGE_REQUEST_SOURCE_BRANCH_NAME`), so "no branch" is NOT the same as "no CI": in CI it means
    a non-shipping pipeline. Only a genuinely LOCAL run (no `CI`) is trusted to mean the caller built
    the real thing.
    """
    if os.environ.get("CI_COMMIT_TAG"):
        return True
    branch = os.environ.get("CI_COMMIT_BRANCH")
    if branch is not None:
        return branch == os.environ.get("CI_DEFAULT_BRANCH")
    return not os.environ.get("CI")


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
    dist = root / "dist"
    tarballs = sorted(dist.glob("jack-*-linux-x64.tar.gz")) if dist.is_dir() else []
    if tarballs and include_artifact:
        tarball = tarballs[-1]
        sha_file = dist / (tarball.name + ".sha256")
        if sha_file.is_file():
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
    """The first generated field that disagrees with `fields`, or None if all six agree."""
    want = render(committed, fields)
    if want == committed:
        return None
    for a, b in zip(committed.splitlines(), want.splitlines()):
        if a != b:
            return f"  committed: {a}\n  derived:   {b}"
    return "  (line-count differs)"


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

    def ships(**env: str) -> bool:
        for k in ("CI_COMMIT_TAG", "CI_COMMIT_BRANCH", "CI_DEFAULT_BRANCH", "CI", "CI_PIPELINE_SOURCE"):
            os.environ.pop(k, None)
        os.environ.update(env)
        return shipping_pipeline()

    try:
        for name, env, want in (
            ("a tag", dict(CI_COMMIT_TAG="v1", CI="true"), True),
            ("the default branch", dict(CI_COMMIT_BRANCH="main", CI_DEFAULT_BRANCH="main", CI="true"), True),
            ("a feature branch", dict(CI_COMMIT_BRANCH="feat", CI_DEFAULT_BRANCH="main", CI="true"), False),
            ("a merge-request pipeline", dict(CI="true", CI_PIPELINE_SOURCE="merge_request_event"), False),
            ("a local run", {}, True),
        ):
            got = ships(**env)
            if got == want:
                ok(f"shipping_pipeline: {name} -> {got}")
            else:
                bad(f"shipping_pipeline: {name} want {want}, got {got}")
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

    fields = derive(root, commit, include_artifact=shipping_pipeline())
    committed = ev.read_text()
    if args.write:
        ev.write_text(render(committed, fields))
        print(f"regenerated {len(GENERATED)} fields in {EVIDENCE}")
        return 0
    d = drift(committed, fields)
    if d is None:
        # No-artifact pipeline (#198 flaw 2): only the git-derived fields were available, so the
        # artifact lines were left exactly as committed — say so, rather than claim a check we did not do.
        if "artifact" in fields:
            print(f"{EVIDENCE}: OK — all five derivable fields agree with the built artifact")
        else:
            print(f"{EVIDENCE}: OK — git-derived fields agree (no artifact this pipeline; artifact lines kept as committed)")
        return 0
    print(f"ERROR: {EVIDENCE} drifted from the built artifact (#198):", file=sys.stderr)
    print(d, file=sys.stderr)
    print("  regenerate: ops/m8-evidence-generate.py --write, then commit the result", file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
