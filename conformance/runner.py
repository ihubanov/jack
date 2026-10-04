#!/usr/bin/env python3
"""Jack conformance runner — replays golden fixtures against the built `jack` binary.

See ``conformance/README.md`` for the fixture layout convention and
``conformance/meta.schema.json`` for the ``*.meta.json`` shape.

Contract
--------
* Every fixture carries a sidecar ``<name>.meta.json`` manifest.
* A **malformed** manifest is a hard failure (the suite cannot be trusted).
* An **active** case is executed and its stdout/stderr/exit code compared to the
  manifest's ``expect`` block; a mismatch is a hard failure, reported with a diff.
* A **pending** case (e.g. a reference capture Jack does not reproduce *yet*) is
  listed and counted, never silently skipped — so the suite cannot pass vacuously.

Exit status: 0 iff no manifest is malformed and every active case matched.
"""

from __future__ import annotations

import argparse
import difflib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

KINDS = {"cli", "http", "socket", "tool"}
STATUSES = {"active", "pending"}
SOURCES = {"reference", "jack-internal"}
COMPARES = {"exact", "contains", "regex", "nonempty", "json_subset"}
SHA_RE = re.compile(r"^[0-9a-f]{7,40}$")


def _rel(path: Path, root: Path) -> str:
    try:
        return str(path.relative_to(root))
    except ValueError:
        return str(path)


# --------------------------------------------------------------------------- meta


def load_meta(path: Path) -> dict:
    try:
        data = json.loads(path.read_text())
    except Exception as exc:  # noqa: BLE001 - reported as a failure, not a crash
        raise ValueError(f"invalid JSON: {exc}") from exc
    if not isinstance(data, dict):
        raise ValueError("meta must be a JSON object")
    return data


def validate_meta(meta: dict) -> list[str]:
    """Return a list of problems; empty means valid."""
    errs: list[str] = []

    def need(key: str) -> None:
        if key not in meta:
            errs.append(f"missing `{key}`")

    for key in ("name", "kind", "status", "captured_against_commit"):
        need(key)
    if meta.get("kind") not in KINDS:
        errs.append(f"`kind` must be one of {sorted(KINDS)}")
    if meta.get("status") not in STATUSES:
        errs.append(f"`status` must be one of {sorted(STATUSES)}")

    source = meta.get("source", "reference")
    if source not in SOURCES:
        errs.append(f"`source` must be one of {sorted(SOURCES)}")

    cac = meta.get("captured_against_commit")
    if not isinstance(cac, str) or not cac:
        errs.append("`captured_against_commit` must be a non-empty string")
    elif source == "reference" and not SHA_RE.match(cac):
        errs.append("`captured_against_commit` must be a hex commit sha when source=reference")

    if meta.get("status") == "active":
        if "runner" not in meta:
            errs.append("active case requires `runner`")
        if "expect" not in meta:
            errs.append("active case requires `expect`")
        runner = meta.get("runner", {})
        if meta.get("kind") == "cli":
            argv = runner.get("args")
            if not isinstance(argv, list) or not all(isinstance(a, str) for a in argv):
                errs.append("`runner.args` must be a list of strings for kind=cli")
        expect = meta.get("expect", {})
        ec = expect.get("exit_code")
        if "exit_code" in expect and not (ec is None or isinstance(ec, int)):
            errs.append("`expect.exit_code` must be an int or null")
        for stream in ("stdout", "stderr"):
            if stream in expect:
                match = expect[stream]
                if not isinstance(match, dict) or match.get("compare") not in COMPARES:
                    errs.append(f"`expect.{stream}.compare` must be one of {sorted(COMPARES)}")
                elif match.get("compare") in {"exact", "contains", "regex", "json_subset"} and not (
                    match.get("value") is not None or match.get("file")
                ):
                    errs.append(
                        f"`expect.{stream}` compare={match['compare']} needs `value` or `file`"
                    )
    else:  # pending
        if not meta.get("reason"):
            errs.append("pending case requires a `reason`")

    return errs


# ----------------------------------------------------------------------- compare


def _expected(match: dict, meta_path: Path) -> str:
    if match.get("file"):
        return (meta_path.parent / match["file"]).read_text()
    return match.get("value", "")


def _json_subset(expected: object, actual: object) -> bool:
    if isinstance(expected, dict):
        if not isinstance(actual, dict):
            return False
        return all(k in actual and _json_subset(v, actual[k]) for k, v in expected.items())
    if isinstance(expected, list):
        if not isinstance(actual, list):
            return False
        return all(any(_json_subset(e, a) for a in actual) for e in expected)
    return expected == actual


