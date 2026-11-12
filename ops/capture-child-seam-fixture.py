#!/usr/bin/env python3
"""Build `conformance/fixtures/hooks/child-seam-sequence.json` FROM the observation (#283).

Why this exists: that fixture used to be hand-authored from a transcription of a test's
assertions. The supervisor's standing rule is that evidence fixtures are never hand-edited, so
the observation now flows through a pipeline the repo can re-run:

  witness test  --writes-->  artifacts/child-seam/{firing.log,control.log}  --this script-->  fixture

`firing.log` is the RAW text of `<cwd>/hooks.log` — literally the JSON lines the two hook children
appended to their stdin-to-file command, copied out by the test before the control arm recreates
the temp directory. `control.log` is what the control arm produced, which is mostly an ABSENCE
(no `hooks.log` at all) and therefore cannot be inferred from the firing arm; a generator that
only saw the firing arm could invent the control half.

Everything this script cannot derive from the capture it REFUSES to write, rather than emitting a
fixture with an invented value. The `observed_from` block is supplied by the caller from the job
that produced the artifact — this script cannot know its own pipeline id.

Usage:
  python3 ops/capture-child-seam-fixture.py \\
      --capture-dir artifacts/child-seam \\
      --sha <40-hex head that produced the artifact> \\
      --pipeline 1234 --job 5678 --job-name test \\
      --job-status success --job-started <iso> --job-finished <iso> \\
      --trace-line '<the witness test's PASS line>' \\
      --out conformance/fixtures/hooks/child-seam-sequence.json
"""

import argparse
import json
import pathlib
import re
import sys

TEST_NAME = "hooks::tests::a_real_turn_fires_pre_and_post_tool_use_at_the_child_seam"


def fail(message):
    print(f"capture-child-seam-fixture: REFUSING: {message}", file=sys.stderr)
    raise SystemExit(1)


def read_records(path):
    """The child lines, one JSON object per line — the observation itself."""
    try:
        raw = path.read_text()
    except FileNotFoundError:
        # A missing capture is information: the witness test did not reach its end. Building a
        # fixture from nothing is exactly the hand-authoring this script replaces.
        fail(f"no capture at {path} — the witness test did not write it")
    lines = [line for line in raw.splitlines() if line.strip()]
    if not lines:
        fail(f"{path} is empty — the witness test wrote no child output")
    records = []
    for index, line in enumerate(lines):
        try:
            record = json.loads(line)
        except json.JSONDecodeError as exc:
            fail(f"{path} line {index} is not one JSON payload: {exc}")
        if not isinstance(record, dict):
            fail(f"{path} line {index} is {type(record).__name__}, not a JSON object")
        records.append(record)
    return records


def read_control(path):
    """The control arm's own evidence, as `key=value` lines the test wrote."""
    try:
        raw = path.read_text()
    except FileNotFoundError:
        fail(f"no control-arm capture at {path} — the control half cannot be inferred")
    evidence = {}
    for line in raw.splitlines():
        if not line.strip():
            continue
        key, sep, value = line.partition("=")
        if not sep:
            fail(f"{path}: {line!r} is not a key=value line")
        evidence[key.strip()] = value.strip()
    missing = {"hook_log_exists", "tool_marker_written", "tool_ran"} - set(evidence)
    if missing:
        fail(f"{path} is missing {sorted(missing)}")
    return evidence


def require(condition, message):
    if not condition:
        fail(message)


