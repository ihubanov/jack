#!/usr/bin/env python3
"""Gate: every GitLab CI job has a GitHub Actions twin, and nothing is left behind.

Relates to #709. The internal repo moves off GitLab CI onto GitHub Actions. A port that
is trusted is a port that silently loses jobs: a `.gitlab-ci.yml` job nobody re-created in
`.github/workflows/internal.yml` does not fail anything, it just stops existing. This
checker makes the omission red.

WHAT IT ASSERTS (both directions, so neither side can be quietly thinned):

  * every real GitLab job has a row in the mapping file, and
  * the Actions job that row names really exists in the workflow, and
  * no Actions job is an ORPHAN — present in the workflow but not named by any row.

It also rejects a mapping row naming a GitLab job that no longer exists, so a deleted job
cannot leave a stale row behind that keeps the gate green.

A row whose Actions target is not in the workflow YET is still a missing twin, not a phantom:
the checker and the workflow land in either order, so the verdict names the job as twinless and
the note lists what is pending.

REAL GITLAB JOBS. Parsed from `.gitlab-ci.yml` with PyYAML, with `include: local:`
resolved recursively (`ci/openai-obs.yml` carries one job). A job is a top-level key whose
value is a MAPPING, excluding the reserved keywords (`stages`, `variables`, `include`,
`workflow`, `default`, `spec`, `image`, ...) and the `.`-prefixed reusable anchors.

JOB ID CONVENTION. The Actions job id is the GitLab job name VERBATIM, so the mapping file
is a pure twin list. `-` means "explicitly not ported" and is allowed, but it must carry a
reason: as a trailing comment on the row.

FAILING LOUDLY. On a mismatch it names every offending job, prints the counts, and exits 1
(there is deliberately no `--allow-pending`: a twinless job is never silenced). Exit 0 only
when the port is complete. Exit 2 is reserved for a run that could not reach a verdict
(missing or unparseable file); under `--expect-fail` that is 1, since it is not a green.

MODES.
  (default / --check)  the gate.
  --self-test          in-memory fixtures: a missing twin, an orphan, a phantom target, a
                       stale row, a reasonless `-` and a pending target must each produce the
                       expected verdict, and a complete mapping must green. A checker that
                       cannot red is not a checker.
  --expect-fail JOB    green ONLY if the checker reds AND names JOB. Run it against a
                       deliberately broken copy to prove the gate is not vacuous.

USAGE.
  python3 ci/actions_parity.py --check
  python3 ci/actions_parity.py --expect-fail build
  python3 ci/actions_parity.py --self-test
  ... [--gitlab-file F] [--actions-file F] [--parity-file F]
"""

from __future__ import annotations

import argparse
import os
import sys
import tempfile
from typing import Any, Iterable

try:
    import yaml
except ImportError:  # pragma: no cover - the runner image always has it
    sys.stderr.write("actions_parity: PyYAML is required (pip install pyyaml)\n")
    raise SystemExit(2)

HERE = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.dirname(HERE)

DEFAULT_GITLAB = ".gitlab-ci.yml"
DEFAULT_ACTIONS = os.path.join(".github", "workflows", "internal.yml")
DEFAULT_PARITY = os.path.join("ci", "actions_parity.tsv")

# Reserved GitLab top-level keywords: anything here is configuration, never a job. A key that
# lands here while also being a mapping must not be mistaken for one.
RESERVED = {
    "stages",
    "variables",
    "include",
    "workflow",
    "default",
    "spec",
    "image",
    "services",
    "before_script",
    "after_script",
    "cache",
    "types",
    "pages",
}

# The one job deliberately NOT ported. Its row is still required, so its absence is a
# documented decision rather than an oversight.
NOT_PORTED_ALLOWED = {"windows-msvc-check"}

# Not GitLab jobs: Actions-side jobs that exist only because GitHub cannot express a GitLab
# feature. `changes` computes the per-job path flags (`on:` cannot carry a per-job `changes:`),
# and `actions-parity` runs this checker.
# `pi-model-tier` (#380 step 6) is the third: the model-level prompt-injection tier needs the
# private model gateway, which only the self-hosted Jetson runner reaches, so it is a
# dispatch + weekly-cron job in this workflow. It is NOT a merge gate in either pipeline and
# GitLab has no twin, so it gets no mapping row.
# They are exempt from the orphan rule but must never be given a mapping row.
SYNTHETIC = {"changes", "actions-parity", "pi-model-tier"}