def check_stream(match: dict, actual: str, meta_path: Path) -> tuple[bool, str]:
    """Return (ok, detail). detail explains the mismatch when not ok."""
    compare = match["compare"]
    if compare == "nonempty":
        return (len(actual) > 0, "expected non-empty output")
    expected = _expected(match, meta_path)
    if compare == "exact":
        if actual == expected:
            return (True, "")
        diff = "\n".join(
            difflib.unified_diff(
                expected.splitlines(), actual.splitlines(), "expected", "actual", lineterm=""
            )
        )
        return (False, "exact mismatch:\n" + diff)
    if compare == "contains":
        return (expected in actual, f"expected to contain {expected!r}")
    if compare == "regex":
        return (re.search(expected, actual) is not None, f"expected match for /{expected}/")
    if compare == "json_subset":
        try:
            want = json.loads(expected)
            got = json.loads(actual)
        except Exception as exc:  # noqa: BLE001
            return (False, f"json parse error: {exc}")
        return (_json_subset(want, got), "expected JSON subset not found")
    return (False, f"unknown compare {compare!r}")


def evaluate_active(meta: dict, meta_path: Path, bin_path: str) -> tuple[bool, list[str]]:
    """Run one active case; return (ok, problems)."""
    runner = meta["runner"]
    argv = [bin_path, *runner.get("args", [])]
    env = dict(os.environ)
    for key, value in (runner.get("env") or {}).items():
        env[str(key)] = str(value)

    kwargs: dict = {"stdout": subprocess.PIPE, "stderr": subprocess.PIPE, "env": env}
    stdin = runner.get("stdin")
    if stdin is None:
        kwargs["stdin"] = subprocess.DEVNULL
    else:
        kwargs["input"] = stdin.encode()

    try:
        proc = subprocess.run(argv, **kwargs)
    except FileNotFoundError:
        return (False, [f"binary not found: {bin_path}"])

    out = proc.stdout.decode("utf-8", "replace")
    err = proc.stderr.decode("utf-8", "replace")

    problems: list[str] = []
    expect = meta["expect"]
    if expect.get("exit_code") is not None and proc.returncode != expect["exit_code"]:
        problems.append(f"exit_code: expected {expect['exit_code']}, got {proc.returncode}")
    for stream, text in (("stdout", out), ("stderr", err)):
        if stream in expect:
            ok, detail = check_stream(expect[stream], text, meta_path)
            if not ok:
                problems.append(f"{stream}: {detail}")
    return (not problems, problems)


# ------------------------------------------------------------------------- suite


def discover(fixtures_dir: Path) -> list[Path]:
    return sorted(fixtures_dir.rglob("*.meta.json"))


def suite(fixtures_dir: Path, bin_path: str | None, root: Path) -> tuple[bool, list[str]]:
    """Validate + run every case; return (ok, report lines)."""
    lines: list[str] = []
    failures: list[str] = []
    passed = pending = 0
    need_bin: list[tuple[dict, Path]] = []

    metas = discover(fixtures_dir)
    if not metas:
        return (False, [f"no fixture manifests (*.meta.json) found under {_rel(fixtures_dir, root)}"])

    for meta_path in metas:
        rel = _rel(meta_path, root)
        try:
            meta = load_meta(meta_path)
        except ValueError as exc:
            failures.append(f"{rel}: {exc}")
            continue
        errs = validate_meta(meta)
        if errs:
            failures.append(f"{rel}: " + "; ".join(errs))
            continue
        if meta["status"] == "active":
            need_bin.append((meta, meta_path))
        else:
            pending += 1
            lines.append(f"  PENDING  {meta['name']}  — {meta.get('reason', '')[:80]}")

    if need_bin and bin_path is None:
        failures.append(
            "active cases present but no `jack` binary available and none could be built "
            "(set JACK_BIN, or build the workspace)"
        )

    if bin_path is not None:
        for meta, meta_path in need_bin:
            ok, problems = evaluate_active(meta, meta_path, bin_path)
            if ok:
                passed += 1
                lines.append(f"  ok       {meta['name']}")
            else:
                failures.append(f"{_rel(meta_path, root)} [{meta['name']}]:\n    " + "\n    ".join(problems))

    lines.append(
        f"  — {passed} active passed, {pending} pending, {len(failures)} failing"
    )
    return (not failures, lines + [f"  FAIL  {f}" for f in failures])


