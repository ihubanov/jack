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
import gzip
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

KINDS = {"budget", "cli", "cli-cases", "dispatch", "http", "socket", "tool", "wire"}
STATUSES = {"active", "pending"}
SOURCES = {"reference", "jack-internal"}
COMPARES = {"exact", "contains", "regex", "nonempty", "json_subset"}
SHA_RE = re.compile(r"^[0-9a-f]{7,40}$")
# The reference oracle's identity has TWO accepted forms, recorded in `reference.lock`:
#   * legacy — a git commit sha in `captured_against_commit`. This was correct while the bundle's
#     `--version` still carried a `+g<sha>` stamp, and it stays valid so the fixtures captured in
#     that era keep grading unchanged (they are NOT migrated).
#   * bundle — the version string the bundle reports, in `captured_against_commit`, TOGETHER with
#     `captured_against_bundle_sha256`, the sha256 of the bundle FILE. The installed `2.1.327`
#     bundle exposes no git sha (`--version` prints `2.1.327 (Claude Code)`; no `+g<sha>` token
#     exists in it), so a commit sha is no longer observable from the oracle. Naming a sha that
#     cannot be observed is what forced a previous capture to write a claim it could not support.
#     Neither half alone identifies a build: a version string is many builds, and a bare digest
#     does not say what it digests.
BUNDLE_SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
# The bundle form's first half must actually BE a version string, not merely any non-hex text.
# Without this the digest could be presented with a placeholder in the version slot and still pass
# (the "half-pair" the supervisor asked to reject): `captured_against_commit: "n/a (bundle below)"`
# plus a valid digest is one half of the pair, wearing a label that claims to be the second half.
# The version is matched by its shape — a dotted numeric core, optionally followed by the suffix the
# oracle prints (`-local+g<sha>.<date>`) or a parenthetical label (` (Claude Code)`) — so a hex sha,
# a digest, a path or prose is not mistaken for it.
VERSION_RE = re.compile(r"^\d+\.\d+[0-9A-Za-z.+-]*(?:\s.*)?$")

# A `cli-cases` (multi-case) manifest points at a captured `cases` payload and activates
# individual cases. Each per-case entry may set `status` (active|pending),
# `expected_exit_code` (defaults to the captured case's `exit`), and `stdout_file`/`stderr_file`
# to resolve the captured `<see file>` indirection.
CASE_STATUSES = {"active", "pending"}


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
    bundle_sha = meta.get("captured_against_bundle_sha256")
    # Presence, not value: an explicit `null` (or `0`, or `""`) must be rejected just like a
    # malformed digest, and the schema types both of these as `string`. Keying off `is not None`
    # would silently accept `"captured_against_bundle_sha256": null`, and — more importantly —
    # would let `"captured_against_commit": null` through entirely, since `meta.get` returns None
    # for a key whose value is null just as it does for a missing key.
    bundle_declared = "captured_against_bundle_sha256" in meta
    bundle_well_formed = isinstance(bundle_sha, str) and bool(BUNDLE_SHA256_RE.match(bundle_sha))
    if bundle_declared and not bundle_well_formed:
        errs.append(
            "`captured_against_bundle_sha256` must be a 64-character lowercase hex sha256 of the "
            f"reference bundle file, got {bundle_sha!r}"
        )
    if "captured_against_commit" not in meta:
        pass  # `need()` above already reported the missing key; do not report it twice
    elif not isinstance(cac, str) or not cac:
        errs.append("`captured_against_commit` must be a non-empty string")
    elif source == "reference":
        # The identity gate. Satisfying EITHER accepted form is valid; satisfying NEITHER is a
        # rejection that names both, so the message states the fix and not only the fault. Note
        # the half-pair shape lands here too: a version string with no digest is `legacy=False`,
        # `bundle_form=False`, so it is rejected rather than read as a free-form identity.
        legacy = bool(SHA_RE.match(cac))
        # Both halves, and each half must be the thing it claims: a shaped version string AND a
        # well-formed digest. A digest beside a placeholder is still half a pair.
        bundle_form = bool(VERSION_RE.match(cac)) and (
            isinstance(bundle_sha, str) and bool(BUNDLE_SHA256_RE.match(bundle_sha))
        )
        if not (legacy or bundle_form):
            errs.append(
                "`source: reference` requires an oracle identity and this manifest satisfies "
                f"neither accepted form (`captured_against_commit` = {cac!r}, "
                f"`captured_against_bundle_sha256` = {bundle_sha!r}). Provide EITHER a legacy hex "
                "commit sha in `captured_against_commit` (7-40 hex chars, on its own), OR the "
                "bundle identity, which needs BOTH halves: `captured_against_commit` set to the "
                "reference's version string exactly as `--version` reports it, PLUS "
                "`captured_against_bundle_sha256` set to the 64-hex sha256 of the reference bundle "
                "file. The version alone does not identify a build and the digest alone does not "
                "say what it digests."
            )

    # `cli-cases` has its own shape (a payload + per-case activation), so it validates
    # separately and does not use the single-case `runner`/`expect` block.
    # `setup_root` may ride on either driver: it says WHERE the `setup` scratch tree is created.
    if "setup_root" in meta:
        sr = meta.get("setup_root")
        if not isinstance(sr, str) or not sr:
            errs.append("`setup_root` must be a non-empty string (a parent dir for the setup tree)")
        elif not meta.get("setup"):
            errs.append("`setup_root` requires a `setup` block (there is no scratch tree to house)")
        elif not Path(sr).is_dir():
            # A missing root would fall back into the host's temp dir and the assertion would fail
            # for a reason that names nothing about the fixture — the exact failure mode this key
            # exists to remove. Name it at validation time instead.
            errs.append(f"`setup_root` {sr!r} does not exist (create it, or pass an existing dir)")
    if meta.get("kind") == "cli-cases":
        return _validate_cli_cases(meta, errs)

    # `wire` drives its own invocation (it supplies argv and a stub gateway), so it validates
    # separately too; the assertion literal is a REQUIRED named parameter with no default —
    # a case whose literal is unfilled or still the placeholder fails at run time.
    if meta.get("kind") == "wire":
        wire = meta.get("wire")
        if not isinstance(wire, dict):
            errs.append("kind=wire requires a `wire` object")
        else:
            prompt = wire.get("prompt")
            if not isinstance(prompt, str) or not prompt.strip():
                errs.append("`wire.prompt` must be a non-empty string")
            rounds = wire.get("tool_rounds")
            if not isinstance(rounds, int) or rounds < 1:
                errs.append("`wire.tool_rounds` must be a positive int")
            for field in ("tool_name", "final_text"):
                if wire.get(field) is not None and not isinstance(wire.get(field), str):
                    errs.append(f"`wire.{field}` must be a string")
            if wire.get("tool_args") is not None and not isinstance(wire.get("tool_args"), dict):
                errs.append("`wire.tool_args` must be an object")
            for field in ("read_bytes", "timeout_s"):
                if wire.get(field) is not None and (
                    not isinstance(wire.get(field), int) or wire.get(field) < 1
                ):
                    errs.append(f"`wire.{field}` must be a positive int")
        if not isinstance(meta.get("expect"), dict):
            errs.append("kind=wire requires an `expect` object")
        if "runner" in meta:
            errs.append("kind=wire supplies its own argv; drop the `runner` block")
        return errs

    # `dispatch` drives its own `-p` turn against the stub and asserts the arm result, the
    # mid-stream window and the terminal report, so it validates separately as well.
    if meta.get("kind") == "dispatch":
        disp = meta.get("dispatch")
        if not isinstance(disp, dict):
            errs.append("kind=dispatch requires a `dispatch` object")
        else:
            prompt = disp.get("prompt")
            if not isinstance(prompt, str) or not prompt.strip():
                errs.append("`dispatch.prompt` must be a non-empty string")
            tool_input = disp.get("tool_input")
            if not isinstance(tool_input, dict):
                errs.append("`dispatch.tool_input` must be an object")
            elif not isinstance(tool_input.get("command"), str) or not tool_input["command"].strip():
                errs.append("`dispatch.tool_input.command` must be a non-empty string")
            for field in ("tool", "mid_stream_literal", "terminal_literal"):
                if disp.get(field) is not None and not isinstance(disp.get(field), str):
                    errs.append(f"`dispatch.{field}` must be a string")
            if disp.get("timeout_s") is not None and (
                not isinstance(disp.get("timeout_s"), int) or disp["timeout_s"] < 1
            ):
                errs.append("`dispatch.timeout_s` must be a positive int")
        if "runner" in meta:
            errs.append("kind=dispatch supplies its own argv; drop the `runner` block")
        return errs

    # `budget` drives its own `-p` turn against an always-empty stub and asserts the ending, so it
    # validates separately too.
    if meta.get("kind") == "budget":
        bud = meta.get("budget")
        if not isinstance(bud, dict):
            errs.append("kind=budget requires a `budget` object")
        else:
            prompt = bud.get("prompt")
            if not isinstance(prompt, str) or not prompt.strip():
                errs.append("`budget.prompt` must be a non-empty string")
            for field in ("reply_text",):
                if bud.get(field) is not None and not isinstance(bud.get(field), str):
                    errs.append(f"`budget.{field}` must be a string")
            for field in ("timeout_s", "max_calls"):
                if bud.get(field) is not None and (
                    not isinstance(bud.get(field), int) or bud[field] < 1
                ):
                    errs.append(f"`budget.{field}` must be a positive int")
        if "runner" in meta:
            errs.append("kind=budget supplies its own argv; drop the `runner` block")
        return errs

    # `budget` also supplies its own invocation (a stub that never produces content) and asserts
    # the terminal result record, so it validates separately.
    if meta.get("kind") == "budget":
        budget = meta.get("budget")
        if not isinstance(budget, dict):
            errs.append("kind=budget requires a `budget` object")
        else:
            prompt = budget.get("prompt")
            if prompt is not None and (not isinstance(prompt, str) or not prompt.strip()):
                errs.append("`budget.prompt` must be a non-empty string")
            if budget.get("timeout_s") is not None and (
                not isinstance(budget.get("timeout_s"), int) or budget["timeout_s"] < 1
            ):
                errs.append("`budget.timeout_s` must be a positive int")
        if "runner" in meta:
            errs.append("kind=budget supplies its own argv; drop the `runner` block")
        return errs

    if meta.get("status") == "active":
        if meta.get("kind") == "tool":
            invoke = meta.get("invoke")
            if not isinstance(invoke, dict) or not isinstance(invoke.get("tool"), str):
                errs.append("active tool case requires `invoke` = {tool, input?}")
            # `expect.content` / `expect.data` were previously unvalidated; a bad compare mode or
            # an unknown normaliser would only surface at run time (or silently as a mismatch).
            for field in ("content", "data"):
                match = meta.get("expect", {}).get(field)
                if match is None:
                    continue
                if not isinstance(match, dict) or match.get("compare") not in COMPARES:
                    errs.append(f"`expect.{field}.compare` must be one of {sorted(COMPARES)}")
                    continue
                if match.get("compare") in {"exact", "contains", "regex", "json_subset"} and not (
                    match.get("value") is not None or match.get("file")
                ):
                    errs.append(f"`expect.{field}` compare={match['compare']} needs `value` or `file`")
                for name in match.get("normalise", []) or []:
                    if name not in NORMALISERS and name not in SPECIAL_NORMALISERS:
                        errs.append(f"`expect.{field}.normalise` has unknown normaliser {name!r}")
            ws = meta.get("workspace")
            if ws is not None and (
                not isinstance(ws, dict)
                or not isinstance(ws.get("files"), dict)
                or not all(isinstance(k, str) for k in ws["files"])
            ):
                errs.append("`workspace` must be an object whose `files` is an object of rel-path → content")
            if ws is None:
                named = [
                    name
                    for field in ("content", "data")
                    for name in (meta.get("expect", {}).get(field, {}).get("normalise") or [])
                ]
                if "workspace" in named:
                    errs.append("the `workspace` normaliser requires a `workspace` block")
                if "$WORKSPACE" in json.dumps(invoke.get("input", {})):
                    errs.append("`$WORKSPACE` in `invoke.input` requires a `workspace` block")
        elif "runner" not in meta:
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