TSV_SEP = "\t"


# --------------------------------------------------------------------------------------------
# collection
# --------------------------------------------------------------------------------------------


class ParityError(Exception):
    """A usage or parse problem: not a parity verdict, so exit 2."""


def _load_yaml(path: str) -> Any:
    try:
        with open(path, "r", encoding="utf-8") as fh:
            return yaml.safe_load(fh)
    except FileNotFoundError:
        raise ParityError(f"no such file: {path}")
    except yaml.YAMLError as exc:
        raise ParityError(f"{path} is not valid YAML: {exc}")


def _mapping(doc: Any, path: str) -> dict:
    if doc is None:
        raise ParityError(f"{path} is empty")
    if not isinstance(doc, dict):
        raise ParityError(f"{path} is not a mapping at the top level")
    return doc


def _job_ids(doc: dict) -> set[str]:
    """Top-level keys whose value is a mapping, minus keywords and `.`-anchors."""
    out = set()
    for key, value in doc.items():
        if not isinstance(key, str):
            continue
        if key in RESERVED or key.startswith("."):
            continue
        if isinstance(value, dict):
            out.add(key)
    return out


def collect_gitlab_jobs(doc: dict, base_dir: str | None = None, _seen: set[str] | None = None) -> set[str]:
    """GitLab job ids, `include: local:` resolved recursively.

    `base_dir` is needed only when an `include:` is present; the self-test passes documents
    with no includes so it can stay in memory.
    """
    jobs = _job_ids(doc)

    includes = doc.get("include")
    if includes is None:
        return jobs

    if base_dir is None:
        raise ParityError("document has include: but no base directory to resolve it against")

    seen = _seen if _seen is not None else set()
    entries = includes if isinstance(includes, list) else [includes]
    for entry in entries:
        local = None
        if isinstance(entry, str):
            local = entry
        elif isinstance(entry, dict):
            local = entry.get("local")
        if not local:
            # remote:/template:/project: includes cannot be read from disk; say so rather
            # than pretend the tree is fully covered.
            raise ParityError(f"unsupported (non-local) include entry: {entry!r}")

        target = os.path.normpath(os.path.join(base_dir, local))
        if target in seen:
            continue
        seen.add(target)
        jobs |= collect_gitlab_jobs(_mapping(_load_yaml(target), target), os.path.dirname(target), seen)

    return jobs


def collect_actions_jobs(path: str) -> set[str]:
    if not os.path.exists(path):
        raise ParityError(
            f"actions workflow not found: {path}\n"
            f"  lane A owns {DEFAULT_ACTIONS}; point at it with --actions-file, or wait for it to land"
        )
    doc = _mapping(_load_yaml(path), path)
    jobs = doc.get("jobs")
    if jobs is None:
        raise ParityError(f"{path} has no `jobs:` block")
    if not isinstance(jobs, dict):
        raise ParityError(f"{path}: `jobs:` is not a mapping")
    return {str(k) for k in jobs}


