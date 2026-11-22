#!/usr/bin/env python3
"""Reading tool for one benchmark trial: where did the wall time go (#661).

Takes ONE trial directory holding two artefacts a real run leaves behind:

  * the captured stream  -- the `-p --output-format stream-json` frames (one JSON object per
    line): `tool_result` frames, `stop_gate_verdict` frames, and the terminal `result` frame.
  * the `--debug` file   -- `<rfc3339> [DEBUG] [#<n>] <message>` lines.

and prints a per-turn timeline plus a per-trial summary.

Standard library only. No network, no subprocess, no dependencies: it reads files.

## Every number states its source

Each reported figure carries, in brackets, the exact log line or frame field it was read from,
so a reader can go to the capture and check it.

The **request size** is the `request final_user chars=<n> user_blocks=<n> messages=<n>` line
(`agent.rs`: `log_final_user_block`). That is the only per-request size the run records: it
counts MESSAGES and the newest user block's characters, and there is **no per-request byte or
token count in any artefact** — `input_tokens` on the `assistant`/`result` frames is per call
and the `prompt too long:` line is emitted only on the retry that follows a rejection. So a
per-turn prompt-growth curve can be read from `messages=` and `chars=`, and a true token
curve cannot be read from a capture at all. That gap is stated rather than papered over.

Two of the figures are DERIVED rather than read:

  * model latency      = gap between the `request final_user ...` (or preceding anchor) debug
                         line and the following `model request status=...` line. The capture has
                         no request-start timer, so this gap is request assembly PLUS model time;
                         it is an upper bound on model time, not a stopwatch reading.
  * retry wait         = gap between the `model retry attempt n/N cause ...` line and the next
                         `model request status=...` line. That span is backoff PLUS the retried
                         call's own time; the log has no separate backoff timer.

Both are labelled on the line they appear on, and a request whose preceding line is a retry is
counted under retries rather than model time, so nothing is counted twice.

## Usage

    trial_timeline.py <trial-dir>          # finds stream + debug inside the directory
    trial_timeline.py --stream S --debug D # explicit paths
    trial_timeline.py --self-test          # the two fixture trials in fixtures/

A missing stream still reports the debug side (and says the tool-result classification is
unavailable) — a debug log on its own is enough to read model time, retries and tool wall time.
"""

import json
import os
import re
import sys
from datetime import datetime

# `2026-11-22T12:00:00.123Z [DEBUG] [#12] message` — debug.rs `line()`.
DEBUG_LINE = re.compile(r"^(\S+) \[DEBUG\] \[#(\d+)\] (.*)$")

# Tools that only look. A failed command followed by one of these is a read-only look.
READ_ONLY_TOOLS = {"Read", "Grep", "Glob", "WebFetch", "WebSearch", "NotebookRead"}

# A failure streak this long or longer is reported.
STREAK_MIN = 3


# --------------------------------------------------------------------------------------
# parsing
# --------------------------------------------------------------------------------------

def parse_ts(text):
    """Parse the sink's RFC3339 line stamp. Returns None when it is not a stamp."""
    t = text.strip()
    if t.endswith("Z"):
        t = t[:-1] + "+00:00"
    try:
        return datetime.fromisoformat(t)
    except ValueError:
        return None


def read_debug(path):
    """[(ts, seq, msg)] for every well-formed debug line, in file order."""
    out = []
    with open(path, "r", encoding="utf-8", errors="replace") as fh:
        for raw in fh:
            m = DEBUG_LINE.match(raw.rstrip("\n"))
            if not m:
                continue
            ts = parse_ts(m.group(1))
            if ts is None:
                continue
            out.append({"ts": ts, "seq": int(m.group(2)), "msg": m.group(3)})
    return out


def read_stream(path):
    """[(index, frame)] for every parseable JSON line. Malformed lines are skipped, not fatal."""
    out = []
    if not path or not os.path.exists(path):
        return out
    with open(path, "r", encoding="utf-8", errors="replace") as fh:
        for i, raw in enumerate(fh):
            line = raw.strip()
            if not line:
                continue
            try:
                obj = json.loads(line)
            except json.JSONDecodeError:
                continue
            if isinstance(obj, dict):
                out.append((i, obj))
    return out


def stream_calls(frames):
    """The tool calls the stream asked for, in order, from `assistant` frames' `tool_use` blocks."""
    calls = []
    for _, f in frames:
        if f.get("type") != "assistant":
            continue
        content = (f.get("message") or {}).get("content") or []
        for block in content:
            if block.get("type") == "tool_use":
                calls.append({
                    "id": block.get("id"),
                    "name": block.get("name"),
                    "input": block.get("input") or {},
                })
    return calls