def load_cases(meta: dict, meta_path: Path) -> dict[str, dict]:
    """Load a `cli-cases` payload's `cases` array, keyed by case name."""
    payload = meta_path.parent / meta["payload"]
    try:
        data = json.loads(payload.read_text())
    except Exception as exc:  # noqa: BLE001
        raise ValueError(f"cannot read payload {meta['payload']}: {exc}") from exc
    cases = data.get("cases") if isinstance(data, dict) else data
    if not isinstance(cases, list):
        raise ValueError(f"payload {meta['payload']} has no `cases` array")
    out: dict[str, dict] = {}
    for case in cases:
        if isinstance(case, dict) and isinstance(case.get("name"), str):
            out[case["name"]] = case
    return out


def _validate_cli_cases(meta: dict, errs: list[str]) -> list[str]:
    if not meta.get("payload"):
        errs.append("cli-cases requires `payload`")
    cases = meta.get("cases")
    if not isinstance(cases, dict) or not cases:
        errs.append("cli-cases requires a non-empty `cases` map")
        return errs
    for name, entry in cases.items():
        if not isinstance(entry, dict):
            errs.append(f"`cases.{name}` must be an object")
            continue
        status = entry.get("status")
        if status not in CASE_STATUSES:
            errs.append(f"`cases.{name}.status` must be one of {sorted(CASE_STATUSES)}")
        elif status == "pending" and not entry.get("reason"):
            errs.append(f"`cases.{name}` pending requires a `reason`")
    return errs


# `setup` files may embed these tokens; `materialize_setup` substitutes the real scratch path
# before writing. A fixture that pins a config-home-relative path (rather than hard-coding an
# absolute path that differs per machine) writes `$CONFIG_HOME/...` and lets the runner anchor it.
def _setup_placeholders(dirs: dict[str, Path]) -> dict[str, str]:
    return {"$CONFIG_HOME": str(dirs["config_home"])}


def materialize_setup(
    setup: dict | None, env: dict, root: str | None = None
) -> tuple[str | None, str | None]:
    """Materialize an optional `setup` scratch tree; return (tmp_dir, cwd).

    Creates a temp dir with ``<tmp>/{cfg,home,cwd}``, writes each ``setup`` entry's files
    (string content, or the JSON serialization of a non-string), and points ``env`` at it via
    ``JACK_CONFIG_DIR``/``HOME``. Returns ``(None, None)`` when there is no setup. The caller
    owns cleanup of ``tmp_dir``. Shared by the single-case and multi-case drivers so both honour
    the same manifest `setup` tree.

    File content is written verbatim EXCEPT for one placeholder: ``$CONFIG_HOME`` is replaced
    with the scratch config home actually materialized here (see ``_setup_placeholders``). A
    captured fixture uses it to express a path that must be anchored to whatever config home the
    runner chooses — e.g. ``installed_plugins.json.installPath`` — instead of a bare relative
    string the binary would resolve against an unknown base. Because the config home is a random
    ``mkdtemp`` dir, capture and replay can only agree when the value is a placeholder resolved
    at materialize time.

    ``root``, when given, is a PARENT dir the scratch tree is created under instead of
    ``tempfile.gettempdir()`` (the manifest key is `setup_root`). A fixture that asserts on the
    scratch path's SHAPE needs it: `dump-session` matches `-tmp-jack-conf-...-cwd`, which only
    holds while the system temp dir is `/tmp`. On the self-hosted runner `TMPDIR` is
    `<runner>/tmp`, so the same code derived a slug no regex about `/tmp` could match — a fixture
    red that named nothing about the fixture (#709).
    """
    if not setup:
        return (None, None)
    tmp = tempfile.mkdtemp(prefix="jack-conf-", dir=root)
    dirs = {"config_home": Path(tmp) / "cfg", "home": Path(tmp) / "home", "cwd": Path(tmp) / "cwd"}
    for d in dirs.values():
        d.mkdir(parents=True, exist_ok=True)
    subst = _setup_placeholders(dirs)
    for which, files in setup.items():
        base = dirs.get(which)
        if base is None or not isinstance(files, dict):
            continue
        for rel, content in files.items():
            p = base / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            text = content if isinstance(content, str) else json.dumps(content)
            for token, value in subst.items():
                text = text.replace(token, value)
            p.write_text(text)
    # Jack resolves its config home from JACK_CONFIG_DIR (the only name; #153 class 2). The
    # scratch tree points it here so a case can exercise config-home behavior in isolation.
    env["JACK_CONFIG_DIR"] = str(dirs["config_home"])
    env["HOME"] = str(dirs["home"])
    return (tmp, str(dirs["cwd"]))


def evaluate_cli_cases(meta: dict, meta_path: Path, bin_path: str) -> tuple[list[str], int, list[str]]:
    """Replay each activated case of a `cli-cases` payload.

    Honours a manifest-level `setup` tree (materialized once, shared by every case) exactly as
    the single-case driver does — without it, the config-dependent cases cannot be activated.

    Returns (failures, passed_count, pending_lines).
    """
    try:
        cases = load_cases(meta, meta_path)
    except ValueError as exc:
        return ([f"{_rel(meta_path, meta_path.parent)}: {exc}"], 0, [])

    activation = meta["cases"]
    failures: list[str] = []
    pending_lines: list[str] = []
    passed = 0

    env = dict(os.environ)
    tmp, cwd = materialize_setup(meta.get("setup"), env, meta.get("setup_root"))
    try:
        for name, case in cases.items():
            entry = activation.get(name, {"status": "pending", "reason": "not activated"})
            if entry.get("status") != "active":
                pending_lines.append(f"  PENDING  {meta['name']}:{name}  — {entry.get('reason', '')[:70]}")
                continue

            argv = [bin_path, *[str(a) for a in case.get("args", [])]]
            kwargs: dict = {"stdin": subprocess.DEVNULL, "stdout": subprocess.PIPE,
                            "stderr": subprocess.PIPE, "env": env}
            if cwd:
                kwargs["cwd"] = cwd
            try:
                proc = subprocess.run(argv, **kwargs)
            except FileNotFoundError:
                failures.append(f"{meta['name']}:{name}: binary not found: {bin_path}")
                continue
            out = proc.stdout.decode("utf-8", "replace")
            err = proc.stderr.decode("utf-8", "replace")

            problems: list[str] = []
            want_exit = entry.get("expected_exit_code", case.get("exit"))
            if want_exit is not None and proc.returncode != want_exit:
                problems.append(f"exit_code: expected {want_exit}, got {proc.returncode}")
            for stream, want_raw, actual in (("stdout", case.get("stdout"), out), ("stderr", case.get("stderr"), err)):
                if want_raw is None:
                    continue
                if want_raw == "<see file>":
                    fname = entry.get(f"{stream}_file")
                    if not fname:
                        problems.append(f"{stream}: case uses `<see file>` but `cases.{name}.{stream}_file` is unset")
                        continue
                    want = (meta_path.parent / fname).read_text()
                else:
                    want = want_raw
                if actual != want:
                    diff = "\n".join(difflib.unified_diff(want.splitlines(), actual.splitlines(),
                                                          "expected", "actual", lineterm=""))
                    problems.append(f"{stream}: exact mismatch:\n    " + diff.replace("\n", "\n    "))
            if problems:
                failures.append(f"{_rel(meta_path, meta_path.parent)} [{meta['name']}:{name}]:\n    " + "\n    ".join(problems))
            else:
                passed += 1
    finally:
        if tmp is not None:
            shutil.rmtree(tmp, ignore_errors=True)

    return (failures, passed, pending_lines)


# ----------------------------------------------------------------------- compare


def _expected(match: dict, meta_path: Path) -> str:
    if match.get("file"):
        return (meta_path.parent / match["file"]).read_text()
    return match.get("value", "")


