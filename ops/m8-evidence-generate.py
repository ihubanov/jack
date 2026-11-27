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
`m8-evidence-staleness` (`--only artifact`) REPORTS off-tag (rule-level `allow_failure: true`) and
BLOCKS on a tag (job-level `allow_failure: false`), where `publish` NEEDS it. A single job with
`allow_failure.exit_codes` was tried and does not work: the object is IGNORED when `rules:` is
present. `ci_wiring_ok()` gates that wiring.

**ON A TAG THE COMMITTED ARTIFACT TRIO IS UNSATISFIABLE (#431), so the tag path changes its truth
source for that axis only.** `derive()` records `artifact_source_sha = $CI_COMMIT_SHA`, and the
evidence is committed IN that commit — a SHA-1 fixed point no commit can contain; and
`scripts/release.sh` names the tag artifact deterministically but `tar -czf` is not byte-reproducible, so
`artifact_sha256` cannot be known before the build either. Therefore, on a tag this script compares
the **git pair against the committed file** (exactly as `--only git` does) and the **three artifact
keys against the tag's OWN pipeline artifact**: deterministic name vs the tarball `release.sh` wrote,
the pipeline's sidecar vs the digest recomputed from its bytes, and `$CI_COMMIT_SHA` vs the commit
the tag ref resolves to. That is five real comparisons, none deleted (`render()` would silently skip
a key missing from `fields`, which is the vacuity class). Off-tag behaviour is untouched: on the
default branch, a branch, an MR or a local run the artifact trio is still compared to the committed
file exactly as before. See `check_tag()`.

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
import contextlib
import hashlib
import io
import os
import pathlib
import re
import subprocess
import sys
import tempfile

EVIDENCE = "docs/gates/m8-clean-container-gate.evidence"
HEADER = """# #97 clean-container gate — last PASS evidence. REGENERATED, not hand-maintained (#198).
#
# The former m8-gate-staleness check (ops/m8_gate_staleness.sh, deleted 2026-10-29) read this file
# for a `verdict_runner_sha` field. That field was never a real evidence field, so the check could
# only ever report INDETERMINATE and no regeneration could green it; it was removed rather than
# regenerated. This file remains the clean-container gate's evidence record; the live consumers are
# `m8-evidence-drift` (`--check --only git`) and `m8-evidence-staleness` (`--check --only artifact`).
#
# DO NOT HAND-EDIT THIS FILE. FIVE of the seven values below are derivable from the pipeline that
# built the artifact (gate_sha, artifact, artifact_sha256, artifact_source_sha, gate_runner_sha).
# `nonce` and `container_image` are MEASURED and never derived: `nonce` requires the live A5 turn,
# and `container_image` is the RESOLVED digest only a container engine can produce. Hand-maintaining
# a mirror of a moving target is what produced THREE staleness events in one hour on 2026-10-14 —
# see #198 for the generate-and-drift-check design, and #196/#197 for why a stale value could not
# be fixed at all.
#
"""

# Axis 1: the release surface whose newest change `gate_sha` must descend from.
SUBJECT_FILES = ["install.sh", "bootstrap.sh", "scripts/release.sh", "Cargo.toml", "licensing"]
# Axis 2: the gate runner whose newest commit is the `gate_runner_sha` value.
RUNNER_FILES = ["ops/m8_clean_container_gate.py", "ops/m8-clean-container-gate.sh"]
# The five fields this script owns. `nonce`, `container_image` (both MEASURED by the gate — see
# below) and the per-run notes after the keys are left EXACTLY as committed. The CONTRACT HEADER
# above the first key is owned too, so a stale header can never survive a regeneration (#198).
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
    evidence-only (no build ran — #198 flaw 2), a branch/MR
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
    tarball from its OWN commit (`version = v<ver>-g<short-sha>`, scripts/release.sh:92), so its artifact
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
    """Replace the CONTRACT HEADER and the generated fields. Per-run notes, `nonce` and
    `container_image` are untouched: the header is the block before the first key."""
    lines = committed.splitlines()
    first_key = next((n for n, l in enumerate(lines) if _KEY.match(l)), len(lines))
    out = HEADER.rstrip("\n").splitlines() + lines[first_key:]
    for n, line in enumerate(out):
        m = _KEY.match(line)
        if m and m.group(1) in fields:
            out[n] = f"{m.group(1)}: {fields[m.group(1)]}"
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
# The ARTIFACT AXIS, in the only form that is satisfiable on a TAG (#431): the claim is asserted
# against the pipeline's OWN release product, not the committed trio.
ART_AXES = ("artifact", "artifact_sha256", "artifact_source_sha")
# `scripts/release.sh`'s default target is x86_64-unknown-linux-musl, whose slug is "linux-x64"
# (`artifact_slug()` there); `build` is the only release job a tag creates, and it uses that default.
TAG_ARTIFACT_SLUG = "linux-x64"

# The two CI jobs that carry this check, one per KIND of wrong. A job per kind, because
# `rules:allow_failure` takes only a boolean and the job-level `allow_failure.exit_codes` object is
# IGNORED when `rules:` is present (measured on main: the drift job failed with allow_failure=False).
FALSIFICATION_JOB = "m8-evidence-drift"        # --only git       -> BLOCKING everywhere
STALENESS_JOB = "m8-evidence-staleness"        # --only artifact  -> allow_failure off-tag; blocks on a tag
PUBLISH_JOB = "publish"                        # tags-only upload; MUST need the tag artifact gate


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
            "On a default-branch (main) pipeline this STALE is EXPECTED and BY DESIGN, NOT a\n"
            "regression: the release tarball name carries the merge's short sha, so the trio cannot\n"
            "match after a code merge (#198/#197). That is why this job REPORTS here\n"
            "(`allow_failure: true`) instead of blocking main; on a TAG the same job BLOCKS for real\n"
            "(`allow_failure: false`), because the tag is where the claim actually ships.\n"
            "It CANNOT be cleared by regenerating the fields: that rewrites the artifact trio while\n"
            "PRESERVING nonce and container_image, asserting a PASS for an artifact the A5 gate never saw.\n"
            "  fix: re-run the A5 gate against THIS artifact, and record nonce + container_image from that\n"
            "       run — that fresh measurement, and only that, clears it. Never a regenerate.\n"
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


def _sha256_file(path: pathlib.Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def _committed_values(text: str) -> dict[str, str]:
    out: dict[str, str] = {}
    for line in text.splitlines():
        m = _KEY.match(line)
        if m:
            out[m.group(1)] = m.group(2).strip()
    return out


def _diff_lines(diffs: list[tuple[str, str, str]]) -> str:
    return "\n".join(f"  {k}: expected {e!r}, observed {o!r}" for k, e, o in diffs)


def tag_artifact_claims(
    root: pathlib.Path, tag: str, commit: str
) -> tuple[dict[str, str], dict[str, str]]:
    """`(observed, expected)` for the three ARTIFACT AXES on a TAG (#431).

    `observed` is what the pipeline's own release product says; `expected` is produced
    INDEPENDENTLY for each key, so agreement is a comparison, not a restatement:
      * name   — the deterministic `jack-<tag>-linux-x64.tar.gz` vs the tarball `release.sh` wrote;
      * digest — the tag's own `.sha256` sidecar vs the digest recomputed from the tarball bytes;
      * source — `$CI_COMMIT_SHA` vs the commit the tag ref resolves to.
    Raises CalledProcessError when the tag ref is not in the checkout; the caller words that.
    """
    tarball = _dist_scan(root)[0][-1]
    sidecar = root / "dist" / (tarball.name + ".sha256")
    observed = {
        "artifact": tarball.name,
        "artifact_sha256": sidecar.read_text().split()[0],
        "artifact_source_sha": commit,
    }
    expected = {
        "artifact": f"jack-{tag}-{TAG_ARTIFACT_SLUG}.tar.gz",
        "artifact_sha256": _sha256_file(tarball),
        "artifact_source_sha": _sh(root, "rev-parse", f"{tag}^{{commit}}"),
    }
    return observed, expected


def check_tag(
    root: pathlib.Path, state: str, tag: str, commit: str, committed: str
) -> tuple[int, str, str | None]:
    """The TAG `--check`: the committed file answers for the GIT axis, the pipeline for the ARTIFACT.

    Neither half is optional. The git pair is the one part of the committed evidence a tag CAN
    honestly satisfy, so it is compared exactly as `m8-evidence-drift` does. The artifact trio
    cannot be satisfied by any commit (the SHA-1 fixed point, #431: the file committed IN T must
    contain T), so it is compared to the pipeline's own artifact instead — FIVE keys, none
    dropped. (`render()` silently skips a key absent from `fields`, which is the vacuity class;
    this function builds the compared set explicitly and the self-test asserts its size.)
    """
    n_git = len(GIT_AXES)
    values = _committed_values(committed)
    derived = derive(root, commit, include_artifact=False)
    git_diffs = [
        (k, values.get(k, ""), derived.get(k, ""))
        for k in GIT_AXES
        if values.get(k, "") != derived.get(k, "")
    ]
    if state != "complete":
        # The git pair WAS still compared. A tag ALWAYS builds (.release-inputs matches every
        # tag), so zero artifact keys is a broken build, not a skip — `report` owns that cell.
        code, line = report("artifact", "tag", state, n_git, 0, "DRIFT" if git_diffs else "OK")
        return code, line, (remedy("DRIFT", _diff_lines(git_diffs)) if git_diffs else None)
    try:
        observed, expected = tag_artifact_claims(root, tag, commit)
    except subprocess.CalledProcessError:
        return 1, (
            f"ERROR — {n_git} key(s) compared (git: {n_git}, artifact: 0); artifact present: the "
            f"tag ref {tag!r} does not resolve in this checkout, so artifact_source_sha cannot be "
            "checked against the tagged commit"
        ), None
    n_art = len(ART_AXES)
    art_diffs = [(k, expected[k], observed[k]) for k in ART_AXES if expected[k] != observed[k]]
    if git_diffs or art_diffs:
        verdict = "DRIFT" if git_diffs else "MISMATCH"
        code, line = report("artifact", "tag", state, n_git, n_art, verdict)
        parts = []
        if git_diffs:
            parts.append(remedy("DRIFT", _diff_lines(git_diffs)))
        if art_diffs:
            parts.append(
                "MISMATCH (#431): the tag's OWN release artifact does not match the claim this tag\n"
                "must carry (deterministic name, its sidecar digest, and the tagged commit). The tag\n"
                "artifact is a PIPELINE PRODUCT: no committed evidence can be edited to clear this —\n"
                "fix: rebuild the tag's artifact correctly and re-cut the tag.\n"
                + _diff_lines(art_diffs)
            )
        return code, line, "\n".join(parts)
    code, line = report("artifact", "tag", state, n_git, n_art, "OK")
    return code, line, None


def report(
    scope: str, kind: str, state: str, n_git: int, n_art: int, verdict: str = "OK"
) -> tuple[int, str]:
    """`(exit_code, line)` for a `--check` run: the ONE place the wording and code are decided.

    Every line names BOTH quantities — how many keys were compared, split by axis, and whether an
    artifact was present — because the defect this replaces was a line asserting one while measuring
    the other. The status word is the VERDICT, never a default: a line that said "OK — 5 key(s)
    compared" over a live DRIFT named a comparison that had just failed. `check` owns the order;
    this function only words the outcome it is handed. The three inputs that shape a ZERO-key run are
    `scope` (`--only`), `kind` (`pipeline_kind()`), and `state` (`_dist_scan`); none alone suffices:
      * `scope` alone cannot: `--only artifact` on a shipping pipeline compares zero keys for two
        opposite reasons — no build ran (N/A) vs a partial build (BROKEN).
      * `shipping` alone cannot: a non-shipping pipeline derives zero artifact keys BY DESIGN.
      * the compared count alone cannot: 0 keys is healthy in three cells and a defect in two.
    """
    counts = (
        f"{n_git + n_art} key(s) compared (git: {n_git}, artifact: {n_art}); "
        f"{_artifact_desc(state)}"
    )
    if scope == "git":
        # The artifact axis is out of scope BY FLAG, not absent. Never "no artifact this pipeline":
        # on job 70572 (main push, build 70561 green) the artifact existed and that line denied it.
        return (0 if verdict == "OK" else 1), (
            f"{verdict} — {counts}; artifact axis out of scope (--only git)"
        )
    if verdict != "OK":
        # The comparison itself answered. The skip prose below explains a run that compared ZERO keys,
        # so printing it over a verdict that found a disagreeing key would deny the measurement.
        return 1, f"{verdict} — {counts}"
    if n_art:
        return 0, f"OK — {counts}"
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
        # No cause is asserted here, on purpose. `_dist_scan` sees an empty `dist/` and nothing else:
        # this job reads no diff, no build status, and no artifact record, so it cannot distinguish
        # "the diff missed .release-inputs" (no build created) from "the build ran and delivered
        # nothing". Naming the first as THE cause would be this gate's own defect class — a line
        # asserting a measurement it did not take.
        return 0, (
            f"N/A — {counts}: dist/ holds no tarball for this pipeline, so the artifact axis had "
            "nothing to compare; the artifact lines stay as committed"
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


def check(
    scope: str, kind: str, state: str, committed: str, fields: dict[str, str]
) -> tuple[int, str, str | None]:
    """ONE `--check` decision: compare EVERY axis in `fields`, THEN describe the run.

    The order is the whole point. `classify` sees exactly the axes that are IN `fields`, so a run with
    zero artifact keys still holds a real comparison of the git axes — and `--only both` (the default)
    is precisely that run on a commit that did not build. Describing the run first and returning on
    "zero artifact keys" answered "N/A — 0 keys" rc 0 over a git drift nobody had looked for, making
    the default scope WEAKER than the union of the two CI jobs. `self_test` asserts this order.

    Returns `(exit_code, line, remedy_or_None)`; the remedy is non-None only for DRIFT/STALE.
    """
    n_git = sum(1 for k in fields if k in GIT_AXES)
    n_art = len(fields) - n_git
    verdict, detail = classify(committed, fields)
    code, line = report(scope, kind, state, n_git, n_art, verdict)
    return code, line, (remedy(verdict, detail) if verdict != "OK" else None)


def _job_block(src: str, name: str) -> str | None:
    m = re.search(rf"^{re.escape(name)}:\n(.*?)(?=^\S)", src, re.M | re.S)
    return m.group(1) if m else None


def ci_wiring_ok() -> bool:
    """Gate the gate's own wiring (#198 ruling): ONE job per KIND of wrong.

    * `m8-evidence-drift` runs `--only git` and BLOCKS everywhere (no `allow_failure: true`).
    * `m8-evidence-staleness` runs `--only artifact` and BLOCKS on a tag: its job-level
      `allow_failure: false` plus a PLAIN `$CI_COMMIT_TAG` arm (the same item `build` and `publish`
      carry, so ci-needs-coherence can prove the `publish needs` edge), with `allow_failure: true`
      on the off-tag `changes` arm so main still REPORTS its expected stale (#197). It must be
      `interruptible: false`: `publish` now needs it, and a canceled gate SKIPS its dependent, so
      an interruptible gate could silently un-gate a tag.
    * `publish` needs that staleness job, so a tag that fails the artifact gate uploads nothing.
    A job whose own wiring cannot be checked is reviewed on a promise (#194)."""
    src = (pathlib.Path(__file__).resolve().parent.parent / ".gitlab-ci.yml").read_text()
    fals = _job_block(src, FALSIFICATION_JOB)
    stale = _job_block(src, STALENESS_JOB)
    pub = _job_block(src, PUBLISH_JOB)
    if fals is None or stale is None or pub is None:
        return False
    fals_blocking = "--only git" in fals and "allow_failure: true" not in fals
    job_level = re.search(r"^  allow_failure:\s*(\S+)", stale, re.M)
    tag_arm_plain = bool(
        re.search(r"^    - if:\s*['\"]\$CI_COMMIT_TAG['\"]\s*$", stale, re.M)
    )
    off_tag_reports = bool(re.search(r"^      allow_failure:\s*true\b", stale, re.M))
    stale_ok = (
        "--only artifact" in stale
        and job_level is not None
        and job_level.group(1) == "false"
        and tag_arm_plain
        and off_tag_reports
        and "interruptible: false" in stale
    )
    publish_gated = bool(
        re.search(rf"needs:\s*\[[^\]]*\b{re.escape(STALENESS_JOB)}\b", pub)
    )
    return fals_blocking and stale_ok and publish_gated


def self_test() -> int:
    """Negative control (#198): a hand-edited generated field MUST be caught; a clean file must not."""
    fails = 0
    good = (
        f"{HEADER}"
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
        f"{HEADER}"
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
    # The notice (#198 ruling): the standing main red is BY DESIGN, and the remedy must SAY so —
    # what clears it (an A5 run against THIS artifact) and that on a TAG the same job blocks. A
    # later edit must not silently drop the explanation and leave an unreadable red behind.
    stale_msg = remedy("STALE", "x")
    if (
        ("BY DESIGN" in stale_msg or "EXPECTED" in stale_msg)
        and "allow_failure: false" in stale_msg
        and "TAG" in stale_msg
        and "A5 gate against THIS artifact" in stale_msg
    ):
        ok("the STALE remedy names the design intent: main red is EXPECTED/BY DESIGN, TAG blocks")
    else:
        bad("the STALE remedy must state the red is BY DESIGN on main and BLOCKING on a tag")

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
            # The live shape of the MR row (job 71046 on p5650): same throwaway sentence as the cell
            # above, but with the 'artifact absent' descriptor because there is no build to download.
            # The branch was pinned with 'complete' and the descriptor elsewhere; this pins the
            # composition CI actually prints, so a wording drift on the absent MR row cannot pass.
            "MR pipeline with an empty dist/: throwaway sentence with the absent descriptor",
            ("artifact", "mr", "absent", 0, 0), 0,
            ("N/A — 0 key(s) compared (git: 0, artifact: 0); artifact absent",
             "a branch/MR tarball is a throwaway"),
            "ERROR",
        ),
        (
            "zero artifact keys on a default-branch push: dist/ is empty, cause NOT asserted",
            ("artifact", "default", "absent", 0, 0), 0,
            ("N/A — 0 key(s) compared", "dist/ holds no tarball for this pipeline"),
            "no build ran",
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
        # The three cells the wording could reach but nothing asserted (!587 review). Each is a ZERO-key
        # cell whose answer differs from its neighbours only by `kind`/`state` — the axis the old
        # "no artifact this pipeline" line collapsed.
        (
            "a TAG with a PARTIAL build: still BROKEN, and named for the tag",
            ("artifact", "tag", "partial", 0, 0), 1,
            ("ERROR — 0 key(s) compared", "artifact INCOMPLETE", "a broken build, not a skip"),
            "N/A",
        ),
        (
            "--only artifact, branch with a dist/ present: the throwaway is never compared",
            ("artifact", "branch", "complete", 0, 0), 0,
            ("N/A — 0 key(s) compared", "artifact present", "never compared"),
            "OK —",
        ),
        (
            "--only artifact, MR with a PARTIAL dist/: a throwaway, not a main-stage break",
            ("artifact", "mr", "partial", 0, 0), 0,
            ("N/A — 0 key(s) compared", "a branch/MR tarball is a throwaway"),
            "ERROR",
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

    # ORDER (!587 review): every axis IN `fields` is compared BEFORE the run is described. A zero-artifact
    # `--only both` run (the argparse default — a bare `--check` on a commit with no build) must report the
    # DRIFT and exit 1; the cell an answer-first short-circuit turned into "N/A — 0 keys" rc 0.
    git_only = {"gate_sha": "aaaa", "gate_runner_sha": "bbbb"}
    drifted_git = good.replace("gate_sha: aaaa", "gate_sha: zzzz")
    code_o, line_o, rem_o = check("both", "default", "absent", drifted_git, git_only)
    if code_o != 1:
        bad(f"check --only both, 0 artifact keys, git drift: exit {code_o}, want 1 — {line_o!r}")
    elif not line_o.startswith("DRIFT — 2 key(s) compared (git: 2, artifact: 0)"):
        bad(f"check --only both, 0 artifact keys: the line must name DRIFT + counts — {line_o!r}")
    elif rem_o is None or "--write" not in rem_o:
        bad("check --only both, git drift: the DRIFT remedy (--write) must be emitted")
    else:
        ok("default --only both, 0 artifact keys: a git DRIFT exits 1 with --write, never N/A")

    want_g = (
        "DRIFT — 2 key(s) compared (git: 2, artifact: 0); artifact present; "
        "artifact axis out of scope (--only git)"
    )
    code_g, line_g, _ = check("git", "default", "complete", drifted_git, git_only)
    if code_g == 1 and line_g == want_g:
        ok("--only git: a DRIFT still names the artifact axis it did NOT compare (70572 wording)")
    else:
        bad(f"check --only git, git drift: want {want_g!r}, got {line_g!r} (exit {code_g})")

    # The staleness job's live shape: the trio disagrees, the git axes agree -> STALE, and the line says
    # so instead of "OK — 3 key(s) compared" (the old non-OK branch's status word).
    art_only = {
        "artifact": "jack-v0.2.0-gBBBB-linux-x64.tar.gz", "artifact_sha256": "22",
        "artifact_source_sha": "BBBB",
    }
    code_s, line_s, rem_s = check("artifact", "default", "complete", trio_stale, art_only)
    if code_s == 1 and line_s.startswith("STALE — 3 key(s) compared") and rem_s and "--write" not in rem_s:
        ok("--only artifact: a STALE names its verdict (never 'OK —') and the remedy bans --write")
    else:
        bad(f"check --only artifact, stale trio: exit {code_s}, line {line_s!r}, remedy {rem_s!r}")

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

    # #431 — the TAG path. `pipeline_kind()` is driven from the CI env (the same function `main`
    # calls), not a stub, and `check_tag` is the real dispatch target for a tag. The committed
    # artifact trio can never match (SHA-1 fixed point), so on a tag the ARTIFACT axis is named by
    # the pipeline's own release product. Each of the five compared keys must be REAL: green on a
    # matching artifact, RED naming the key on a planted mismatch, and the counts must say FIVE.
    try:
        td = pathlib.Path(tempfile.mkdtemp())
        (td / "ops").mkdir()
        (td / "ops" / "m8_clean_container_gate.py").write_text('DEFAULT_IMAGE = "d"\n')
        (td / "install.sh").write_text("x\n")
        (td / "dist").mkdir()
        art = td / "dist" / "jack-v9.9.9-linux-x64.tar.gz"
        art.write_bytes(b"a tag's own release artifact\n")
        digest = _sha256_file(art)
        sidecar = td / "dist" / (art.name + ".sha256")
        sidecar.write_text(f"{digest}  {art.name}\n")

        def tg(*a):
            return subprocess.run(
                ["git", "-C", str(td), *a], capture_output=True, text=True, check=True
            ).stdout.strip()

        tg("init", "-q")
        tg("config", "user.email", "t@t")
        tg("config", "user.name", "t")
        tg("add", "-A")
        tg("commit", "-qm", "tagged tree")
        tag_commit = tg("rev-parse", "HEAD")
        tg("tag", "v9.9.9")
        tg("tag", "v9.9.8")  # same commit, different tag NAME -> only the name can disagree
        gvals = derive(td, tag_commit, include_artifact=False)
        good_tag = (
            f"{HEADER}"
            f"gate_sha: {gvals['gate_sha']}\n"
            f"artifact: {art.name}\n"
            f"artifact_sha256: {digest}\n"
            f"artifact_source_sha: {tag_commit}\n"
            "container_image: debian@sha256:22\n"
            f"gate_runner_sha: {gvals['gate_runner_sha']}\n"
            "nonce: M8-keepme\n"
        )
        saved_tag = dict(os.environ)
        try:
            for k in ("CI_COMMIT_TAG", "CI_COMMIT_BRANCH", "CI_DEFAULT_BRANCH", "CI", "CI_PIPELINE_SOURCE"):
                os.environ.pop(k, None)
            os.environ.update(CI="true", CI_COMMIT_TAG="v9.9.9", CI_COMMIT_SHA=tag_commit)
            if pipeline_kind() == "tag":
                ok("simulated tag: pipeline_kind() -> tag from the CI env, not a stub")
            else:
                bad(f"simulated tag: pipeline_kind() -> {pipeline_kind()!r}, want 'tag'")

            want_counts = "5 key(s) compared (git: 2, artifact: 3)"
            code_t, line_t, _ = check_tag(td, "complete", "v9.9.9", tag_commit, good_tag)
            if code_t == 0 and line_t.startswith("OK —") and want_counts in line_t:
                ok(f"simulated tag, matching artifact: GREEN — {line_t}")
            else:
                bad(f"simulated tag, matching artifact: exit {code_t}, line {line_t!r}")

            # Planted ARTIFACT mismatch: the pipeline's sidecar lies about its own bytes.
            sidecar.write_text("0" * 64 + f"  {art.name}\n")
            code_a, line_a, rem_a = check_tag(td, "complete", "v9.9.9", tag_commit, good_tag)
            if (
                code_a == 1 and line_a.startswith("MISMATCH —") and want_counts in line_a
                and rem_a and "artifact_sha256" in rem_a
            ):
                ok(f"simulated tag, planted artifact_sha256 mismatch: RED — {line_a}")
            else:
                bad(f"planted artifact_sha256 mismatch: exit {code_a}, line {line_a!r}, rem {rem_a!r}")
            sidecar.write_text(f"{digest}  {art.name}\n")

            # Planted NAME mismatch: a tag whose deterministic name is not the artifact's name.
            code_n, line_n, rem_n = check_tag(td, "complete", "v9.9.8", tag_commit, good_tag)
            if (
                code_n == 1 and line_n.startswith("MISMATCH —") and want_counts in line_n
                and rem_n and "artifact:" in rem_n and "jack-v9.9.8-linux-x64" in rem_n
            ):
                ok(f"simulated tag, planted artifact-name mismatch: RED — {line_n}")
            else:
                bad(f"planted artifact-name mismatch: exit {code_n}, line {line_n!r}, rem {rem_n!r}")

            # Planted GIT mismatch: the one axis a tag CAN satisfy is still compared, and a false
            # git claim keeps the same five-key set (the artifact keys are not dropped).
            drifted = good_tag.replace(f"gate_sha: {gvals['gate_sha']}", "gate_sha: " + "f" * 40)
            code_g2, line_g2, rem_g2 = check_tag(td, "complete", "v9.9.9", tag_commit, drifted)
            if (
                code_g2 == 1 and line_g2.startswith("DRIFT —") and want_counts in line_g2
                and rem_g2 and "--write" in rem_g2
            ):
                ok(f"simulated tag, planted git-axis drift: RED — {line_g2}")
            else:
                bad(f"planted git-axis drift on a tag: exit {code_g2}, line {line_g2!r}")

            # Planted `artifact_source_sha` mismatch: `$CI_COMMIT_SHA` must be the commit the tag ref
            # resolves to. A different observed source REDs and the remedy must NAME this key — the
            # key-set assertion below proves only that three keys are compared, never that the
            # comparison found a disagreement (the same vacuity class the gate exists to catch).
            code_src, line_src, rem_src = check_tag(
                td, "complete", "v9.9.9", "f" * 40, good_tag
            )
            if (
                code_src == 1 and line_src.startswith("MISMATCH —") and want_counts in line_src
                and rem_src and "artifact_source_sha: expected" in rem_src
            ):
                ok(f"simulated tag, planted artifact_source_sha mismatch: RED — {line_src}")
            else:
                bad(
                    f"planted artifact_source_sha mismatch: exit {code_src}, "
                    f"line {line_src!r}, rem {rem_src!r}"
                )

            # Planted `gate_runner_sha` mismatch: the second GIT axis. `gate_sha` still agrees, so
            # this proves the runner key is compared on its OWN — a length/count assertion would
            # pass with the key silently dropped, and the remedy must name it.
            drifted_runner = good_tag.replace(
                f"gate_runner_sha: {gvals['gate_runner_sha']}",
                "gate_runner_sha: " + "e" * 40,
            )
            code_r, line_r, rem_r = check_tag(
                td, "complete", "v9.9.9", tag_commit, drifted_runner
            )
            if (
                code_r == 1 and line_r.startswith("DRIFT —") and want_counts in line_r
                and rem_r and "gate_runner_sha: expected" in rem_r
            ):
                ok(f"simulated tag, planted gate_runner_sha mismatch: RED — {line_r}")
            else:
                bad(
                    f"planted gate_runner_sha mismatch: exit {code_r}, "
                    f"line {line_r!r}, rem {rem_r!r}"
                )

            # The key SET is the contract: three artifact keys + two git keys, never fewer.
            if len(ART_AXES) == 3 and len(GIT_AXES) == 2:
                ok("tag path compares 2 git + 3 artifact keys (none dropped)")
            else:
                bad(f"tag key set changed: git={GIT_AXES}, artifact={ART_AXES}")

            # #431 — MAIN()'S TAG DISPATCH, not only its destination. Every arm above calls
            # `check_tag()` directly, so the branch in `main()` that SELECTS it (`kind == "tag" and
            # --only artifact|both`) had no test, and the first real tag would be its first
            # execution. Drive the real `main()` against this same tree twice, swapping only the
            # simulated CI environment: a tag MUST take the tag path (five keys), a branch MUST NOT
            # (the staleness job derives zero artifact keys there). No tag is created outside this
            # throwaway repo.
            evpath = td / EVIDENCE
            evpath.parent.mkdir(parents=True, exist_ok=True)
            evpath.write_text(good_tag)
            saved_argv = sys.argv
            saved_file = globals().get("__file__")
            try:
                # `main()` derives `root` from `__file__`; point it at this throwaway tree.
                globals()["__file__"] = str(td / "ops" / "m8-evidence-generate.py")

                def drive(env_extra: dict[str, str]) -> tuple[int, str]:
                    for k in (
                        "CI_COMMIT_TAG", "CI_COMMIT_BRANCH", "CI_DEFAULT_BRANCH",
                        "CI", "CI_PIPELINE_SOURCE",
                    ):
                        os.environ.pop(k, None)
                    os.environ.update(CI="true", CI_COMMIT_SHA=tag_commit, **env_extra)
                    sys.argv = ["m8-evidence-generate.py", "--check", "--only", "artifact"]
                    out, err = io.StringIO(), io.StringIO()
                    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                        rc = main()
                    return rc, out.getvalue() + err.getvalue()

                rc_tag, out_tag = drive({"CI_COMMIT_TAG": "v9.9.9"})
                if rc_tag == 0 and want_counts in out_tag:
                    ok("main() dispatch: a simulated tag takes the TAG path (5 keys compared)")
                else:
                    bad(
                        f"main() dispatch: simulated tag did not reach the tag path — "
                        f"exit {rc_tag}, out {out_tag!r}"
                    )

                rc_br, out_br = drive({"CI_COMMIT_BRANCH": "feat", "CI_DEFAULT_BRANCH": "main"})
                if want_counts not in out_br and "N/A — 0 key(s) compared" in out_br:
                    ok("main() dispatch: a branch does NOT take the tag path")
                else:
                    bad(
                        f"main() off-tag: a branch took the tag path or wrong line — "
                        f"exit {rc_br}, out {out_br!r}"
                    )
            finally:
                sys.argv = saved_argv
                if saved_file is None:
                    globals().pop("__file__", None)
                else:
                    globals()["__file__"] = saved_file
        finally:
            os.environ.clear()
            os.environ.update(saved_tag)
    except Exception as exc:  # noqa: BLE001 — a self-test infrastructure failure is a FAIL
        bad(f"tag-path proof errored: {exc}")

    if fails:
        print(f"SELF-TEST FAIL: {fails} case(s)", file=sys.stderr)
        return 1
    print(
        "SELF-TEST PASS: hand-edit RED; nonce AND container_image preserved; "
        "no-artifact satisfiable; gate_sha stable; tag compares 2 git + 3 artifact keys."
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
    # #431: on a TAG the committed artifact trio is unsatisfiable BY CONSTRUCTION — the file
    # committed IN T must contain T (a SHA-1 fixed point), and `release.sh`'s `tar -czf` is not
    # byte-reproducible so the digest cannot be pre-committed either. Switch the ARTIFACT axis's
    # truth source to the pipeline's own release product, while the GIT pair stays compared against
    # the committed file. `--only git` (the drift job's scope) is untouched.
    if kind == "tag" and args.only in ("artifact", "both"):
        code, line, rem = check_tag(
            root, state, os.environ.get("CI_COMMIT_TAG", ""), commit, committed
        )
        print(f"{EVIDENCE}: {line}", file=sys.stderr if code else sys.stdout)
        if rem:
            print(rem, file=sys.stderr)
        return code
    # `check` compares EVERY in-scope axis before it describes the run, so a zero-artifact `--only
    # both` run cannot answer "N/A" over a git drift. WHICH job runs this decides what a failure
    # means (#198 ruling): the FALSIFICATION job (`--only git`) BLOCKS everywhere; the STALENESS job
    # (`--only artifact`) is `allow_failure` off-tag and blocking on a tag.
    code, line, rem = check(args.only, kind, state, committed, fields)
    print(f"{EVIDENCE}: {line}", file=sys.stderr if code else sys.stdout)
    if rem:
        print(rem, file=sys.stderr)
    return code


if __name__ == "__main__":
    sys.exit(main())