def read_parity(path: str) -> dict[str, tuple[str, str, bool]]:
    """gitlab_job -> (actions_job, trailing_reason, dead).

    Blank lines and `#` lines are skipped. A row is two tab-separated columns; an inline
    `#` comment after the target is the stated reason for a `-`.

    A THIRD column may be the literal `dead`: it means the GitLab job itself has been REMOVED
    (folded into another job, or into a combined-gates driver), while the Actions twin it names
    still exists. Such a row is a live twin for the orphan rule but must not be reported as a
    stale row, because the GitLab job really is gone on purpose. Without this the only way to
    clear a folded job out of `.gitlab-ci.yml` would be to delete its row, which would orphan
    the working Actions job instead.
    """
    if not os.path.exists(path):
        raise ParityError(f"parity mapping not found: {path}")

    rows: dict[str, tuple[str, str, bool]] = {}
    with open(path, "r", encoding="utf-8") as fh:
        for lineno, raw in enumerate(fh, 1):
            line = raw.rstrip("\n")
            stripped = line.strip()
            if not stripped or stripped.startswith("#"):
                continue
            target = ""
            reason = ""
            if "#" in line:
                target, _, reason = line.partition("#")
            else:
                target = line
            cols = target.rstrip().split(TSV_SEP)
            if len(cols) < 2:
                raise ParityError(f"{path}:{lineno}: expected `gitlab_job<TAB>actions_job`, got {line!r}")
            gitlab_job, actions_job = cols[0].strip(), cols[1].strip()
            dead = len(cols) > 2 and cols[2].strip() == "dead"
            if len(cols) > 2 and not dead:
                raise ParityError(f"{path}:{lineno}: third column must be `dead`, got {cols[2]!r}")
            if not gitlab_job or not actions_job:
                raise ParityError(f"{path}:{lineno}: empty column in {line!r}")
            if gitlab_job in rows:
                raise ParityError(f"{path}:{lineno}: duplicate row for {gitlab_job}")
            rows[gitlab_job] = (actions_job, reason.strip(), dead)
    return rows


# --------------------------------------------------------------------------------------------
# verdict
# --------------------------------------------------------------------------------------------


def verdict(
    gitlab_jobs: Iterable[str],
    actions_jobs: Iterable[str],
    rows: dict[str, tuple[str, str, bool]],
    deferred: Iterable[str] = (),
) -> list[str]:
    """Every reason the port is incomplete. An empty list means complete.

    A row whose target is not in the workflow yet is still a MISSING TWIN, not a phantom:
    that is the land-in-order case (this checker first, the workflow later) and the twin
    verdict is the honest one -- the job really is not there. `deferred` names those rows so
    the message says why and they are not counted as phantoms.

    A `dead` row is a GitLab job deliberately removed while its Actions twin still exists
    (see `read_parity`): it stays a live twin for the orphan rule and is exempt from the
    stale-row rule.
    """
    gitlab_jobs = set(gitlab_jobs)
    actions_jobs = set(actions_jobs)
    deferred = set(deferred)
    problems: list[str] = []

    def is_dead(job: str) -> bool:
        return rows[job][2]

    for job in sorted(gitlab_jobs - set(rows)):
        problems.append(f"GitLab job has no Actions twin: {job}")
    for job in sorted(deferred & gitlab_jobs & set(rows)):
        problems.append(
            f"GitLab job has no Actions twin: {job} (mapped to {rows[job][0]}, absent from the workflow)"
        )

    for job in sorted(set(rows) - gitlab_jobs):
        if is_dead(job):
            continue
        problems.append(f"mapping row names a GitLab job that does not exist: {job}")

    mapped_actions: set[str] = set()
    for job in sorted(rows):
        target, reason, dead = rows[job]
        if target == "-":
            if not reason:
                problems.append(f"`-` row carries no reason: {job}")
            if job in NOT_PORTED_ALLOWED:
                continue
        elif target not in actions_jobs and job not in deferred:
            problems.append(f"phantom Actions target: {job} -> {target} (no such job)")
        if target != "-":
            mapped_actions.add(target)

    for job in sorted(actions_jobs - mapped_actions - SYNTHETIC):
        problems.append(f"orphan Actions job (present but unmapped): {job}")

    return problems


def report(
    gitlab_jobs: set[str], actions_jobs: set[str], rows: dict[str, tuple[str, str, bool]]
) -> int:
    deferred = sorted(t for t, _, _ in rows.values() if t != "-" and t not in actions_jobs)
    problems = verdict(gitlab_jobs, actions_jobs, rows, deferred)
    if deferred:
        print(f"NOTE: {len(deferred)} mapped twin(s) not in this workflow (still to land): "
              + ", ".join(deferred))
    pairs = sum(1 for t, _, _ in rows.values() if t != "-")
    dead = sum(1 for _, _, d in rows.values() if d)

    print(f"gitlab jobs:  {len(gitlab_jobs)}")
    print(f"actions jobs: {len(actions_jobs)}")
    print(f"mapped pairs: {pairs}")
    print(f"not ported:   {len(rows) - pairs}")
    if dead:
        print(f"folded away:  {dead} GitLab job(s) removed, twin kept")

    if not problems:
        print("PARITY OK: every GitLab job has an Actions twin and no Actions job is an orphan")
        return 0

    print(f"\nPARITY FAILED: {len(problems)} problem(s)")
    for problem in problems:
        print(f"  - {problem}")
    return 1