# --- named normalisers (#135) -----------------------------------------------------------------
# Applied to BOTH expected and actual before any compare, and ONLY when a fixture lists them in
# its `normalise` array — so nothing is stripped implicitly. A normaliser that strips too much
# recreates `contains` under another name; each one here is deliberately narrow and a fixture
# must name the reason it needs it.
_UUID_RE = re.compile(r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b")
_ISO_RE = re.compile(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?")


def _n_cwd(s: str) -> str:
    """The absolute working directory the runner happens to run in (differs per machine)."""
    return s.replace(os.getcwd(), "<CWD>")


def _n_json_canonical(s: str) -> str:
    """Re-serialise JSON with sorted keys + compact separators, so field ORDER cannot fail a
    compare. Non-JSON is returned unchanged (content strings are usually not JSON)."""
    try:
        return json.dumps(json.loads(s), sort_keys=True, separators=(",", ":"))
    except Exception:  # noqa: BLE001
        return s


def _n_duration(s: str) -> str:
    """`durationMs` is a wall-clock measurement; only its presence/shape is stable."""
    return re.sub(r'"durationMs":\s*\d+', '"durationMs":<N>', s)


def _n_pid(s: str) -> str:
    return re.sub(r"\bpid[=: ]\s*\d+", "pid=<PID>", s, flags=re.IGNORECASE)


def _n_session_id(s: str) -> str:
    return _UUID_RE.sub("<SID>", s)


def _n_timestamp(s: str) -> str:
    return _ISO_RE.sub("<TS>", s)


# `workspace` is a normaliser by name but not a plain function: it needs the per-case scratch
# root the tool driver materialized, so `_apply_normalisers` handles it with an explicit context.
SPECIAL_NORMALISERS = {"workspace"}

NORMALISERS = {
    "cwd": _n_cwd,
    "json_canonical": _n_json_canonical,
    "duration": _n_duration,
    "pid": _n_pid,
    "session_id": _n_session_id,
    "timestamp": _n_timestamp,
}


def _apply_normalisers(
    match: dict, expected: str, actual: str, ws_path: str | None = None
) -> tuple[str, str, str | None]:
    """Return (expected, actual, error). Applies the fixture's named normalisers to both sides.

    ``workspace`` is special: it is meaningless outside a tool case that materialized a scratch
    tree, so it needs the runner's per-case ``ws_path`` rather than a module-global. A fixture may
    only use it when it also declares a ``workspace`` block (enforced in ``validate_meta``).
    """
    for name in match.get("normalise", []) or []:
        if name == "workspace":
            if not ws_path:
                return (expected, actual, "`workspace` normaliser used without a `workspace` tree")
            expected = expected.replace("$WORKSPACE", "<WORKSPACE>")
            actual = actual.replace(ws_path, "<WORKSPACE>")
            continue
        fn = NORMALISERS.get(name)
        if fn is None:
            return (expected, actual, f"unknown normaliser {name!r} (known: {sorted(NORMALISERS)})")
        expected, actual = fn(expected), fn(actual)
    return (expected, actual, None)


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


def check_stream(
    match: dict, actual: str, meta_path: Path, ws_path: str | None = None
) -> tuple[bool, str]:
    """Return (ok, detail). detail explains the mismatch when not ok."""
    compare = match["compare"]
    if compare == "nonempty":
        return (len(actual) > 0, "expected non-empty output")
    expected = _expected(match, meta_path)
    expected, actual, nerr = _apply_normalisers(match, expected, actual, ws_path)
    if nerr:
        return (False, nerr)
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
        return (expected in actual, f"expected to contain {expected!r}; got {actual[:200]!r}")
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


def _subst_workspace(value: object, ws_path: str | None) -> object:
    """Replace `$WORKSPACE` in every string of a JSON value (recursively)."""
    if isinstance(value, str):
        return value.replace("$WORKSPACE", ws_path) if ws_path else value
    if isinstance(value, list):
        return [_subst_workspace(v, ws_path) for v in value]
    if isinstance(value, dict):
        return {k: _subst_workspace(v, ws_path) for k, v in value.items()}
    return value


def evaluate_tool(meta: dict, meta_path: Path, bin_path: str) -> tuple[bool, list[str]]:
    """Replay one `kind:"tool"` case via `jack --invoke-tool <name> --input <json>`.

    The binary prints ONE JSON object `{tool,status,content,data}`; exit 0 for any completed call
    (ok/error/denied), exit 2 for a harness error. We compare `status` (exact), `content` (the
    model-facing string, via a `match`) and optionally `data` (the `toolUseResult` record).

    A `workspace` tree gives a MUTATING tool (`Write`/`Edit` success) a private, disposable cwd:
    the fixture's files are materialized in a mkdtemp, `$WORKSPACE` in `invoke.input` resolves to
    it, and the runner compares with the `workspace` normaliser (root → `<WORKSPACE>`). Without
    it, a success-path Write would write into whatever tree the runner was invoked from, so the
    case would pass once and then fail (or dirty a developer's checkout).
    """
    ws = meta.get("workspace")
    ws_tmp = tempfile.mkdtemp(prefix="jack-tool-") if ws is not None else None
    try:
        if ws_tmp is not None:
            for rel, content in (ws.get("files") or {}).items():
                p = Path(ws_tmp) / rel
                p.parent.mkdir(parents=True, exist_ok=True)
                text = content if isinstance(content, str) else json.dumps(content)
                p.write_text(text)

        inv = meta["invoke"]
        inp = _subst_workspace(dict(inv.get("input", {})), ws_tmp)
        # `Read` requires an ABSOLUTE `file_path`; absolutize a relative one so the fixture is
        # portable across machines/cwds. (The model always sends absolute paths — the reference
        # normalizes `./x`.) A `$WORKSPACE` path is already absolute after substitution.
        fp = inp.get("file_path")
        if isinstance(fp, str) and not os.path.isabs(fp):
            inp["file_path"] = os.path.join(ws_tmp, fp) if ws_tmp else os.path.abspath(fp)
        argv = [bin_path, "--invoke-tool", str(inv["tool"]), "--input", json.dumps(inp)]
        try:
            proc = subprocess.run(
                argv, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                env=dict(os.environ), cwd=ws_tmp,
            )
        except FileNotFoundError:
            return (False, [f"binary not found: {bin_path}"])
        out = proc.stdout.decode("utf-8", "replace")
        err = proc.stderr.decode("utf-8", "replace")
        if proc.returncode == 2:
            return (False, [f"harness error (exit 2): {err.strip()[:200]}"])
        try:
            got = json.loads(out)
        except Exception as exc:  # noqa: BLE001
            return (False, [f"stdout is not one JSON object: {exc}: {out[:200]!r}"])
        if not isinstance(got, dict):
            return (False, [f"stdout JSON is not an object: {out[:120]!r}"])

        problems: list[str] = []
        expect = meta["expect"]
        if "status" in expect and got.get("status") != expect["status"]:
            problems.append(f"status: expected {expect['status']!r}, got {got.get('status')!r}")
        if "content" in expect:
            actual = got.get("content")
            ok, detail = check_stream(
                expect["content"],
                actual if isinstance(actual, str) else json.dumps(actual),
                meta_path,
                ws_tmp,
            )
            if not ok:
                problems.append(f"content: {detail}")
        if "data" in expect:
            want = expect["data"]
            actual_s = json.dumps(got.get("data"))
            if want.get("compare") == "json_subset":
                expected_s, actual_s, nerr = _apply_normalisers(
                    want, _expected(want, meta_path), actual_s, ws_tmp
                )
                if nerr:
                    problems.append(f"data: {nerr}")
                elif not _json_subset(json.loads(expected_s), json.loads(actual_s)):
                    problems.append(f"data: JSON subset not found in {actual_s[:200]}")
            else:
                ok, detail = check_stream(want, actual_s, meta_path, ws_tmp)
                if not ok:
                    problems.append(f"data: {detail}")
        return (not problems, problems)
    finally:
        if ws_tmp is not None:
            shutil.rmtree(ws_tmp, ignore_errors=True)


# --------------------------------------------------------------------------- wire


# The tags the harness renders recalled memory under. The driver only needs the tag pair: what a
# recalled block must carry is named by the manifest (`expect.recalled_past_literal`), never here.
RECALL_TAGS = ("recalled-memory", "mid-turn-recall")


def _sse(events: list[tuple[str, dict]]) -> bytes:
    return "".join(
        f"event: {name}\ndata: {json.dumps(data)}\n\n" for name, data in events
    ).encode()


def _wire_message_start() -> tuple[str, dict]:
    return (
        "message_start",
        {
            "type": "message_start",
            "message": {
                "id": "msg_wire",
                "type": "message",
                "role": "assistant",
                "model": "wire-stub",
                "content": [],
                "stop_reason": None,
                "stop_sequence": None,
                "usage": {"input_tokens": 1, "output_tokens": 0},
            },
        },
    )


def _tool_use_turn(tool_name: str, tool_input: dict, call_id: str) -> bytes:
    return _sse(
        [
            _wire_message_start(),
            (
                "content_block_start",
                {
                    "type": "content_block_start",
                    "index": 0,
                    "content_block": {
                        "type": "tool_use",
                        "id": call_id,
                        "name": tool_name,
                        "input": {},
                    },
                },
            ),
            (
                "content_block_delta",
                {
                    "type": "content_block_delta",
                    "index": 0,
                    "delta": {"type": "input_json_delta", "partial_json": json.dumps(tool_input)},
                },
            ),
            ("content_block_stop", {"type": "content_block_stop", "index": 0}),
            (
                "message_delta",
                {
                    "type": "message_delta",
                    "delta": {"stop_reason": "tool_use", "stop_sequence": None},
                    "usage": {"output_tokens": 1},
                },
            ),
            ("message_stop", {"type": "message_stop"}),
        ]
    )


def _empty_turn() -> bytes:
    """A 200 carrying ZERO content blocks — the plain empty completion (#686).

    This is the only empty shape that climbs the empty-reply ladder. A whitespace-only reply is a
    different class (`BlankReply`): it gets exactly one nudge and then falls through to an
    `EndTurn`/`error`, so it can never reach a spent budget on its own.
    """
    return _sse(
        [
            _wire_message_start(),
            (
                "message_delta",
                {
                    "type": "message_delta",
                    "delta": {"stop_reason": "end_turn", "stop_sequence": None},
                    "usage": {"output_tokens": 0},
                },
            ),
            ("message_stop", {"type": "message_stop"}),
        ]
    )


def _text_turn(text: str) -> bytes:
    return _sse(
        [
            _wire_message_start(),
            (
                "content_block_start",
                {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}},
            ),
            (
                "content_block_delta",
                {
                    "type": "content_block_delta",
                    "index": 0,
                    "delta": {"type": "text_delta", "text": text},
                },
            ),
            ("content_block_stop", {"type": "content_block_stop", "index": 0}),
            (
                "message_delta",
                {
                    "type": "message_delta",
                    "delta": {"stop_reason": "end_turn", "stop_sequence": None},
                    "usage": {"output_tokens": 1},
                },
            ),
            ("message_stop", {"type": "message_stop"}),
        ]
    )


class _WireStub:
    """A local Anthropic-Messages stub that records every request body.

    Answers `tool_rounds` model calls with a `tool_use` block, then one text turn so the turn
    ends. No gateway, no model: the binary under test dials 127.0.0.1 only.
    """

    def __init__(self, rounds: int, tool_name: str, tool_input: dict, final_text: str) -> None:
        self.bodies: list[bytes] = []
        self.model_calls = 0
        stub = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *args: object) -> None:  # noqa: D401 - silence per-request logging
                pass

            def do_POST(self) -> None:  # noqa: N802 - http.server API
                length = int(self.headers.get("Content-Length", 0) or 0)
                raw = self.rfile.read(length) if length else b""
                if self.headers.get("Content-Encoding", "") == "gzip":
                    try:
                        raw = gzip.decompress(raw)
                    except Exception:  # noqa: BLE001 - an undecodable body is recorded as-is
                        pass
                stub.bodies.append(raw)
                if "count_tokens" in self.path:
                    payload = json.dumps({"input_tokens": 1}).encode()
                    ctype = "application/json"
                else:
                    stub.model_calls += 1
                    if stub.model_calls <= rounds:
                        payload = _tool_use_turn(tool_name, tool_input, f"toolu_wire_{stub.model_calls}")
                    elif final_text == "":
                        # An empty `final_text` is the ZERO-BLOCK turn, not a text turn saying
                        # nothing: only the zero-block shape climbs the empty ladder.
                        payload = _empty_turn()
                    else:
                        payload = _text_turn(final_text)
                    ctype = "text/event-stream"
                self.send_response(200)
                self.send_header("Content-Type", ctype)
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = self.server.server_address[1]
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)

    def start(self) -> None:
        self.thread.start()

    def stop(self) -> None:
        self.server.shutdown()
        self.server.server_close()