def stream_results(frames):
    """{tool_use_id: frame} from the `tool_result` frames — the join key back to the call."""
    out = {}
    for _, f in frames:
        if f.get("type") == "tool_result" and f.get("tool_use_id"):
            out[f["tool_use_id"]] = f
    return out


def stream_text_only_turns(frames):
    """How many `assistant` frames carried text and no `tool_use` — the model saying it is done."""
    n = 0
    for _, f in frames:
        if f.get("type") != "assistant":
            continue
        content = (f.get("message") or {}).get("content") or []
        if content and all(b.get("type") == "text" for b in content):
            n += 1
    return n


def stream_result_frame(frames):
    for _, f in frames:
        if f.get("type") == "result":
            return f
    return None


def stream_stop_gate_events(frames):
    return [f for _, f in frames
            if f.get("type") == "system" and f.get("subtype") == "stop_gate_verdict"]


def stream_planner_events(frames):
    return [f for _, f in frames
            if f.get("type") == "system"
            and f.get("subtype") in ("planner_inference", "planner_stagnation")]


# --------------------------------------------------------------------------------------
# classification of what followed a failed tool result
# --------------------------------------------------------------------------------------

def classify_next(prev, nxt):
    """What the run did after the failed call `prev`.

    `nxt` is the following call, or None when the turn ended. The buckets are the ones the
    brief names; they are decided from the calls the STREAM recorded (`assistant` frame
    `tool_use` blocks: name + input), never from prose in a result.
    """
    if nxt is None:
        return "end_of_turn"
    if nxt["name"] == prev["name"] and nxt["input"] == prev["input"]:
        return "same_command_again"
    if nxt["name"] in READ_ONLY_TOOLS:
        return "read_only_look"
    if nxt["name"] == prev["name"]:
        return "changed_command"
    return "other_tool"


def failure_streaks(calls, results):
    """Runs of consecutive failed calls (>= STREAK_MIN), as (start_index, length)."""
    streaks, run_start = [], None
    for i, call in enumerate(calls):
        res = results.get(call["id"])
        failed = bool(res and res.get("is_error"))
        if failed and run_start is None:
            run_start = i
        elif not failed and run_start is not None:
            if i - run_start >= STREAK_MIN:
                streaks.append((run_start, i - run_start))
            run_start = None
    if run_start is not None and len(calls) - run_start >= STREAK_MIN:
        streaks.append((run_start, len(calls) - run_start))
    return streaks


# --------------------------------------------------------------------------------------
# the debug-side timeline
# --------------------------------------------------------------------------------------