# --------------------------------------------------------------------------------------------
# self-test
# --------------------------------------------------------------------------------------------

# Synthetic stand-ins: three GitLab jobs, a mapping naming all three, and a workflow with the
# same three. From that complete baseline each defect is injected on its own.
_BASE_GITLAB = {
    "stages": ["lint", "test"],
    "variables": {"A": "1"},
    "include": None,
    "workflow": {"rules": [{"if": "$CI"}]},
    "default": {"image": "x"},
    ".anchor": {"stage": "lint", "script": ["true"]},
    "lint-one": {"stage": "lint", "script": ["true"]},
    "test-two": {"stage": "test", "script": ["true"]},
    "build-three": {"stage": "test", "script": ["true"]},
}
_BASE_ACTIONS = {
    "on": {"pull_request": None},
    "jobs": {
        "lint-one": {"runs-on": ["self-hosted"]},
        "test-two": {"runs-on": ["self-hosted"]},
        "build-three": {"runs-on": ["self-hosted"]},
    },
}
_BASE_ROWS = {j: (j, "", False) for j in ("lint-one", "test-two", "build-three")}


def _probe_gitlab() -> set[str]:
    return collect_gitlab_jobs(_BASE_GITLAB)


def _probe_actions() -> set[str]:
    return {str(k) for k in _BASE_ACTIONS["jobs"]}


def self_test() -> int:
    failures: list[str] = []

    def expect(name: str, problems: list[str], needles: list[str], want_red: bool) -> None:
        red = bool(problems)
        if red != want_red:
            failures.append(f"{name}: expected {'red' if want_red else 'green'}, got {'red' if red else 'green'} {problems!r}")
            return
        for needle in needles:
            if not any(needle in p for p in problems):
                failures.append(f"{name}: red, but no problem names {needle!r} (got {problems!r})")
                return
        print(f"  ok  {name}: {'red' if red else 'green'}")

    expect("baseline complete mapping", verdict(_probe_gitlab(), _probe_actions(), dict(_BASE_ROWS)), [], False)

    expect(
        "missing twin reds",
        verdict(_probe_gitlab(), _probe_actions(), {k: v for k, v in _BASE_ROWS.items() if k != "build-three"}),
        ["build-three"],
        True,
    )

    orphan_actions = dict(_BASE_ACTIONS)
    orphan_actions["jobs"] = {**orphan_actions["jobs"], "stray-job": {}}
    expect(
        "orphan actions job reds",
        verdict(_probe_gitlab(), {str(k) for k in orphan_actions["jobs"]}, dict(_BASE_ROWS)),
        ["stray-job"],
        True,
    )

    ghost_rows = dict(_BASE_ROWS)
    ghost_gitlab = {*_probe_gitlab(), "fourth-job"}
    ghost_rows["fourth-job"] = ("ghost-target", "", False)
    expect(
        "phantom target reds",
        verdict(ghost_gitlab, _probe_actions(), ghost_rows),
        ["ghost-target"],
        True,
    )

    stale_rows = dict(_BASE_ROWS)
    stale_rows["deleted-job"] = ("deleted-job", "", False)
    expect(
        "stale row reds",
        verdict(_probe_gitlab(), _probe_actions(), stale_rows),
        ["deleted-job"],
        True,
    )

    # A `dead` row has the same "GitLab job is gone" shape, but the job went on purpose (folded
    # into another), so it must stay GREEN and still keep its twin mapped -- deleting the row
    # instead would orphan the working Actions job, which is why the third column exists at all.
    dead_rows = dict(_BASE_ROWS)
    dead_rows["folded-job"] = ("test-two", "", True)
    expect(
        "dead row is not reported stale",
        verdict(_probe_gitlab(), _probe_actions(), dead_rows),
        [],
        False,
    )

    # A row whose target is not in the workflow YET is a missing twin, not a phantom: that is
    # the land-in-order case (checker first, workflow later) and it must still red, worded as
    # a missing twin so the caller sees the job that is actually absent.
    deferred_rows = dict(_BASE_ROWS)
    deferred_rows["build-three"] = ("build-three-typo", "", False)
    expect(
        "deferred target reds as a missing twin",
        verdict(_probe_gitlab(), _probe_actions(), deferred_rows, ["build-three"]),
        ["no Actions twin: build-three"],
        True,
    )

    reasonless_rows = dict(_BASE_ROWS)
    reasonless_rows["build-three"] = ("-", "", False)
    expect(
        "reasonless `-` reds",
        verdict(_probe_gitlab(), _probe_actions(), reasonless_rows),
        ["build-three"],
        True,
    )

    exclusions = _job_ids(_BASE_GITLAB)
    for key in ("stages", "variables", "workflow", "default", ".anchor"):
        if key in exclusions:
            failures.append(f"reserved keyword / anchor collected as a job: {key}")

    # includes resolve recursively, and a local include is the only shape accepted.
    with tempfile.TemporaryDirectory() as tmp:
        inc = os.path.join(tmp, "inc.yml")
        with open(inc, "w", encoding="utf-8") as fh:
            fh.write("from-include:\n  script: ['true']\n")
        parent = {"include": [{"local": "inc.yml"}], "plain": {"script": ["true"]}}
        got = collect_gitlab_jobs(parent, tmp)
        if got != {"plain", "from-include"}:
            failures.append(f"include: local: not resolved, got {sorted(got)}")
        else:
            print("  ok  include: local: resolved")

    if failures:
        print(f"\nSELF-TEST FAILED: {len(failures)} case(s)")
        for failure in failures:
            print(f"  - {failure}")
        return 1
    print("\nSELF-TEST OK")
    return 0