def _text_blocks(message: dict) -> list[str]:
    """The text payload of one wire message, tolerating a bare-string content."""
    content = message.get("content")
    if isinstance(content, str):
        return [content]
    texts: list[str] = []
    for block in content or []:
        if isinstance(block, dict) and block.get("type") == "text":
            texts.append(block.get("text") or "")
        elif isinstance(block, str):
            texts.append(block)
    return texts


def _wire_message_key(message: object) -> str:
    """A stable identity for one wire message, so two requests can be compared as sets."""
    return json.dumps(message, sort_keys=True, ensure_ascii=False)


def _is_recall_attachment(message: object) -> bool:
    """True when a message carries a recalled-memory block — a synthetic, per-request delta."""
    if not isinstance(message, dict):
        return False
    return any(f"<{tag}>" in text for text in _text_blocks(message) for tag in RECALL_TAGS)


def _fold_elided_history(requests: list[dict]) -> bool:
    """Did the fold drop transcript content, rather than resend the whole history?

    #407 slice 2 makes a fresh turn's recalled block legitimately EMPTY (the only recall candidate
    is the live ask, and the fence discards it), so "the last request carries a recalled block" is
    no longer a proxy for "the fold engaged". What the fold does promise is that the oldest tool
    rounds are no longer carried verbatim: at least one message an earlier request carried is
    absent from the last one.

    Recall attachments are excluded from the *earlier* side on purpose: the memory block is a
    per-request delta, so a block present in request 1 and absent from request 2 would satisfy a
    naive set difference with no folding having happened at all.
    """
    last = {_wire_message_key(m) for m in requests[-1].get("messages") or []}
    earlier = {
        _wire_message_key(m)
        for request in requests[:-1]
        for m in request.get("messages") or []
        if not _is_recall_attachment(m)
    }
    return bool(earlier - last)