def build_timeline(debug):
    """Per-turn rows from the debug log.

    Each row is {turn, offset_s, kind, text, src}. Anchors and the retry rule are the module
    doc's; the anchor is whichever of turn-start / request-final_user / tool-call / planner line
    came last, so a latency never spans more than one step.
    """
    # The stats dict is built BEFORE the no-debug early return, and returned WITH it. Returning a
    # bare `{}` made every downstream `stats[...]` read a KeyError, so a trial directory holding a
    # stream file but no debug file crashed instead of reporting what it could — the one case the
    # benchmark slice is most likely to hit if a run dies before the sink is written. An empty
    # timeline is a stated absence; a traceback is not.
    stats = {
        "turns": 0,
        "requests": 0,
        "latencies": [],      # seconds, non-retry
        "retry_waits": [],    # seconds
        "retries": 0,
        "tool_ms": [],        # milliseconds, from the debug tool-call lines
        "planner_inferences": 0,
        "first_end_of_turn_offset": None,
        "tool_by_id": {},     # call_id -> {duration_ms, outcome}
        "tools_per_turn": {},  # turn -> [(call_id, name, duration_ms, debug_outcome)]
    }
    if not debug:
        return [], stats
    t0 = debug[0]["ts"]
    rows, turn, anchor = [], 0, None
    pending_retry = None  # (ts, label) of the retry line awaiting its next request

    for row in debug:
        msg, ts = row["msg"], row["ts"]
        off = (ts - t0).total_seconds()
        kind, text, src = None, msg, None

        if msg.startswith("jack-turn: start"):
            turn += 1
            stats["turns"] += 1
            kind = "turn"
            anchor = ts
            src = "jack-turn: start"
        elif msg.startswith("request final_user"):
            kind = "request_size"
            anchor = ts
            src = "request final_user"
        elif msg.startswith("model request status="):
            stats["requests"] += 1
            kind = "request"
            if pending_retry is not None:
                wait = (ts - pending_retry[0]).total_seconds()
                stats["retry_waits"].append(wait)
                text = "%s  retry wait %.1fs (backoff+call)" % (msg, wait)
                pending_retry = None
            elif anchor is not None:
                lat = (ts - anchor).total_seconds()
                stats["latencies"].append(lat)
                text = "%s  latency %.1fs (gap from anchor)" % (msg, lat)
            src = "model request status="
            anchor = ts
        elif msg.startswith("model retry attempt"):
            stats["retries"] += 1
            kind = "retry"
            pending_retry = (ts, msg)
            anchor = ts
            src = "model retry attempt"
        elif msg.startswith("tool-call "):
            kind = "tool"
            m = re.search(r"duration_ms=(\d+)", msg)
            if m:
                stats["tool_ms"].append(int(m.group(1)))
            cid = re.search(r"call_id=(\S+)", msg)
            nm = re.search(r"name=(\S+)", msg)
            oc = re.search(r"outcome=(\w+)", msg)
            if cid:
                stats["tool_by_id"][cid.group(1)] = {
                    "duration_ms": int(m.group(1)) if m else None,
                    "outcome": oc.group(1) if oc else None,
                }
                stats["tools_per_turn"].setdefault(turn, []).append(
                    (cid.group(1), nm.group(1) if nm else "?", 
                     int(m.group(1)) if m else None,
                     oc.group(1) if oc else None))
            anchor = ts
            src = "tool-call ... duration_ms="
        elif msg.startswith("stop-gate:"):
            kind = "stop_gate"
            if stats["first_end_of_turn_offset"] is None:
                stats["first_end_of_turn_offset"] = off
            src = "stop-gate: axis="
        elif msg.startswith("jack-planner: inference"):
            kind = "planner"
            stats["planner_inferences"] += 1
            anchor = ts
            src = "jack-planner: inference"
        elif msg.startswith("jack-planner: stagnation"):
            kind = "planner"
            src = "jack-planner: stagnation"
        elif msg.startswith("jack-fold: folded"):
            kind = "fold"
            src = "jack-fold: folded"

        if kind is not None:
            rows.append({"turn": turn, "offset_s": off, "kind": kind,
                         "text": text, "src": src})
    return rows, stats


# --------------------------------------------------------------------------------------
# reports
# --------------------------------------------------------------------------------------

def fmt(x, nd=1):
    return "n/a" if x is None else "%.*f" % (nd, x)


