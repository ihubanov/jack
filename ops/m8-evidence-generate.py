#!/usr/bin/env python3
"""Regenerate / drift-check the six DERIVABLE fields of the M8 clean-container evidence (#198).

    ops/m8-evidence-generate.py --write        # regenerate the six fields in place
    ops/m8-evidence-generate.py --check        # fail if the committed six fields drift
    ops/m8-evidence-generate.py --self-test    # negative control: a hand-edit MUST be caught

WHY (#198, operator ruling 2026-10-14). `docs/gates/m8-clean-container-gate.evidence` is a GENERATED
file nobody was generating, and it went stale FOUR times in one day — hand-maintaining a mirror of a
moving target. Six of its seven values are derivable from the pipeline that built the artifact, so
they are generated and drift-checked here in that pipeline, reusing the pattern `ip-provenance-report`
already uses (generate, then `git diff --exit-code`). Only `nonce` and the A5 verdict stay a manual
re-run: a gate proving a real model turn happened must not be synthesisable from git metadata.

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

EVIDENCE = "docs/gates/m8-clean-container-gate.evidence"
# Axis 2: the gate runner whose newest commit is the `gate_runner_sha` value.
RUNNER_FILES = ["ops/m8_clean_container_gate.py", "ops/m8-clean-container-gate.sh"]
# The six fields this script owns. `nonce` (and any prose) are left EXACTLY as committed.
GENERATED = (
    "gate_sha",
    "artifact",
    "artifact_sha256",
    "artifact_source_sha",
    "container_image",
    "gate_runner_sha",
)
_KEY = re.compile(r"^([a-z0-9_]+):\s*(.*)$")


def _sh(root: pathlib.Path, *args: str) -> str:
    return subprocess.run(
        ["git", "-C", str(root), *args], capture_output=True, text=True, check=True
    ).stdout.strip()


def container_image(root: pathlib.Path) -> str:
    """The pinned container digest the gate binds by default (`DEFAULT_IMAGE` in the runner)."""
    src = (root / "ops/m8_clean_container_gate.py").read_text()
    m = re.search(r'^DEFAULT_IMAGE\s*=\s*"([^"]+)"', src, re.M)
    if not m:
        raise SystemExit("could not read DEFAULT_IMAGE from ops/m8_clean_container_gate.py")
    return m.group(1)


def derive(root: pathlib.Path, commit: str) -> dict[str, str]:
    """The six derivable values, from the artifact the pipeline BUILT and the git tree."""
    dist = root / "dist"
    tarballs = sorted(dist.glob("jack-*-linux-x64.tar.gz")) if dist.is_dir() else []
    if not tarballs:
        raise SystemExit(
            "no dist/jack-*-linux-x64.tar.gz — the `build` artifact is required (run in the "
            "pipeline that built it, after `build`)"
        )
    tarball = tarballs[-1]
    sha_file = dist / (tarball.name + ".sha256")
    if not sha_file.is_file():
        raise SystemExit(f"missing {sha_file} — cannot derive artifact_sha256")
    artifact_sha256 = sha_file.read_text().split()[0]
    runner_sha = _sh(root, "log", "-1", "--format=%H", "--", *RUNNER_FILES)
    return {
        # gate_sha must be a descendant of the newest change on BOTH axes; the pipeline's own commit
        # (the tip that built the artifact) is exactly that, and is an ancestor of the tree.
        "gate_sha": commit,
        "artifact": tarball.name,
        "artifact_sha256": artifact_sha256,
        "artifact_source_sha": commit,
        "container_image": container_image(root),
        "gate_runner_sha": runner_sha,
    }


def render(committed: str, fields: dict[str, str]) -> str:
    """Replace ONLY the six generated fields; comments, `nonce` and everything else are untouched."""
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
        "container_image": "debian@sha256:22",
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

    if fails:
        print(f"SELF-TEST FAIL: {fails} case(s)", file=sys.stderr)
        return 1
    print("SELF-TEST PASS: a hand-edited generated field goes RED; a clean file and a new nonce do not.")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description="Regenerate/drift-check the M8 evidence (#198)")
    g = ap.add_mutually_exclusive_group(required=True)
    g.add_argument("--write", action="store_true", help="regenerate the six fields in place")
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

    fields = derive(root, commit)
    committed = ev.read_text()
    if args.write:
        ev.write_text(render(committed, fields))
        print(f"regenerated {len(GENERATED)} fields in {EVIDENCE}")
        return 0
    d = drift(committed, fields)
    if d is None:
        print(f"{EVIDENCE}: OK — all six derivable fields agree with the built artifact")
        return 0
    print(f"ERROR: {EVIDENCE} drifted from the built artifact (#198):", file=sys.stderr)
    print(d, file=sys.stderr)
    print("  regenerate: ops/m8-evidence-generate.py --write, then commit the result", file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