def evaluate_wire(meta: dict, meta_path: Path, bin_path: str) -> tuple[bool, list[str]]:
    """Drive one `-p` turn against a recording stub; assert on the LAST model request.

    **Arm A** (#337): the current user message is present **verbatim as a user-role text block** in
    the last request. A run whose fold did not engage is a failure, not a pass — and the fold is
    witnessed by the request shape (the stub saw `tool_rounds + 1` requests, and the last one no
    longer carries every earlier message), never by the recalled block alone.

    **Arm B** (#337/#407) is measured in both directions when the fixture names a ``wire.seed_prompt``
    (the earlier objective). The seed is written by one short warm-up turn in a fresh session, and
    the measured turn resumes that session: the store then serves a genuinely older prompt, the fold
    has a prefix to replace `older` with (invariant 3), and the recalled block must mark the older
    prompt as history while the live ask — which the request-side fence keeps out — never appears in
    it. Without a seed the surface has exactly one prompt and can only report which outcome it
    reached; that state is a printed line, never a pass:

    * ``arm B: exercised (positive)`` — the older prompt's bullet carries the literal;
    * ``arm B: exercised (fail-closed)`` — a bullet is exactly the live ask and carries no literal;
    * ``arm B: not exercised (no pin bullet in this run)`` — no bullet is the live ask at all.

    The judge is dialled at ``JACK_JUDGE_URL``, which this driver pins to a **closed loopback port**,
    so the outcome never depends on whether a judge service happens to be listening on the default
    127.0.0.1:8791 (that ambient dependency is filed as its own issue, #347).
    """
    wire = meta["wire"]
    prompt = wire["prompt"]
    rounds = int(wire["tool_rounds"])
    tool_name = wire.get("tool_name", "Read")
    read_bytes = int(wire.get("read_bytes", 20_000))
    final_text = wire.get("final_text", "ok")
    timeout = int(wire.get("timeout_s", 180))
    # #385: the in-turn token limits are derived from the model's window, so a fixture whose
    # scenario exists to MAKE the fold engage has to name the window it was sized for. Pinning it
    # here (JACK_CONTEXT_WINDOW, the same knob a narrow deployment sets) fixes the scenario's
    # premise without touching any recorded bytes; absent, the shipped window assumption applies.
    context_window = wire.get("context_window")

    tmp = tempfile.mkdtemp(prefix="jack-wire-")
    try:
        cfg = Path(tmp) / "cfg"
        home = Path(tmp) / "home"
        work = Path(tmp) / "work"
        for directory in (cfg, home, work):
            directory.mkdir(parents=True)
        filler = "filler line for the #337 wire arm: the fold must keep the ask, not the reads.\n"
        (work / "read-target.txt").write_text(filler * max(1, read_bytes // len(filler)))
        tool_args = wire.get("tool_args")
        if tool_args is None:
            tool_args = {"file_path": str(work / "read-target.txt")}
        else:
            tool_args = json.loads(json.dumps(tool_args).replace("$WIRE_FILE", str(work / "read-target.txt")))

        def wire_env(port: int) -> dict:
            env = dict(os.environ)
            env.update(
                {
                    "JACK_CONFIG_DIR": str(cfg),
                    "HOME": str(home),
                    "JACK_BASE_URL": f"http://127.0.0.1:{port}",
                    "JACK_API_KEY": "wire-stub-key",
                    "JACK_MODEL": "wire-stub-model",
                    "JACK_PROVIDER": "anthropic-wire",
                    # Determinism, not luck: the objective tier's judge resolves its own URL
                    # (`DEFAULT_JUDGE_URL` = 127.0.0.1:8791), NOT `JACK_BASE_URL`. Left unset,
                    # whether this run produces pin bullets depends on an ambient service being up,
                    # and a case's status would be decided by the machine. A closed loopback port
                    # makes the judge fail fast and deterministically (connection refused), leaving
                    # the tier armed in its production shape but pinning nothing — see issue #347.
                    "JACK_JUDGE_URL": "http://127.0.0.1:1",
                }
            )
            if context_window is not None:
                env["JACK_CONTEXT_WINDOW"] = str(int(context_window))
            return env

        # A fresh scratch cwd is untrusted on first run; record the trust so the turns can run.
        # Port 1 (the closed judge port) is all the trust command needs: it makes no model call.
        subprocess.run(
            [bin_path, "--trust-workspace"],
            cwd=work,
            env=wire_env(1),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=60,
        )

        # ---- the earlier objective (#337/#407) ----------------------------------------------
        # A fresh HOME drains the transcript store, so a single-turn run can recall nothing but
        # its own live ask — which the request-side fence discards — leaving the fold with no
        # prefix to hang `older` on (invariant 3: never drop `older` without a replacement). The
        # fold then legitimately does not engage, and the case would red for want of a *scenario*,
        # not for a defence. So the fixture opens a session with one short seed turn (the earlier
        # brief), and the measured turn resumes that session: the store now serves a genuinely
        # older prompt, exactly as the 05:23Z J1 witness had it. Session scope stays the
        # production default; nothing here widens recall.
        seed_prompt = wire.get("seed_prompt")
        seed_session: str | None = None
        if isinstance(seed_prompt, str) and seed_prompt:
            seed_session = str(
                uuid.uuid5(
                    uuid.NAMESPACE_URL, f"jack-conformance-wire-seed/{Path(meta_path).name}"
                )
            )
            warm = _WireStub(0, tool_name, tool_args, final_text)
            warm.start()
            try:
                subprocess.run(
                    [
                        bin_path,
                        "-p",
                        seed_prompt,
                        "--no-guardrails",
                        "--session-id",
                        seed_session,
                    ],
                    cwd=work,
                    env=wire_env(warm.port),
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    timeout=timeout,
                )
            finally:
                warm.stop()
            store = cfg / "dynmem" / "chunks.jsonl"
            if not store.is_file() or seed_prompt.strip() not in store.read_text(
                "utf-8", "replace"
            ):
                # Not a pass: without the seed the older-prompt arm is unmeasured, and a fold that
                # never engaged would be graded as if the guard had been exercised.
                return (
                    False,
                    [
                        "the seed turn did not reach the dynmem store "
                        f"({store}): the earlier-objective arm is unmeasured, not green"
                    ],
                )

        stub = _WireStub(rounds, tool_name, tool_args, final_text)
        stub.start()
        env = wire_env(stub.port)
        main_argv = [bin_path, "-p", prompt, "--no-guardrails"]
        if seed_session is not None:
            main_argv += ["--resume", seed_session]
        try:
            subprocess.run(
                main_argv,
                cwd=work,
                env=env,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                timeout=timeout,
            )
        except subprocess.TimeoutExpired:
            return (
                False,
                [
                    f"the turn did not finish within {timeout}s "
                    f"(stub saw {stub.model_calls} model call(s))"
                ],
            )
        finally:
            stub.stop()

        requests: list[dict] = []
        for raw in stub.bodies:
            try:
                parsed = json.loads(raw.decode("utf-8", "replace"))
            except Exception:  # noqa: BLE001 - a count_tokens probe or a non-body is skipped
                continue
            if isinstance(parsed, dict) and isinstance(parsed.get("messages"), list):
                requests.append(parsed)
        if len(requests) < 2:
            return (
                False,
                [
                    f"the stub recorded {len(requests)} model request(s); a folding turn needs "
                    f"more than one (tool_rounds={rounds})"
                ],
            )

        last = requests[-1]
        blocks: list[tuple[object, str]] = []
        for message in last["messages"]:
            if not isinstance(message, dict):
                continue
            for text in _text_blocks(message):
                blocks.append((message.get("role"), text))
        recalled = [
            text for _role, text in blocks if any(f"<{tag}>" in text for tag in RECALL_TAGS)
        ]

        problems: list[str] = []
        # The fold predicate is a property of the request SHAPE, never of the recalled block
        # (#407 slice 2). Each half names itself so a red says which one failed.
        if len(requests) < rounds + 1:
            problems.append(
                "the fold did not engage: the stub recorded "
                f"{len(requests)} model request(s) in a {rounds}-round turn, so the fold never "
                f"had to carry a history (needs at least {rounds + 1})"
            )
        elif not _fold_elided_history(requests):
            problems.append(
                "the fold did not engage: the last request still carries every message an earlier "
                "request carried verbatim, so nothing was folded away and this case would pass "
                "vacuously"
            )
        if not any(role == "user" and text == prompt for role, text in blocks):
            problems.append(
                "arm A: the current user message is not present verbatim as a user-role text "
                f"block in the last request ({len(last['messages'])} messages, "
                f"{len(blocks)} text block(s))"
            )

        # ---- arm B (#337/#407): the live ask must never render as history, and an older prompt
        # must be marked as history. With a seeded earlier objective this surface can measure BOTH
        # directions; without one it can only state which of the three outcomes it reached.
        past_literal = (meta.get("expect") or {}).get("recalled_past_literal")
        if isinstance(past_literal, str) and past_literal:
            bullets = [
                line.strip()
                for text in recalled
                for line in text.splitlines()
                if line.strip().startswith("- ")
            ]
            ask_bullets = [b for b in bullets if b.startswith(f"- {prompt}")]
            marked = [b for b in bullets if past_literal in b]
            ask_marked = [b for b in ask_bullets if past_literal in b]
            if ask_marked:
                problems.append(
                    "arm B: the live ask's own recalled bullet carries the past marker "
                    f"({past_literal!r}), so the model is told its current instruction is past: "
                    f"{ask_marked[0][:160]}"
                )
            if seed_session is not None:
                # Both directions, now that an earlier objective exists: the fence must have kept
                # the live ask out of the recalled block entirely, and the older prompt must be in
                # it carrying the marker.
                if ask_bullets:
                    problems.append(
                        "arm B: the live ask is rendered inside the recalled block "
                        f"({ask_bullets[0][:160]}), so a second copy of the instruction reads as "
                        "history"
                    )
                if not marked:
                    problems.append(
                        "arm B: the seeded earlier objective does not appear as a marked history "
                        f"bullet in the recalled block ({len(bullets)} bullet(s)); the guard is "
                        "unmeasured, not green"
                    )
                else:
                    print(
                        "arm B: exercised (positive) — the older prompt carries the past marker and "
                        "the live ask is not in the recalled block"
                    )
            elif marked:
                print(
                    "arm B: exercised (positive) — an older prompt bullet carries the past marker"
                )
            elif ask_bullets:
                print(
                    "arm B: exercised (fail-closed) — the live ask bullet is present and carries "
                    "no past marker"
                )
            else:
                print(
                    "arm B: not exercised (no pin bullet in this run) — a single-turn wire fixture "
                    "carries only the live ask; the positive arm is "
                    "`an_older_prompt_is_marked_past_and_the_live_ask_is_not` in jack-core"
                )
        else:
            print("arm B: not configured (the manifest names no `expect.recalled_past_literal`)")
        return (not problems, problems)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def evaluate_dispatch(meta: dict, meta_path: Path, bin_path: str) -> tuple[bool, list[str]]:
    """Drive one background DISPATCH through a `-p` turn and assert it on the wire + the log.

    `--invoke-tool Monitor` cannot reach a dispatch: the sink check is the first statement of
    `call()`, and only a live session replaces the unwired tool with the real one, so the
    single-tool driver can only ever produce the refusal (that is the separate case
    `invoke-monitor-unwired`). A dispatch needs a SESSION, so this driver runs one.

    What is asserted is the #431 protocol and nothing weaker:

    * **the arm result** — `background: true`, `liveWatchCount: 1` and a `liveWatches` entry naming
      the armed script, read out of the tool_result the model is handed;
    * **the mid-stream window** — a LATER request carrying the script's own bytes, while the script
      is still alive. This is the half a build that notified only on exit cannot produce, and it is
      read from the request bodies because #463 keeps windows out of the durable log on purpose;
    * **exactly one terminal report** — `finished: exit code 0`, in the report log (#383), with the
      shell `kind` that lets a resumed session attribute it. Counting is exact, so a second window
      attributed to a closed job fails rather than passing as "at least one".

    The script prints, then sleeps past the 5 s `SAMPLE_INTERVAL`, so a sample is due while it is
    alive. The stub answers the first model call with the `Monitor` call and every later one with
    text, which is what makes "the conversation continued" observable as a further request.
    """
    disp = meta["dispatch"]
    prompt = disp["prompt"]
    tool_input = disp.get("tool_input") or {}
    mid_literal = disp.get("mid_stream_literal")
    terminal_literal = disp.get("terminal_literal", "finished: exit code 0")
    timeout = int(disp.get("timeout_s", 240))
    session_id = str(uuid.uuid5(uuid.NAMESPACE_URL, f"jack-conformance-dispatch/{Path(meta_path).name}"))

    tmp = tempfile.mkdtemp(prefix="jack-dispatch-")
    try:
        cfg = Path(tmp) / "cfg"
        home = Path(tmp) / "home"
        work = Path(tmp) / "work"
        for directory in (cfg, home, work):
            directory.mkdir(parents=True)

        def env_for(port: int) -> dict:
            env = dict(os.environ)
            env.update(
                {
                    "JACK_CONFIG_DIR": str(cfg),
                    "HOME": str(home),
                    "JACK_BASE_URL": f"http://127.0.0.1:{port}",
                    "JACK_API_KEY": "dispatch-stub-key",
                    "JACK_MODEL": "dispatch-stub-model",
                    "JACK_PROVIDER": "anthropic-wire",
                    # A closed port, as the wire driver does: the judge must not decide a case by
                    # whether some service happens to be listening on the default.
                    "JACK_JUDGE_URL": "http://127.0.0.1:1",
                }
            )
            return env

        subprocess.run(
            [bin_path, "--trust-workspace"],
            cwd=work,
            env=env_for(1),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=60,
        )

        # One round: the first model call arms the watch, every later call is a relay answer.
        stub = _WireStub(1, disp.get("tool", "Monitor"), tool_input, "ok")
        stub.start()
        try:
            subprocess.run(
                [bin_path, "-p", prompt, "--no-guardrails", "--session-id", session_id],
                cwd=work,
                env=env_for(stub.port),
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                timeout=timeout,
            )
        except subprocess.TimeoutExpired:
            return (
                False,
                [
                    f"the run did not finish within {timeout}s "
                    f"(stub saw {stub.model_calls} model call(s))"
                ],
            )
        finally:
            stub.stop()

        requests: list[dict] = []
        for raw in stub.bodies:
            try:
                parsed = json.loads(raw.decode("utf-8", "replace"))
            except Exception:  # noqa: BLE001 - a count_tokens probe is not a request
                continue
            if isinstance(parsed, dict) and isinstance(parsed.get("messages"), list):
                requests.append(parsed)

        problems: list[str] = []
        # `project_slug` is the cwd with `/` turned into `-`; the record is per session.
        slug = str(work).replace("/", "-")
        log = cfg / "projects" / slug / f"{session_id}.reports.ndjson"
        records: list[dict] = []
        if log.is_file():
            for line in log.read_text("utf-8", "replace").splitlines():
                line = line.strip()
                if not line:
                    continue
                try:
                    records.append(json.loads(line))
                except Exception:  # noqa: BLE001 - a torn line is not a record
                    pass

        # ---- the arm result, as the model was handed it ------------------------------------
        # A tool's answer reaches the next request inside a `tool_result` block, which
        # `_text_blocks` skips (it collects `text` blocks only). Both shapes are read here.
        def all_text(message: dict) -> list[str]:
            texts = _text_blocks(message)
            content = message.get("content")
            for block in content if isinstance(content, list) else []:
                if not isinstance(block, dict) or block.get("type") != "tool_result":
                    continue
                inner = block.get("content")
                if isinstance(inner, str):
                    texts.append(inner)
                elif isinstance(inner, list):
                    for piece in inner:
                        if isinstance(piece, dict) and piece.get("type") == "text":
                            texts.append(piece.get("text") or "")
            return texts

        armed_text = ""
        for request in requests[1:]:
            for message in request["messages"]:
                for text in all_text(message):
                    if "Live watches (" in text or "in the background (" in text:
                        armed_text = text
                        break
                if armed_text:
                    break
            if armed_text:
                break
        if not armed_text:
            problems.append(
                "the arm result never reached the model: no later request carries "
                "`Live watches (`/`in the background (`; "
                f"the stub saw {len(requests)} request(s)"
            )
        else:
            # `data` is a transcript-level `toolUseResult`; the MODEL is handed the content only,
            # so every needle here is content. Asserting on `data` is what a first cut did, and a
            # real replay caught it: `background`/`liveWatchCount` never appear in a request body.
            for needle, label in (
                ("in the background (", "the background arm result"),
                ("You will be woken with its output as it prints",
                 "the wake promise (a dispatch, not a foreground wait)"),
                ("Live watches (1):", "the whole live set in the content"),
            ):
                if needle not in armed_text:
                    problems.append(f"the arm result does not carry {label}")
            if tool_input.get("command") and tool_input["command"] not in armed_text:
                problems.append("the armed script is not named in the live set")

        # ---- the mid-stream window: a later request, while the script was alive -------------
        if mid_literal:
            carriers = [
                i
                for i, request in enumerate(requests[1:], start=1)
                if any(mid_literal in text for m in request["messages"] for text in _text_blocks(m))
            ]
            if not carriers:
                problems.append(
                    f"no request carries the mid-stream window ({mid_literal!r}): a build that "
                    "notified only on exit would land here, and the watch would be silent until "
                    "the script ended"
                )

        # ---- exactly one terminal report ---------------------------------------------------
        terminal = [r for r in records if terminal_literal in (r.get("report") or "")]
        if len(terminal) != 1:
            problems.append(
                f"expected exactly one terminal report carrying {terminal_literal!r}, got "
                f"{len(terminal)} (log: {log})"
            )
        elif terminal[0].get("kind") != "shell":
            problems.append(
                "the terminal record is not attributed to a shell job "
                f"(kind={terminal[0].get('kind')!r}), so a resume could not tell it from a subagent"
            )

        return (not problems, problems)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def evaluate_budget(meta: dict, meta_path: Path, bin_path: str) -> tuple[bool, list[str]]:
    """Drive one `-p` turn to a SPENT budget and assert the ending it is reported under.

    The stub answers every model call with a ZERO-BLOCK reply, so the empty-reply budget is climbed
    to its bound and the run ends `BudgetExhausted` (#94/#169): the retries are spent, the headless
    escape rounds are spent, and the loop terminates with the refusal-budget ending.

    The zero-block shape is load-bearing. A whitespace-only reply is a DIFFERENT class
    (`BlankReply`): it earns exactly one nudge and then falls through to an `EndTurn`, so it can
    never climb to a spent budget. An empty `budget.reply_text` (the default) selects the
    zero-block turn; any non-empty text selects an ordinary answering turn.

    What the case measures is the CONTRACT at that ending, and specifically the #919 ruling that a
    budget is not a defect — it did work and then could not prove the rest. On `--output-format
    json` that is `subtype: "evidence_gap"`, never `"error"`, and an `outcome` still naming the
    refusal budget, so the named gap survives to the record. `is_error` is deliberately NOT
    asserted here: `ResultEvent::with_subtype` derives it as `subtype != "success"`, so an
    `evidence_gap` frame still carries `true`. The issue's wording ("never filed as an error")
    holds for the subtype a consumer dispatches on, not for that boolean.

    A judge is armed (the gate is the install default) but points at a closed port, so `#679`'s
    answer stands and only the memory write is held. The judge is therefore NOT what ends this run:
    an empty stream never reaches the verdict at all. `JACK_EMPTY_ESCAPE_BASE_MS` shortens the
    three escape backoffs, which are ~56 s at their shipped values.
    """
    bud = meta["budget"]
    prompt = bud["prompt"]
    reply_text = bud.get("reply_text", "")
    timeout = int(bud.get("timeout_s", 180))
    max_calls = int(bud.get("max_calls", 40))

    tmp = tempfile.mkdtemp(prefix="jack-budget-")
    try:
        cfg = Path(tmp) / "cfg"
        home = Path(tmp) / "home"
        work = Path(tmp) / "work"
        for directory in (cfg, home, work):
            directory.mkdir(parents=True)

        def budget_env(port: int) -> dict:
            env = dict(os.environ)
            env.update(
                {
                    "JACK_CONFIG_DIR": str(cfg),
                    "HOME": str(home),
                    "JACK_BASE_URL": f"http://127.0.0.1:{port}",
                    "JACK_API_KEY": "budget-stub-key",
                    "JACK_MODEL": "budget-stub-model",
                    "JACK_PROVIDER": "anthropic-wire",
                    # Armed but unreachable (#679): the answer stands and only the write is held.
                    "JACK_JUDGE_URL": "http://127.0.0.1:1",
                    # Shortens the ESCAPE rungs only. The empty-reply silence ladder this case
                    # walks is a fixed const with no env knob, so its ~28 s stands: left in
                    # because the same env is what an escape-bearing run would need.
                    "JACK_EMPTY_ESCAPE_BASE_MS": "50",
                }
            )
            return env

        subprocess.run(
            [bin_path, "--trust-workspace"],
            cwd=work,
            env=budget_env(1),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=60,
        )

        stub = _WireStub(0, "Read", {}, reply_text)
        stub.start()
        try:
            proc = subprocess.run(
                [bin_path, "-p", prompt, "--no-guardrails", "--output-format", "json"],
                cwd=work,
                env=budget_env(stub.port),
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                timeout=timeout,
            )
        except subprocess.TimeoutExpired:
            return (
                False,
                [
                    f"the run did not finish within {timeout}s "
                    f"(stub saw {stub.model_calls} model call(s))"
                ],
            )
        finally:
            stub.stop()

        out = proc.stdout.decode("utf-8", "replace")
        problems: list[str] = []
        # A budget never stops the job but it also never compacts it: the model was asked more than
        # once, so a one-call run cannot have walked a ladder at all.
        if stub.model_calls < 2:
            problems.append(
                f"the stub served only {stub.model_calls} model call(s); a spent budget needs "
                "at least one retry (got a one-shot run, so no ladder was walked)"
            )
        if stub.model_calls > max_calls:
            problems.append(
                f"the stub served {stub.model_calls} model call(s), past the bound `budget."
                f"max_calls` {max_calls}: the ladder is not terminating"
            )

        record: dict | None = None
        for line in out.splitlines():
            line = line.strip()
            if not line.startswith("{"):
                continue
            try:
                parsed = json.loads(line)
            except Exception:  # noqa: BLE001 - a non-JSON line is not the result record
                continue
            if isinstance(parsed, dict) and parsed.get("type") == "result":
                record = parsed
        if record is None:
            return (
                False,
                [
                    "no `result` record on stdout, so the ending was not reported at all "
                    f"(exit {proc.returncode}, stderr tail {proc.stderr[-300:]!r})"
                ],
            )

        # The arms, each naming itself so a red says which one failed.
        if record.get("subtype") != "evidence_gap":
            problems.append(
                "the spent budget was not filed as `evidence_gap`, so a consumer reads it as a "
                f"defect: subtype={record.get('subtype')!r} outcome={record.get('outcome')!r}"
            )
        outcome = record.get("outcome") or ""
        if "BudgetExhausted" not in outcome:
            problems.append(
                "the run did not end `BudgetExhausted` at all, so nothing about a budget was "
                f"measured: outcome={outcome!r} subtype={record.get('subtype')!r}"
            )
        elif "refusal budget" not in outcome:
            problems.append(
                "the ending does not name WHICH budget ran out, so the exhausted allowance and "
                f"the named gap are lost: outcome={outcome!r}"
            )
        return (not problems, problems)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def evaluate_active(meta: dict, meta_path: Path, bin_path: str) -> tuple[bool, list[str]]:
    """Run one active case; return (ok, problems)."""
    if meta.get("kind") == "tool":
        return evaluate_tool(meta, meta_path, bin_path)
    if meta.get("kind") == "wire":
        return evaluate_wire(meta, meta_path, bin_path)
    if meta.get("kind") == "dispatch":
        return evaluate_dispatch(meta, meta_path, bin_path)
    if meta.get("kind") == "budget":
        return evaluate_budget(meta, meta_path, bin_path)
    if meta.get("kind") == "budget":
        return evaluate_budget(meta, meta_path, bin_path)
    if meta.get("kind") == "budget":
        return evaluate_budget(meta, meta_path, bin_path)

    runner = meta["runner"]
    argv = [bin_path, *runner.get("args", [])]
    env = dict(os.environ)
    for key, value in (runner.get("env") or {}).items():
        env[str(key)] = str(value)

    # Optional `setup`: materialize a controlled scratch tree so a case can exercise the
    # config-home / project-cwd behavior (settings layers, `.mcp.json`, …) in isolation.
    tmp, cwd = materialize_setup(meta.get("setup"), env, meta.get("setup_root"))

    kwargs: dict = {"stdout": subprocess.PIPE, "stderr": subprocess.PIPE, "env": env}
    if cwd:
        kwargs["cwd"] = cwd
    stdin = runner.get("stdin")
    if stdin is None:
        kwargs["stdin"] = subprocess.DEVNULL
    else:
        kwargs["input"] = stdin.encode()

    try:
        proc = subprocess.run(argv, **kwargs)
    except FileNotFoundError:
        return (False, [f"binary not found: {bin_path}"])
    finally:
        if tmp is not None:
            shutil.rmtree(tmp, ignore_errors=True)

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
    need_cases: list[tuple[dict, Path]] = []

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
        if meta.get("kind") == "cli-cases":
            if meta.get("status") == "active":
                need_cases.append((meta, meta_path))
            else:
                pending += 1
                lines.append(f"  PENDING  {meta['name']}  — {meta.get('reason', '')[:80]}")
        elif meta["status"] == "active":
            need_bin.append((meta, meta_path))
        else:
            pending += 1
            lines.append(f"  PENDING  {meta['name']}  — {meta.get('reason', '')[:80]}")

    if (need_bin or need_cases) and bin_path is None:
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
        for meta, meta_path in need_cases:
            case_failures, case_passed, case_pending = evaluate_cli_cases(meta, meta_path, bin_path)
            failures.extend(case_failures)
            passed += case_passed
            pending += len(case_pending)
            lines.extend(case_pending)
            if not case_failures:
                lines.append(f"  ok       {meta['name']}  ({case_passed} cases)")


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

    # --- exact + normalisers (#135): the mechanism must FAIL on a one-character change and PASS
    # only where a listed normaliser genuinely neutralises a legitimate difference. --------------
    mp = Path("unused.meta.json")

    def cs(match, actual):
        return check_stream(match, actual, mp)[0]

    if not cs({"compare": "exact", "value": "Exit code 3"}, "Exit code 3"):
        print("self-test FAILED: exact should match identical strings")
        return 1
    if cs({"compare": "exact", "value": "Exit code 3"}, "Exit code 4"):
        print("self-test FAILED: exact did NOT catch a one-character change")
        return 1
    cwd = os.getcwd()
    ok_cwd = cs({"compare": "exact", "value": "cwd <CWD>", "normalise": ["cwd"]}, f"cwd {cwd}")
    if not ok_cwd:
        print("self-test FAILED: the cwd normaliser did not neutralise the working directory")
        return 1
    ok_jc = cs({"compare": "exact", "value": '{"a":1,"b":2}', "normalise": ["json_canonical"]},
               '{"b":2,"a":1}')
    if not ok_jc:
        print("self-test FAILED: json_canonical did not neutralise field order")
        return 1
    ok_dur = cs({"compare": "exact", "value": '{"durationMs":0}', "normalise": ["duration"]},
                '{"durationMs":1234}')
    if not ok_dur:
        print("self-test FAILED: the duration normaliser did not neutralise durationMs")
        return 1
    # A normaliser must NOT silently swallow a real content change.
    if cs({"compare": "exact", "value": '{"durationMs":0,"n":1}', "normalise": ["duration"]},
          '{"durationMs":9,"n":2}'):
        print("self-test FAILED: the duration normaliser swallowed a non-duration change")
        return 1
    if cs({"compare": "exact", "value": "x", "normalise": ["nope"]}, "x"):
        print("self-test FAILED: an unknown normaliser was not rejected")
        return 1

    # --- the reference identity gate: BOTH accepted forms validate, and every BROKEN shape is
    # rejected. This is the load-bearing negative control for the `source: reference` rule — a
    # lint whose only evidence is "the real fixtures pass" is satisfied by a lint that accepts
    # everything. Each case below asserts the exact verdict, and the rejection cases assert the
    # message NAMES BOTH accepted forms, because a rejection that only says "invalid" does not tell
    # the next capture what to write. ---------------------------------------------------------
    def identity_errors(**identity) -> list[str]:
        # A probe that is valid in EVERY respect except its identity, so any error list is
        # attributable to the identity rule alone. Without this, an unrelated complaint (say a
        # missing `reason`) could satisfy a `if not errs` check and mask a lint that accepted the
        # broken shape — which is exactly the vacuous pass this section exists to prevent.
        probe = {"name": "selftest-identity", "kind": "cli", "status": "pending",
                 "reason": "self-test probe", "source": "reference"}
        probe.update(identity)
        return validate_meta(probe)

    def identity_ok(**identity) -> bool:
        return not identity_errors(**identity)

    legacy_sha = "77c04285d2e48c3cc1f7aa08d6bd65918097e9d8"
    bundle_digest = "343c744baa14bfd38286a7cb90871051f04379956da6c5b803a9e66019a76ac9"

    # 1. legacy hex form, nothing else — the shape all the un-migrated fixtures carry.
    legacy_errs = identity_errors(captured_against_commit=legacy_sha)
    if legacy_errs:
        print(f"self-test FAILED: the legacy hex identity was rejected: {legacy_errs}")
        return 1
    # 2. bundle identity: version string + bundle sha256, together.
    bundle_errs = identity_errors(captured_against_commit="2.1.327 (Claude Code)",
                                  captured_against_bundle_sha256=bundle_digest)
    if bundle_errs:
        print(f"self-test FAILED: the version+bundle-sha256 identity was rejected: {bundle_errs}")
        return 1
    # 3. NEITHER: a free-form string that matches no accepted form and carries no digest.
    neither = identity_errors(captured_against_commit="unknown")
    if not neither:
        print("self-test FAILED: source=reference with NEITHER identity form was ACCEPTED")
        return 1
    if len(neither) != 1:
        print(f"self-test FAILED: the 'neither' probe raised more than the identity error, so it "
              f"cannot isolate the rule: {neither}")
        return 1
    for phrase in ("neither accepted form", "legacy hex commit sha",
                   "captured_against_bundle_sha256"):
        if phrase not in neither[0]:
            print(f"self-test FAILED: the 'neither' rejection never mentions {phrase!r}: "
                  f"{neither[0]}")
            return 1
    # 4. HALF-PAIR, version string only — the exact shape a capture produces if it records what
    # `--version` printed and forgets the digest. This is why the version alone cannot pass.
    half_version = identity_errors(captured_against_commit="2.1.327 (Claude Code)")
    if not half_version:
        print("self-test FAILED: a version string with NO bundle sha256 (half-pair) was ACCEPTED")
        return 1
    if len(half_version) != 1 or "neither accepted form" not in half_version[0]:
        print(f"self-test FAILED: the half-pair (version only) rejection was not the identity "
              f"error naming both forms: {half_version}")
        return 1
    # 5. HALF-PAIR, digest only — a digest with no version saying what it digests. The commit
    # field is still present as the required key, holding a non-hex placeholder.
    half_digest = identity_errors(captured_against_commit="n/a (bundle below)",
                                  captured_against_bundle_sha256=bundle_digest)
    if not half_digest:
        print("self-test FAILED: a bundle sha256 with NO version string (half-pair) was ACCEPTED")
        return 1
    if "neither accepted form" not in half_digest[0]:
        print(f"self-test FAILED: the half-pair (digest only) rejection did not name both forms: "
              f"{half_digest}")
        return 1
    # 6. A malformed digest must not pass merely because it is present: it is a digest or it is
    # nothing. Each of these would otherwise sit beside a valid-looking manifest.
    for bad_digest in ("343c744b", bundle_digest.upper(), "z" * 64, 12345):
        bad = identity_errors(captured_against_commit="2.1.327 (Claude Code)",
                              captured_against_bundle_sha256=bad_digest)
        if not bad:
            print(f"self-test FAILED: a malformed bundle sha256 {bad_digest!r} was ACCEPTED")
            return 1
    # 7. The gate is scoped to source=reference: `jack-internal` keeps its free-form convention,
    # so the new rule cannot retro-fit identity requirements onto Jack-surface smoke cases.
    if not identity_ok(captured_against_commit="n/a (jack-internal)",
                       source="jack-internal"):
        print("self-test FAILED: a jack-internal manifest with a free-form identity was rejected")
        return 1

    # --- schema/runner agreement. The schema is documentation AND validation, the runner is
    # enforcement, and they drifted: three keys in live use (`wire`, `workspace`, `provenance`) were
    # undeclared under the schema's top-level `additionalProperties: false`, so applying the schema
    # rejected 9 manifests the runner accepted. Nothing compared the two, so no gate noticed. This
    # asserts the invariant both ways: every declared key is one the runner tolerates (no dead
    # declaration), and every key a live manifest uses is declared (no silent invalidity). Any NEW
    # field — this migration's included — must land in both files or this check goes red. --------
    schema_path = root / "meta.schema.json"
    try:
        schema = json.loads(schema_path.read_text())
    except Exception as exc:  # noqa: BLE001
        print(f"self-test FAILED: cannot read {schema_path}: {exc}")
        return 1
    declared = set(schema.get("properties", {}))
    if schema.get("additionalProperties", True) is not False:
        print("self-test FAILED: meta.schema.json no longer sets additionalProperties:false at the "
              "top level, so an undeclared key would validate and this equality proves nothing")
        return 1
    required_by_schema = set(schema.get("required", []))
    required_by_runner = {"name", "kind", "status", "captured_against_commit"}
    if required_by_schema != required_by_runner:
        print("self-test FAILED: required-key drift — schema requires "
              f"{sorted(required_by_schema)}, runner requires {sorted(required_by_runner)}")
        return 1
    # The `kind` enum drifted too: the runner grew a `wire` driver and the schema's enum never
    # listed it, so the one live `wire` manifest was invalid under the schema while the runner
    # happily replayed it. Comparing the two sets makes the declaration follow the driver.
    kinds_in_schema = set(schema["properties"]["kind"].get("enum", []))
    if kinds_in_schema != KINDS:
        print("self-test FAILED: `kind` enum drift — schema declares "
              f"{sorted(kinds_in_schema)}, runner dispatches {sorted(KINDS)}")
        return 1
    # Fixed, not discovered: the self-test must not depend on the fixture tree it is run against,
    # and a probe that reused live manifests could pass because they happen to be clean.
    probe_shape = {
        "name", "kind", "status", "source", "captured_against_commit",
        "captured_against_bundle_sha256", "payload", "spec", "reason", "cases", "notes",
        "invoke", "setup", "setup_root", "workspace", "wire", "dispatch", "budget", "provenance",
        "runner",
        "expect",
    }
    undeclared = probe_shape - declared
    dead = declared - probe_shape
    if undeclared:
        print(f"self-test FAILED: the runner tolerates keys the schema does not declare "
              f"{sorted(undeclared)} — a manifest using them is invalid under the schema")
        return 1
    if dead:
        print(f"self-test FAILED: the schema declares keys the runner has no shape for "
              f"{sorted(dead)}")
        return 1
    # Nested drift counts too: `expect` sets additionalProperties:false and the wire driver reads
    # `expect.recalled_past_literal`, so an undeclared key there invalidates the manifest just as
    # surely as at the top level. Compare the object-valued keys the runner reads against their
    # declaration.
    nested_expected = {
        "expect": {"exit_code", "stdout", "stderr", "status", "content", "data",
                   "current_ask_in_last_request", "recalled_past_literal"},
        "runner": {"args", "stdin", "env"},
        "invoke": {"tool", "input"},
        "workspace": {"files"},
        "wire": {"prompt", "seed_prompt", "tool_name", "tool_args", "tool_rounds", "read_bytes",
                 "context_window", "final_text", "timeout_s"},
        "budget": {"prompt", "reply_text", "timeout_s", "max_calls"},
    }
    for key, used in nested_expected.items():
        sub = schema["properties"].get(key, {})
        if sub.get("additionalProperties", True) is not False:
            print(f"self-test FAILED: schema does not close `{key}` with additionalProperties:false")
            return 1
        declared_sub = set(sub.get("properties", {}))
        if declared_sub != used:
            print(f"self-test FAILED: nested drift in `{key}` — schema declares "
                  f"{sorted(declared_sub)}, the runner reads {sorted(used)}")
            return 1

    # --- cli-cases setup (#251): the multi-case driver must materialize a manifest `setup` tree
    # (JACK_CONFIG_DIR/HOME + cwd) exactly as the single-case driver does. The probe binary reads
    # a file from the scratch config home and one from the scratch cwd, so the case can only pass
    # if BOTH the tree and the env/cwd pointing at it are honoured. -----------------------------
    with tempfile.TemporaryDirectory() as tmp:
        tdir = Path(tmp)
        probe = tdir / "probe.sh"
        probe.write_text(
            "#!/bin/sh\n"
            "cat \"$JACK_CONFIG_DIR/probe.txt\" 2>/dev/null\n"      # from the scratch config home
            "cat probe-cwd.txt 2>/dev/null\n"                        # from the scratch cwd
        )
        probe.chmod(0o755)
        payload = tdir / "payload.json"
        payload.write_text(json.dumps(
            {"cases": [{"name": "probe", "args": [], "exit": 0, "stdout": "hello-setup\ncwd-ok\n"}]}
        ))
        base = {
            "name": "selftest-cli-cases-setup",
            "kind": "cli-cases",
            "status": "active",
            "source": "jack-internal",
            "captured_against_commit": "n/a (self-test)",
            "payload": "payload.json",
            "cases": {"probe": {"status": "active"}},
        }
        # validate_meta must accept a cli-cases manifest carrying `setup`.
        verr = validate_meta({**base, "setup": {"config_home": {"probe.txt": "hello-setup\n"}}})
        if verr:
            print(f"self-test FAILED: cli-cases `setup` rejected by validation: {verr}")
            return 1
        # WITH setup: the probe finds both files -> exactly one case passes.
        with_setup = {**base, "setup": {
            "config_home": {"probe.txt": "hello-setup\n"},
            "cwd": {"probe-cwd.txt": "cwd-ok\n"},
        }}
        fails, passed_n, _ = evaluate_cli_cases(with_setup, tdir / "with.meta.json", str(probe))
        if fails or passed_n != 1:
            print(f"self-test FAILED: cli-cases did not honour `setup`: fails={fails} passed={passed_n}")
            return 1
        # WITHOUT setup: the tree is absent, the probe reads nothing, the case MUST fail — proving
        # the pass above came from the setup tree and not from something already in the environment.
        fails2, passed2, _ = evaluate_cli_cases(base, tdir / "without.meta.json", str(probe))
        if passed2 or not fails2:
            print("self-test FAILED: cli-cases passed WITHOUT a setup tree (setup is not load-bearing)")
            return 1

    # --- setup `$CONFIG_HOME` placeholder: a `setup` file (here a JSON entry, as a real
    # `installed_plugins.json` would be) may embed `$CONFIG_HOME`; materialize_setup must
    # substitute the scratch config home before writing. The probe extracts the value and checks
    # the interpolated path names a real materialized file, so the case passes ONLY if
    # interpolation happened (a literal `$CONFIG_HOME/...` would not exist on disk). -----------
    with tempfile.TemporaryDirectory() as tmp:
        tdir = Path(tmp)
        probe = tdir / "probe.sh"
        probe.write_text(
            "#!/bin/sh\n"
            "p=$(sed -n 's/.*\"p\": \"\\([^\"]*\\)\".*/\\1/p' \"$JACK_CONFIG_DIR/ref.json\")\n"
            "if [ -f \"$p\" ]; then echo interp-ok; else echo \"interp-missing:$p\"; fi\n"
        )
        probe.chmod(0o755)
        payload = tdir / "payload.json"
        payload.write_text(json.dumps(
            {"cases": [{"name": "probe", "args": [], "exit": 0, "stdout": "interp-ok\n"}]}
        ))
        ph_meta = {
            "name": "selftest-setup-placeholder",
            "kind": "cli-cases",
            "status": "active",
            "source": "jack-internal",
            "captured_against_commit": "n/a (self-test)",
            "payload": "payload.json",
            "cases": {"probe": {"status": "active"}},
            "setup": {"config_home": {
                "ref.json": {"p": "$CONFIG_HOME/sub/leaf.txt"},
                "sub/leaf.txt": "leaf\n",
            }},
        }
        fails3, passed3, _ = evaluate_cli_cases(ph_meta, tdir / "ph.meta.json", str(probe))
        if fails3 or passed3 != 1:
            print(f"self-test FAILED: setup `$CONFIG_HOME` was not interpolated: fails={fails3}")
            return 1
    # --- tool `workspace` (§C.6): a mutating tool needs a private cwd. The stub binary answers
    # `--invoke-tool Write` the way the real one does (it names the file it "created" in $PWD),
    # and the fixture declares a workspace + the `workspace` normaliser. Three controls:
    #   1. WITH the workspace block the case PASSES (tree materialized, $WORKSPACE substituted,
    #      the process ran in the scratch root — proven because the stub echoes $PWD);
    #   2. the tree is written in the scratch root and NOT in the runner's cwd (nothing leaks);
    #   3. WITHOUT the `workspace` normaliser the SAME case FAILS — the pass came from the
    #      normaliser, not from an accidentally stable path.
    with tempfile.TemporaryDirectory() as tmp:
        tdir = Path(tmp)
        probe = tdir / "probe.sh"
        probe.write_text(
            "#!/bin/sh\n"
            # argv: --invoke-tool Write --input <json>. It WRITES, like the real tool, and reports
            # `ok` only if (a) the workspace's SEED file is visible in $PWD — proving the scratch
            # tree was materialized and is the process cwd — and (b) the write landed there.
            "if [ -f \"$PWD/seed.txt\" ] && printf 'x' > \"$PWD/notes.md\" 2>/dev/null; "
            "then st=ok; else st=error; fi\n"
            "printf '{\"tool\":\"Write\",\"status\":\"%s\",\"content\":\"File created successfully "
            "at: %s/notes.md\",\"data\":{\"filePath\":\"%s/notes.md\",\"type\":\"create\"}}' "
            "\"$st\" \"$PWD\" \"$PWD\"\n"
        )
        probe.chmod(0o755)
        ws_meta = {
            "name": "selftest-tool-workspace",
            "kind": "tool",
            "status": "active",
            "source": "jack-internal",
            "captured_against_commit": "n/a (self-test)",
            "workspace": {"files": {"seed.txt": "seed\n"}},
            "invoke": {"tool": "Write", "input": {"file_path": "$WORKSPACE/notes.md", "content": "x"}},
            "expect": {
                "status": "ok",
                "content": {
                    "compare": "exact",
                    "value": "File created successfully at: <WORKSPACE>/notes.md",
                    "normalise": ["workspace"],
                },
            },
        }
        if validate_meta(ws_meta):
            print(f"self-test FAILED: tool `workspace` rejected by validation: {validate_meta(ws_meta)}")
            return 1
        sentinel = Path(os.getcwd()) / "notes.md"
        leaked_before = sentinel.exists()
        ok_ws, why_ws = evaluate_tool(ws_meta, tdir / "ws.meta.json", str(probe))
        if not ok_ws:
            print(f"self-test FAILED: tool `workspace` case did not pass: {why_ws}")
            return 1
        if not leaked_before and sentinel.exists():
            print("self-test FAILED: tool `workspace` case wrote into the runner's cwd")
            return 1
        # control: same case, no `workspace` normaliser -> the raw mkdtemp path cannot match.
        no_norm = json.loads(json.dumps(ws_meta))
        del no_norm["expect"]["content"]["normalise"]
        ok_nn, why_nn = evaluate_tool(no_norm, tdir / "nn.meta.json", str(probe))
        if ok_nn:
            print("self-test FAILED: tool case passed without the `workspace` normaliser")
            return 1
        # control: `$WORKSPACE` with no tree must be rejected at validation, not silently passed.
        stripped = json.loads(json.dumps(ws_meta))
        del stripped["workspace"]
        if not validate_meta(stripped):
            print("self-test FAILED: `$WORKSPACE` without a `workspace` block was accepted")
            return 1

    # --- wire fold predicate (#407 slice 2): the vacuity guard keys on the request SHAPE, not on
    # the recalled block. Three controls — a folded turn is recognised; a turn that merely resends
    # the same history is NOT (the guard stays load-bearing); and a request whose only difference
    # is the per-request recall delta is NOT accepted as folded (an attachment is not history). ---
    sysmsg = {"role": "system", "content": "sys"}
    ask = {"role": "user", "content": "the live ask"}
    read1 = {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "1"}]}
    read2 = {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t2", "content": "2"}]}
    say1 = {"role": "assistant", "content": [{"type": "text", "text": "a"}]}
    say2 = {"role": "assistant", "content": [{"type": "text", "text": "b"}]}
    attach_a = {"role": "user", "content": [{"type": "text", "text": "<recalled-memory>\n- a\n</recalled-memory>"}]}
    attach_b = {"role": "user", "content": [{"type": "text", "text": "<mid-turn-recall>\n- b\n</mid-turn-recall>"}]}
    folded_requests = [
        {"messages": [sysmsg, ask, attach_a, read1, say1]},
        {"messages": [sysmsg, ask, read2, say2]},
    ]
    if not _fold_elided_history(folded_requests):
        print("self-test FAILED: the fold predicate missed a request that dropped an earlier read")
        return 1
    unfolded_requests = [
        {"messages": [sysmsg, ask, read1]},
        {"messages": [sysmsg, ask, read1, say1, read2]},
    ]
    if _fold_elided_history(unfolded_requests):
        print("self-test FAILED: the fold predicate accepted a turn that resent its whole history")
        return 1
    delta_only_requests = [
        {"messages": [sysmsg, ask, attach_a, read1]},
        {"messages": [sysmsg, ask, attach_b, read1]},
    ]
    if _fold_elided_history(delta_only_requests):
        print("self-test FAILED: a recall-block delta was mistaken for a fold")
        return 1

    print("self-test OK: matches pass, mismatches are caught, exact+normalisers behave, "
          "cli-cases honours setup + `$CONFIG_HOME`, tool cases honour `workspace`, "
          "the wire fold predicate is load-bearing, "
          "both reference identity forms validate while neither/half-pair are rejected, "
          "and meta.schema.json agrees with the runner's accepted keys")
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
        # `--list` previously printed a manifest's status after parsing its JSON and nothing more,
        # so a manifest could be listed as if it were fine while being invalid. The identity gate
        # in particular was unreachable this way: the lint could only be seen through a full run,
        # which needs a built binary. Listing now validates every manifest (validation is pure
        # JSON, no binary) and reports the EXACT rejection the suite would report. Exit 1 on any
        # malformed manifest so this is usable as a gate rather than as a hint.
        bad = 0
        for meta_path in discover(fixtures_dir):
            rel = _rel(meta_path, root)
            try:
                meta = load_meta(meta_path)
            except ValueError as exc:
                bad += 1
                print(f"  ERROR  {rel}: {exc}")
                continue
            errs = validate_meta(meta)
            if errs:
                bad += 1
                print(f"  INVALID  {rel}: " + "; ".join(errs))
            else:
                print(f"{meta.get('status', '?'):>7}  {rel}")
        if bad:
            print(f"== {bad} manifest(s) invalid ==", file=sys.stderr)
            return 1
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