# ------------------------------------------------------------------------- setup


def find_binary(explicit: str | None, repo_root: Path) -> str | None:
    if explicit:
        path = Path(explicit)
        if path.is_file():
            return str(path)
        raise SystemExit(f"FAIL: JACK_BIN={explicit} does not exist")
    for candidate in ("target/debug/jack", "target/release/jack"):
        path = repo_root / candidate
        if path.is_file():
            return str(path)
    cargo = shutil.which("cargo")
    if not cargo:
        return None
    print("== building `jack` (cargo build -q -p jack-cli) ==")
    if subprocess.run([cargo, "build", "-q", "-p", "jack-cli"], cwd=repo_root).returncode != 0:
        raise SystemExit("FAIL: `cargo build -p jack-cli` failed")
    built = repo_root / "target/debug/jack"
    return str(built) if built.is_file() else None


def self_test(root: Path) -> int:
    """Prove the runner detects BOTH a match and a mismatch (proves 'fails loudly')."""
    true_bin = shutil.which("true") or "/bin/true"
    with tempfile.TemporaryDirectory() as tmp:
        fdir = Path(tmp) / "fixtures" / "selftest"
        fdir.mkdir(parents=True)
        (fdir / "pass.meta.json").write_text(
            json.dumps(
                {
                    "name": "selftest-pass",
                    "kind": "cli",
                    "status": "active",
                    "source": "jack-internal",
                    "captured_against_commit": "n/a (self-test)",
                    "runner": {"args": []},
                    "expect": {"exit_code": 0},
                }
            )
        )
        (fdir / "fail.meta.json").write_text(
            json.dumps(
                {
                    "name": "selftest-fail",
                    "kind": "cli",
                    "status": "active",
                    "source": "jack-internal",
                    "captured_against_commit": "n/a (self-test)",
                    "runner": {"args": []},
                    "expect": {"exit_code": 7},
                }
            )
        )
        ok, _ = suite(Path(tmp) / "fixtures", true_bin, root)
    if ok:
        print("self-test FAILED: a deliberate mismatch was not detected")
        return 1
    # and the passing half must be recognised: run just the passing case
    with tempfile.TemporaryDirectory() as tmp:
        fdir = Path(tmp) / "fixtures" / "selftest"
        fdir.mkdir(parents=True)
        (fdir / "pass.meta.json").write_text(
            json.dumps(
                {
                    "name": "selftest-pass",
                    "kind": "cli",
                    "status": "active",
                    "source": "jack-internal",
                    "captured_against_commit": "n/a (self-test)",
                    "runner": {"args": []},
                    "expect": {"exit_code": 0},
                }
            )
        )
        ok, _ = suite(Path(tmp) / "fixtures", true_bin, root)
    if not ok:
        print("self-test FAILED: a matching case was reported as failing")
        return 1
    print("self-test OK: matches pass, mismatches are caught")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Jack conformance runner")
    parser.add_argument("--fixtures-dir", default=None, help="fixtures root (default: conformance/fixtures)")
    parser.add_argument("--jack-bin", default=os.environ.get("JACK_BIN"), help="path to the jack binary")
    parser.add_argument("--list", action="store_true", help="list discovered cases and exit")
    parser.add_argument("--self-test", action="store_true", help="verify the runner catches mismatch")
    args = parser.parse_args(argv)

    root = Path(__file__).resolve().parent  # conformance/
    repo_root = root.parent
    fixtures_dir = Path(args.fixtures_dir) if args.fixtures_dir else root / "fixtures"

    if args.self_test:
        return self_test(root)

    if args.list:
        for meta_path in discover(fixtures_dir):
            try:
                meta = load_meta(meta_path)
                print(f"{meta.get('status', '?'):>7}  {_rel(meta_path, root)}")
            except ValueError as exc:
                print(f"  ERROR  {_rel(meta_path, root)}: {exc}")
        return 0

    print("== conformance: replaying golden fixtures ==")
    try:
        bin_path = find_binary(args.jack_bin, repo_root) if discover(fixtures_dir) else None
    except SystemExit as exc:
        print(str(exc), file=sys.stderr)
        return 1

    ok, lines = suite(fixtures_dir, bin_path, root)
    for line in lines:
        print(line)
    if ok:
        print("== conformance: OK ==")
        return 0
    print("== conformance: FAILED ==", file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