def report(stream_path, debug_path):
    frames = read_stream(stream_path)
    debug = read_debug(debug_path) if debug_path else []

    calls = stream_calls(frames)
    results = stream_results(frames)
    result_frame = stream_result_frame(frames)
    planner_events = stream_planner_events(frames)
    text_only = stream_text_only_turns(frames)
    rows, stats = build_timeline(debug)

    print("== TRIAL ==")
    print("  stream: %s (%d frames)" % (stream_path or "(none)", len(frames)))
    print("  debug:  %s (%d lines)" % (debug_path or "(none)", len(debug)))
    print()

    # ---- per-turn timeline -----------------------------------------------------------
    print("-- PER-TURN TIMELINE --")
    if not rows:
        print("  (no debug lines: nothing to time)")
    for r in rows:
        if r["kind"] == "turn":
            print()
            print("TURN %d  [%.3fs]" % (r["turn"], r["offset_s"]))
        print("  [%8.3fs] %-13s %s" % (r["offset_s"], r["kind"], r["text"]))
    print()

    # ---- per-turn tools ---------------------------------------------------------------
    # The join is by `call_id`, never by position: the debug line carries it, and the
    # `tool_result` frame answers it. `is_error` comes from the FRAME (the only place a
    # structured failure flag exists); wall time comes from the debug line, which is the only
    # artefact with a duration at all.
    print("-- TOOLS PER TURN --")
    if not stats["tools_per_turn"]:
        print("  (no `tool-call` debug lines: no tool wall time to report)")
    else:
        hdr = "  %-5s %-10s %-14s %8s  %-6s %-6s" % (
            "turn", "call_id", "name", "wall_ms", "debug", "is_error")
        print(hdr)
        for t in sorted(stats["tools_per_turn"]):
            for cid, name, dur, oc in stats["tools_per_turn"][t]:
                frame = results.get(cid)
                is_err = "n/a" if frame is None else str(bool(frame.get("is_error"))).lower()
                print("  %-5d %-10s %-14s %8s  %-6s %-6s" % (
                    t, cid, name, "-" if dur is None else dur, oc or "-", is_err))
        print("  [debug `tool-call ... name= call_id= outcome= duration_ms=`; "
              "is_error from the matching `tool_result` frame]")
    print()

    # ---- per-trial summary -----------------------------------------------------------
    print("-- PER-TRIAL SUMMARY --")
    sourced = []

    turns, turns_src = None, "no turn data"
    if result_frame is not None and result_frame.get("num_turns") is not None:
        turns = result_frame["num_turns"]
        turns_src = "result frame num_turns"
    elif stats["turns"]:
        turns = stats["turns"]
        turns_src = "count of `jack-turn: start` lines"
    sourced.append(("turns", turns, turns_src))

    sec_model = sum(stats["latencies"]) if stats["latencies"] else None
    sourced.append(("seconds on the model", sec_model,
                    "sum of `model request status=` gaps (%d requests)" % len(stats["latencies"])))
    sec_tools = sum(stats["tool_ms"]) / 1000.0 if stats["tool_ms"] else None
    sourced.append(("seconds inside tools", sec_tools,
                    "sum of `tool-call ... duration_ms=` (%d calls)" % len(stats["tool_ms"])))
    # A debug file that parsed but logged no retries is a real zero, not an unmeasured value:
    # the sum over an empty set is 0. `None` is reserved for "no debug file to read at all",
    # the same absence-vs-zero rule the result frame's usage fields follow (#657).
    sec_retry = sum(stats["retry_waits"]) if debug else None
    sourced.append(("seconds burned in retries", sec_retry,
                    "sum of `model retry attempt` gaps (%d retries)" % stats["retries"]))

    after_first_end = None
    # This figure needs TWO artefacts from DIFFERENT files: the first `stop-gate:` line (debug) for
    # the end-of-turn offset, and the result frame (stream) for the run's total `duration_ms`.
    # Naming only the stop-gate half reports a cause that is false whenever the debug file HAS those
    # lines but no stream file was supplied — observed on a real 26 754-line debug file carrying 50
    # `stop-gate:` lines, which still printed "no `stop-gate:` line". A stated gap must name the
    # artefact actually absent, or it sends the reader to fix the wrong file.
    missing = []
    if stats["first_end_of_turn_offset"] is None:
        missing.append("no `stop-gate:` line in the debug file")
    if result_frame is None or result_frame.get("duration_ms") is None:
        missing.append("no result frame in the stream file")
    after_src = "n/a: %s" % (" and ".join(missing) or "internal error")
    if result_frame is not None and result_frame.get("duration_ms") is not None \
            and stats["first_end_of_turn_offset"] is not None:
        after_first_end = result_frame["duration_ms"] / 1000.0 - stats["first_end_of_turn_offset"]
        after_src = ("result frame duration_ms (%.1fs) minus the first `stop-gate:` line's offset "
                     "(%.1fs)" % (result_frame["duration_ms"] / 1000.0,
                                   stats["first_end_of_turn_offset"]))
    sourced.append(("seconds after the first end of turn", after_first_end, after_src))

    for label, value, src in sourced:
        shown = fmt(value) if isinstance(value, float) or value is None else str(value)
        print("  %-34s %10s   [%s]" % (label, shown, src))

    # ---- failures --------------------------------------------------------------------
    print()
    failures = [c for c in calls if (results.get(c["id"]) or {}).get("is_error")]
    counts = {"same_command_again": 0, "changed_command": 0, "read_only_look": 0,
              "other_tool": 0, "end_of_turn": 0}
    for i, call in enumerate(calls):
        if not (results.get(call["id"]) or {}).get("is_error"):
            continue
        nxt = calls[i + 1] if i + 1 < len(calls) else None
        counts[classify_next(call, nxt)] += 1

    print("  failed tool results                 %10d   [tool_result frames, is_error=true]"
          % len(failures))
    print("    followed by ... [next assistant frame's tool_use block: name + input]")
    for key in ("same_command_again", "changed_command", "read_only_look", "other_tool",
                "end_of_turn"):
        print("      %-30s %8d" % (key.replace("_", " "), counts[key]))

    streaks = failure_streaks(calls, results)
    print()
    print("  failure streaks >= %d               %10d   [consecutive tool_result frames, "
          "is_error=true]" % (STREAK_MIN, len(streaks)))
    for start, length in streaks:
        ids = ", ".join(str(calls[i]["id"]) for i in range(start, start + length))
        print("      %d failed calls starting at call #%d: %s" % (length, start + 1, ids))

    # ---- counts the frames carry ------------------------------------------------------
    print()
    print("  tool calls                          %10d   [assistant frames, tool_use blocks]"
          % len(calls))
    print("  planner inferences                  %10d   [%s]"
          % (stats["planner_inferences"] if stats["planner_inferences"] else len(planner_events),
             "`jack-planner: inference` lines"
             if stats["planner_inferences"] else "planner_inference frames"))
    print("  model requests                      %10d   [`model request status=` lines]"
          % stats["requests"])
    print("  model turns ending in text only     %10d   [assistant frames, text and no tool_use]"
          % text_only)

    if not frames:
        print()
        print("  NOTE: no stream file, so tool-result classification, the failure count and the")
        print("        frame-sourced turn count are unavailable. The debug side above is still")
        print("        complete for model time, retries and tool wall time.")

    return {
        "turns": turns,
        "tool_calls": len(calls),
        "failed_tool_results": len(failures),
        "classify": counts,
        "failure_streak_count": len(streaks),
        "longest_failure_streak": max((l for _, l in streaks), default=0),
        "retries": stats["retries"],
        "seconds_on_model": sec_model,
        "seconds_in_tools": sec_tools,
        "seconds_in_retries": sec_retry,
        "seconds_after_first_end_of_turn": after_first_end,
    }