# --------------------------------------------------------------------------------------------
# entry point
# --------------------------------------------------------------------------------------------


def run_check(gitlab_file: str, actions_file: str, parity_file: str) -> tuple[int, list[str]]:
    """(exit code, problems) -- the problems are handed back so --expect-fail judges the
    same list the report printed instead of re-deriving it."""
    gitlab_doc = _mapping(_load_yaml(gitlab_file), gitlab_file)
    gitlab_jobs = collect_gitlab_jobs(gitlab_doc, os.path.dirname(os.path.abspath(gitlab_file)) or ".")
    actions_jobs = collect_actions_jobs(actions_file)
    rows = read_parity(parity_file)
    deferred = sorted(t for t, _, _ in rows.values() if t != "-" and t not in actions_jobs)
    problems = verdict(gitlab_jobs, actions_jobs, rows, deferred)
    return report(gitlab_jobs, actions_jobs, rows), problems


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="GitLab CI to GitHub Actions job parity gate")
    parser.add_argument("--check", action="store_true", help="run the gate (default)")
    parser.add_argument("--self-test", action="store_true", help="prove the checker can red")
    parser.add_argument("--expect-fail", metavar="GITLAB_JOB", help="green only if the gate reds and names GITLAB_JOB")
    parser.add_argument("--gitlab-file", default=DEFAULT_GITLAB)
    parser.add_argument("--actions-file", default=DEFAULT_ACTIONS)
    parser.add_argument("--parity-file", default=DEFAULT_PARITY)
    args = parser.parse_args(argv)

    if args.self_test:
        return self_test()

    try:
        code, problems = run_check(args.gitlab_file, args.actions_file, args.parity_file)
    except ParityError as exc:
        sys.stderr.write(f"actions_parity: {exc}\n")
        return 1 if args.expect_fail else 2

    if not args.expect_fail:
        return code

    print()
    if code == 0:
        print(f"EXPECT-FAIL FAILED: gate stayed green, expected red naming {args.expect_fail}")
        return 1

    named = [line for line in problems if args.expect_fail in line]
    if not named:
        print(f"EXPECT-FAIL FAILED: gate red, but nothing names {args.expect_fail}")
        return 1
    print(f"EXPECT-FAIL OK: gate red and names {args.expect_fail}: {named[0]}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