def cite(root, rel, needle, fallback, sha):
    """`<rel>:<line> @ <sha>` when the needle is unambiguous, else `<rel> (<fallback>) @ <sha>`.

    The fixture cites source lines, and a citation this script cannot verify would be an invented
    one. So a line number is written ONLY when exactly one line in the tree matches. An ambiguous
    or missing match degrades to a description rather than a guess — the capture must not fail
    because a needle stopped being unique, and it must not fabricate a number either.
    """
    path = root / rel
    try:
        lines = path.read_text().splitlines()
    except FileNotFoundError:
        return f"{rel} ({fallback}) @ {sha}"
    hits = [index + 1 for index, line in enumerate(lines) if needle in line]
    if len(hits) == 1:
        return f"{rel}:{hits[0]} @ {sha}"
    return f"{rel} ({fallback}) @ {sha}"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--capture-dir", required=True)
    parser.add_argument("--sha", required=True)
    parser.add_argument("--pipeline", required=True, type=int)
    parser.add_argument("--pipeline-ref", required=True)
    parser.add_argument("--job", required=True, type=int)
    parser.add_argument("--job-name", required=True)
    parser.add_argument("--job-status", required=True)
    parser.add_argument("--job-started", required=True)
    parser.add_argument("--job-finished", required=True)
    parser.add_argument("--trace-line", required=True)
    parser.add_argument("--out", required=True)
    args = parser.parse_args()

    # Every sha-ish anchor in the fixture must name the head that produced the capture, so a
    # fixture whose observation and citations disagree cannot be written.
    require(
        re.fullmatch(r"[0-9a-f]{40}", args.sha) is not None,
        f"--sha must be a full 40-hex commit id, got {args.sha!r}",
    )
    require(
        TEST_NAME in args.trace_line,
        f"--trace-line does not name {TEST_NAME}: {args.trace_line!r}",
    )

    capture = pathlib.Path(args.capture_dir)
    # `ops/` sits at the repo root, so citations resolve against the tree this script ships in.
    root = pathlib.Path(__file__).resolve().parent.parent
    records = read_records(capture / "firing.log")
    control = read_control(capture / "control.log")

    # --- the firing arm, checked against what the spec claims the sequence is ----------------
    require(len(records) == 2, f"expected exactly 2 child records, got {len(records)}")
    pre, post = records
    require(
        pre.get("hook_event_name") == "PreToolUse",
        f"record 0 is {pre.get('hook_event_name')!r}, not 'PreToolUse'",
    )
    require(
        post.get("hook_event_name") == "PostToolUse",
        f"record 1 is {post.get('hook_event_name')!r}, not 'PostToolUse'",
    )
    require(
        "tool_response" not in pre,
        "PreToolUse carries a tool_response; the event fires before dispatch",
    )
    require("tool_response" in post, "PostToolUse carries no tool_response")
    # #283's whole point: the emitted value is the structured object, not the content string.
    require(
        isinstance(post["tool_response"], dict),
        f"PostToolUse.tool_response is {type(post['tool_response']).__name__} "
        f"({post['tool_response']!r}), not the structured outcome object",
    )

    common = ["session_id", "transcript_path", "cwd", "hook_event_name"]
    for record in records:
        missing = [field for field in common if field not in record]
        require(not missing, f"{record['hook_event_name']} is missing {missing}")

    def extras(record):
        return sorted(key for key in record if key not in common)

    pre_extra, post_extra = extras(pre), extras(post)
    require(
        "tool_response" not in pre_extra,
        "PreToolUse's extra fields must not include tool_response",
    )

    # --- the control arm: mostly an absence, so it is checked, not assumed --------------------
    require(
        control["hook_log_exists"] == "false",
        "the control arm wrote a hooks.log — an unconfigured event ran a hook",
    )
    require(
        control["tool_marker_written"] == "true",
        "the control arm never wrote its marker — it did not reach the same dispatch point",
    )
    require(
        control["tool_ran"] == "true",
        "the control arm's turn did not execute its tool",
    )

    values = {
        "session_id": pre["session_id"],
        "permission_mode": pre.get("permission_mode"),
        "tool_name": pre.get("tool_name"),
        "tool_input": pre.get("tool_input"),
        "tool_use_id": pre.get("tool_use_id"),
        "tool_response": post["tool_response"],
    }
    # The two events describe the SAME call: a differing id or name would mean the seam paired
    # the result with the wrong call, which no fixture should record as if it were fine.
    for field in ("session_id", "permission_mode", "tool_name", "tool_input", "tool_use_id"):
        require(
            pre.get(field) == post.get(field),
            f"{field} differs between PreToolUse and PostToolUse — the seam mispaired the call",
        )

    cwd = pre["cwd"]
    # `temp_dir` names the turn's directory `jack-256-tool-hooks-<tag>-<pid>`, so the pid is the
    # trailing `-<digits>`. Substituting it keeps a fixture from naming the pid of the runner that
    # happened to produce it, while leaving every other byte of the path as observed.
    stub_cwd = re.sub(r"-\d+$", "-<pid>", cwd)
    hooks_rs = "crates/jack-core/src/hooks.rs"
    turn_rs = "crates/jack-cli/src/turn.rs"
    fixture = {
        "kind": "observed-event-sequence",
        "issue": "#256 (slice 3); regenerated by script for #283",
        "spec": "docs/spec/hooks/dispatch-seam.md",
        "provenance": "docs/provenance/hooks/256-turn-events.md",
        "observed_at_sha": args.sha,
        "observed_from": {
            "pipeline": args.pipeline,
            "pipeline_ref": args.pipeline_ref,
            "job": args.job,
            "job_name": args.job_name,
            "job_status": args.job_status,
            "job_started_at": args.job_started,
            "job_finished_at": args.job_finished,
            "test": TEST_NAME,
            "trace_line": args.trace_line,
        },
        "capture_class": "artifact-generated",
        "capture_note": (
            "GENERATED by ops/capture-child-seam-fixture.py from the `test` job's "
            "`artifacts/child-seam/` artifact: `firing.log` is the raw text of the turn's "
            "<cwd>/hooks.log (the JSON lines the hook children appended), and `control.log` is "
            "what the control arm produced. The witness test writes both when "
            "JACK_CHILD_SEAM_CAPTURE is set, which the `test` job sets. Not hand-authored: to "
            "change this file, re-run the script against a fresh artifact."
        ),
        "seam": {
            "observer": "jack_core::hooks::HookTurnObserver",
            "armed_at": cite(
                root, turn_rs, "HookTurnObserver::new(", "observer construction", args.sha
            ),
            "callbacks": [
                "TurnObserver::tool_call -> SubagentHookSeam::pre_tool_use ("
                + cite(root, hooks_rs, "pub fn pre_tool_use(", "pre_tool_use", args.sha)
                + ")",
                "TurnObserver::tool_result -> SubagentHookSeam::post_tool_use ("
                + cite(root, hooks_rs, "pub fn post_tool_use(", "post_tool_use", args.sha)
                + ")",
            ],
            "post_repeats_name_and_input": "remembered from tool_call, keyed by call_id",
            "unmatched_tool_result": (
                "emits nothing ("
                + cite(
                    root,
                    hooks_rs,
                    "self.calls.lock_ok().remove(call_id)",
                    "the `tool_result` early return",
                    args.sha,
                )
                + ")"
            ),
        },
        "stub_paths": {
            "cwd": stub_cwd,
            "hook_log": stub_cwd + "/hooks.log",
            "tool_marker": stub_cwd + "/tool-ran",
            "append_command": (
                "printf '%s\\n' \"$(cat)\" >> '" + stub_cwd + "/hooks.log'"
            ),
            "one_line_per_child": True,
        },
        "firing_arm": {
            "configured_events": ["PreToolUse", "PostToolUse"],
            "record_count": len(records),
            "sequence": [
                {
                    "index": 0,
                    "event": "PreToolUse",
                    "written_before_tool_marker": True,
                    "carries_tool_response": False,
                },
                {
                    "index": 1,
                    "event": "PostToolUse",
                    "written_after_tool_marker": True,
                    "carries_tool_response": True,
                },
            ],
            "common_fields": common,
            "pre_extra_fields": pre_extra,
            "post_extra_fields": post_extra,
            "payload_values": values,
        },
        "ordering_witness": {
            "mechanism": (
                "the stub tool runner polls hooks.log until a PreToolUse line is on disk, then "
                "writes <cwd>/tool-ran, then returns; PostToolUse is emitted only when tool_result "
                "arrives after that return"
            ),
            "assertions": [
                "records.len() == 2 ("
                + cite(root, hooks_rs, "records.len(),", "the record-count assertion", args.sha)
                + ")",
                "records[0].hook_event_name == \"PreToolUse\" ("
                + cite(
                    root,
                    hooks_rs,
                    'records[0]["hook_event_name"]',
                    "the index-0 event assertion",
                    args.sha,
                )
                + ")",
                "records[1].hook_event_name == \"PostToolUse\" ("
                + cite(
                    root,
                    hooks_rs,
                    'records[1]["hook_event_name"]',
                    "the index-1 event assertion",
                    args.sha,
                )
                + ")",
                "<cwd>/tool-ran exists ("
                + cite(
                    root,
                    hooks_rs,
                    "fired.tool_marker.exists()",
                    "the marker assertion",
                    args.sha,
                )
                + ")",
            ],
            "determinable": True,
            "record_timestamps_captured": False,
        },
        "control_arm": {
            "configured_events": ["Stop"],
            "same_turn": True,
            "same_hook_log_path": stub_cwd + "/hooks.log",
            "tool_executed": control["tool_ran"] == "true",
            "tool_marker_written": control["tool_marker_written"] == "true",
            "hook_log_exists": control["hook_log_exists"] == "true",
            "assertions": [
                "control reaches EndTurn, tool runs, marker exists ("
                + cite(
                    root,
                    hooks_rs,
                    # The assertion's own message, not the expression: `control.tool_marker.exists()`
                    # is evaluated twice (assertion, then the capture writer below), but this string
                    # occurs once, and it sits inside the assert whose subject this citation names.
                    "the control turn must reach the same post-dispatch point",
                    "the control marker assertion",
                    args.sha,
                )
                + ")",
                "!control.hook_log.exists() — no PreToolUse and no PostToolUse line, no child at "
                "all ("
                + cite(
                    root,
                    hooks_rs,
                    "!control.hook_log.exists()",
                    "the control absence assertion",
                    args.sha,
                )
                + ")",
            ],
        },
    }

    out = __import__("pathlib").Path(args.out)
    out.write_text(json.dumps(fixture, indent=2) + "\n")
    print(f"wrote {out} from {capture} (observed at {args.sha[:8]})")


if __name__ == "__main__":
    main()