# --------------------------------------------------------------------------------------
# trial-directory discovery and the self-test
# --------------------------------------------------------------------------------------

def find_in_dir(trial_dir):
    """The stream and debug files inside one trial directory, by extension and name."""
    stream = debug = None
    if not os.path.isdir(trial_dir):
        return stream, debug
    for name in sorted(os.listdir(trial_dir)):
        path = os.path.join(trial_dir, name)
        if not os.path.isfile(path):
            continue
        if name.endswith(".jsonl") and stream is None:
            stream = path
        elif ("debug" in name.lower() or name.endswith(".log")) and debug is None:
            debug = path
    return stream, debug


def self_test():
    """Run the two fixture trials and compare against the numbers written beside them."""
    here = os.path.dirname(os.path.abspath(__file__))
    fixtures = os.path.join(here, "fixtures")
    failures = 0
    print("self-test: %s" % fixtures)
    for name in ("trial-a", "trial-b"):
        trial = os.path.join(fixtures, name)
        with open(os.path.join(trial, "expected.json"), encoding="utf-8") as fh:
            expected = json.load(fh)
        print("\n--- %s ---" % name)
        got = report(os.path.join(trial, "stream.jsonl"),
                     os.path.join(trial, "debug.log"))

        for key, want in expected.items():
            if key == "classify":
                for sub, sub_want in want.items():
                    have = got["classify"].get(sub)
                    ok = have == sub_want
                    print("  %-32s %-8s got=%s want=%s" % (
                        "classify." + sub, "ok" if ok else "MISMATCH", have, sub_want))
                    failures += 0 if ok else 1
                continue
            have = got.get(key)
            if isinstance(want, float) or isinstance(have, float):
                ok = have is not None and abs(have - want) <= 0.05
            else:
                ok = have == want
            print("  %-32s %-8s got=%s want=%s" % (
                key, "ok" if ok else "MISMATCH", have, want))
            failures += 0 if ok else 1

    print()
    if failures:
        print("SELF-TEST FAILED: %d mismatch(es)" % failures)
        return 1
    print("SELF-TEST PASSED")
    return 0


def main(argv):
    if "--self-test" in argv:
        return self_test()
    stream = debug = None
    trial_dir = None
    i = 1
    while i < len(argv):
        if argv[i] == "--stream":
            stream = argv[i + 1]
            i += 2
        elif argv[i] == "--debug":
            debug = argv[i + 1]
            i += 2
        else:
            trial_dir = argv[i]
            i += 1
    if trial_dir:
        found_stream, found_debug = find_in_dir(trial_dir)
        stream = stream or found_stream
        debug = debug or found_debug
    if not stream and not debug:
        print("usage: trial_timeline.py <trial-dir> | --stream S --debug D | --self-test",
              file=sys.stderr)
        return 2
    if not debug:
        print("trial_timeline: no debug file found; timings unavailable", file=sys.stderr)
    report(stream, debug)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
