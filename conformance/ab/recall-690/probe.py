#!/usr/bin/env python3
"""#690 recall-volume probe: how much of the managed SAGE node a turn actually asks for.

The operator's laptop burns ~0.7 CPU cores because Jack's CLI lanes send the managed
memory node hundreds-to-thousands of hybrid recalls an hour, at 1.2-2 s each. This probe
answers three questions from CAPTURED OUTPUT (never from a claim):

  1. how many hybrid recall calls one agent turn makes,
  2. how many it makes per tool step,
  3. what one call costs, measured on the node side.

Two independent evidence sources, deliberately kept apart:

  A. CLIENT-SIDE (`--debug` log): `jack-turn: start` delimits a turn, `jack-sage-recall:`
     is the existing #436 S1b lane line ("<status> via <mode>"), `tool-round:complete`
     delimits a tool step, and `jack-midturn: appended ... ids=<csv>` carries the record
     ids actually injected, IN ORDER. That last one is the "what reaches the model" pin:
     a dedupe change that alters which records a turn sees moves those ids.

  B. NODE-SIDE (`sage-gui.log`): one JSON line per request with path, status and
     duration in ms. This is the honest per-call cost, because it is timed by the node
     that does the work, not by the client that waits.

Subcommands:

    probe.py measure --debug-dir DIR [--node-log FILE] [--json OUT]
    probe.py pin     --debug-dir DIR --out baseline.json
    probe.py diff    --baseline FILE --candidate FILE

`measure` prints the counts that go in the report. `pin` freezes the record ids/order a
fixed turn corpus produced, so a sibling's dedupe lever can be diffed against it instead
of argued about. `diff` is that comparison and exits non-zero on any drift.

Reading only: this script never calls the node, never starts Jack, and writes nothing
unless `--json`/`--out` is given.
"""

import argparse
import collections
import glob
import hashlib
import json
import os
import re
import sys

TURN_START = "jack-turn: start"
RECALL_LINE = "jack-sage-recall:"
DECISIONS_REFRESH = "jack-sage-decisions: refresh"
TOOL_ROUND = "tool-round:complete"
MIDTURN_APPENDED = "jack-midturn: appended"
MIDTURN_BUILT = "jack-midturn: built"

_LANE_RE = re.compile(r"via (\w+)")
_IDS_RE = re.compile(r"ids=([0-9a-f:,\-]*)")
_ITEMS_RE = re.compile(r"items=(\d+)")


def _pct(values, p):
    """Nearest-rank percentile over a non-empty list."""
    v = sorted(values)
    if not v:
        return 0.0
    k = (len(v) - 1) * p / 100.0
    f = int(k)
    if f == k:
        return float(v[f])
    return v[f] * (1 - (k - f)) + v[min(f + 1, len(v) - 1)] * (k - f)


def _summary(values):
    if not values:
        return {"n": 0}
    return {
        "n": len(values),
        "min": min(values),
        "p50": round(_pct(values, 50), 2),
        "p90": round(_pct(values, 90), 2),
        "p99": round(_pct(values, 99), 2),
        "max": max(values),
        "mean": round(sum(values) / len(values), 3),
        "zero": sum(1 for x in values if x == 0),
    }


def read_debug_lines(debug_dir):
    for path in sorted(glob.glob(os.path.join(debug_dir, "*.txt"))):
        try:
            with open(path, encoding="utf-8", errors="replace") as handle:
                yield path, handle.read().splitlines()
        except OSError:
            continue


def measure_debug(debug_dir):
    """Per-turn and per-tool-step recall counts, plus the lane mix, from `--debug` logs."""
    per_turn, per_step, per_file = [], [], []
    lanes = collections.Counter()
    totals = collections.Counter()
    turns = 0
    files = 0

    for path, lines in read_debug_lines(debug_dir):
        cur_turn = 0
        cur_step = 0
        saw_turn = False
        file_recalls = 0
        for line in lines:
            if TURN_START in line:
                if saw_turn:
                    per_turn.append(cur_turn)
                    turns += 1
                cur_turn = 0
                saw_turn = True
            elif RECALL_LINE in line:
                cur_turn += 1
                cur_step += 1
                file_recalls += 1
                totals["recall_lines"] += 1
                match = _LANE_RE.search(line)
                if match:
                    lanes[match.group(1)] += 1
            elif TOOL_ROUND in line:
                per_step.append(cur_step)
                cur_step = 0
                totals["tool_steps"] += 1
            elif DECISIONS_REFRESH in line:
                totals["decisions_refresh"] += 1
            elif MIDTURN_APPENDED in line:
                totals["midturn_appended"] += 1
        if saw_turn:
            per_turn.append(cur_turn)
            turns += 1
            files += 1
            per_file.append(file_recalls)

    return {
        "debug_dir": os.path.abspath(debug_dir),
        "files_with_turn_boundaries": files,
        "turns": turns,
        "recalls_per_turn": _summary(per_turn),
        "recalls_per_tool_step": _summary(per_step),
        "recalls_per_session_file": _summary(per_file),
        "lane_mix": dict(lanes),
        "totals": dict(totals),
    }


def measure_node(node_log):
    """Per-call cost and call rate, from the node's own request ledger."""
    by_path = collections.Counter()
    durations = collections.defaultdict(list)
    hours = collections.Counter()
    first = last = None

    with open(node_log, encoding="utf-8", errors="replace") as handle:
        for line in handle:
            if '"method"' not in line and '"path"' not in line:
                continue
            start = line.find("{")
            if start < 0:
                continue
            try:
                rec = json.loads(line[start:])
            except ValueError:
                continue
            path = rec.get("path")
            if not path:
                continue
            key = (rec.get("method"), path, rec.get("status"))
            by_path[key] += 1
            if path == "/v1/memory/hybrid":
                duration = rec.get("duration")
                if isinstance(duration, (int, float)):
                    durations[key].append(float(duration))
                stamp = rec.get("time", "")
                if stamp:
                    hours[stamp[:13]] += 1
                    if first is None or stamp < first:
                        first = stamp
                    if last is None or stamp > last:
                        last = stamp

    costs = {}
    for key, values in durations.items():
        if not values:
            continue
        costs["%s %s %s" % key] = _summary(values)

    return {
        "node_log": os.path.abspath(node_log),
        "requests": {
            "%s %s %s" % key: count for key, count in by_path.most_common()
        },
        "per_call_cost_ms": costs,
        "hybrid_window": {"first_hour": first, "last_hour": last},
        "hybrid_per_active_hour": _summary(
            [c for c in hours.values() if c > 0]
        ),
    }


def pin(debug_dir):
    """Freeze, per turn, the ordered set of record ids that turn actually injected.

    The invariant this pins is deliberately NOT the injection COUNT. A correct dedupe
    lever is supposed to lower the count, so a pin over raw injections would red the
    change it is meant to bless. What must not move is which records reach the model and
    in what order — so each turn is reduced to its first-appearance-unique id sequence
    and digested. Volume is recorded separately (`injections`), as the before/after number.

    A per-turn digest keeps the artifact small (thousands of short lines, not 200k ids).
    """
    digests = {}
    injections = 0
    injected_ids = 0
    distinct_ids = 0
    orphan_injections = 0
    turns_seen = 0
    files_seen = 0
    bytes_seen = 0

    for path, lines in read_debug_lines(debug_dir):
        files_seen += 1
        bytes_seen += sum(len(line) + 1 for line in lines)
        name = os.path.basename(path)
        turn = -1
        seen = set()
        order = []
        # Per-turn injected-id count. It MUST be flushed with `order`, not accumulated
        # globally: 56 capture files carry `appended` lines with no `jack-turn: start`
        # (an older binary), and counting their ids into the numerator while their turns
        # never flush gave a 5.37% "repeat rate" where the turn-scoped rate is 0.23%.
        cur_injected = 0

        def _flush():
            nonlocal distinct_ids, injected_ids
            if turn < 0:
                return
            injected_ids += cur_injected
            if not order:
                return
            digest = hashlib.sha256("\n".join(order).encode("utf-8")).hexdigest()
            distinct_ids += len(order)
            digests["%s\t%d" % (name, turn)] = {
                "unique_ids": len(order),
                "digest": digest,
            }

        for line in lines:
            if TURN_START in line:
                _flush()
                turn += 1
                turns_seen += 1
                order = []
                seen = set()
                cur_injected = 0
            elif MIDTURN_APPENDED in line:
                # `appended` is what reached the model; `built` is only what recall found.
                injections += 1
                ids = _IDS_RE.search(line)
                if not ids or not ids.group(1):
                    continue
                for memory_id in ids.group(1).split(","):
                    if not memory_id:
                        continue
                    if turn < 0:
                        orphan_injections += 1
                    else:
                        cur_injected += 1
                    if memory_id not in seen:
                        seen.add(memory_id)
                        order.append(memory_id)
        _flush()

    repeats = injected_ids - distinct_ids
    return {
        "kind": "jack-690-recall-pin",
        "version": 2,
        "debug_dir": os.path.abspath(debug_dir),
        # The debug dir is LIVE: a running Jack appends to it, so two pins taken minutes
        # apart are over different turn corpora and their digests are not comparable.
        # `capture` names the snapshot so a diff can refuse to compare unlike captures.
        "capture": {
            "files": files_seen,
            "bytes": bytes_seen,
            "turns": turns_seen,
        },
        "turns": turns_seen,
        "injections": injections,
        "injected_ids_in_turns": injected_ids,
        "distinct_ids_per_turn": distinct_ids,
        "repeat_ids": repeats,
        "repeat_pct": (
            round(repeats * 100.0 / injected_ids, 2) if injected_ids else 0.0
        ),
        "orphan_injected_ids_no_turn_boundary": orphan_injections,
        "digests": digests,
    }


def diff(baseline_path, candidate_path):
    with open(baseline_path, encoding="utf-8") as handle:
        base = json.load(handle)
    with open(candidate_path, encoding="utf-8") as handle:
        cand = json.load(handle)

    base_map = base.get("digests", {})
    cand_map = cand.get("digests", {})

    missing = sorted(set(base_map) - set(cand_map))
    added = sorted(set(cand_map) - set(base_map))
    drifted = []
    for key in sorted(set(base_map) & set(cand_map)):
        if base_map[key]["digest"] != cand_map[key]["digest"]:
            drifted.append(
                {
                    "turn": key,
                    "before_unique_ids": base_map[key]["unique_ids"],
                    "after_unique_ids": cand_map[key]["unique_ids"],
                }
            )

    result = {
        "baseline": os.path.abspath(baseline_path),
        "candidate": os.path.abspath(candidate_path),
        "turns_baseline": base.get("turns"),
        "turns_candidate": cand.get("turns"),
        "injections_baseline": base.get("injections"),
        "injections_candidate": cand.get("injections"),
        "missing": len(missing),
        "added": len(added),
        "record_set_drift": len(drifted),
        "unchanged": len(base_map) - len(missing) - len(drifted),
        "drift_examples": drifted[:5],
        "missing_examples": missing[:5],
        "added_examples": added[:5],
    }
    # A dedupe lever is allowed to reduce INJECTIONS (`injections_*` above). It is not
    # allowed to change WHICH records a turn sees, or their order.
    result["verdict"] = (
        "UNCHANGED"
        if not missing and not added and not drifted
        else "DRIFT"
    )
    return result


def _print_measure(payload):
    debug = payload.get("debug")
    node = payload.get("node")
    if debug:
        rt = debug["recalls_per_turn"]
        rs = debug["recalls_per_tool_step"]
        print("== client side: %s ==" % debug["debug_dir"])
        print("files with turn boundaries: %s   turns: %s"
              % (debug["files_with_turn_boundaries"], debug["turns"]))
        print("recalls PER TURN       : n=%s p50=%s p90=%s p99=%s mean=%s max=%s zero=%s"
              % (rt.get("n"), rt.get("p50"), rt.get("p90"), rt.get("p99"),
                 rt.get("mean"), rt.get("max"), rt.get("zero")))
        print("recalls PER TOOL STEP  : n=%s p50=%s p90=%s p99=%s mean=%s max=%s"
              % (rs.get("n"), rs.get("p50"), rs.get("p90"), rs.get("p99"),
                 rs.get("mean"), rs.get("max")))
        print("lane mix (which lane served each call): %s" % debug["lane_mix"])
        print("totals: %s" % debug["totals"])
    if node:
        print("== node side: %s ==" % node["node_log"])
        for key, stats in node["per_call_cost_ms"].items():
            print("cost %-28s n=%-7s p50=%-8s p90=%-8s p99=%-8s mean=%s ms"
                  % (key, stats.get("n"), stats.get("p50"), stats.get("p90"),
                     stats.get("p99"), stats.get("mean")))
        window = node["hybrid_window"]
        print("hybrid traffic window: %s -> %s" % (window["first_hour"], window["last_hour"]))
        rate = node["hybrid_per_active_hour"]
        print("hybrid POSTs per ACTIVE hour: n=%s p50=%s p90=%s max=%s"
              % (rate.get("n"), rate.get("p50"), rate.get("p90"), rate.get("max")))
        top = list(node["requests"].items())[:4]
        print("top routes: %s" % (top,))


def main(argv=None):
    parser = argparse.ArgumentParser(description="#690 recall-volume probe")
    sub = parser.add_subparsers(dest="cmd", required=True)

    m = sub.add_parser("measure", help="count recalls per turn / per tool step")
    m.add_argument("--debug-dir", required=True)
    m.add_argument("--node-log")
    m.add_argument("--json")

    p = sub.add_parser("pin", help="freeze the record ids a turn corpus injected")
    p.add_argument("--debug-dir", required=True)
    p.add_argument("--out", required=True)

    d = sub.add_parser("diff", help="compare a pin against a candidate pin")
    d.add_argument("--baseline", required=True)
    d.add_argument("--candidate", required=True)

    args = parser.parse_args(argv)

    if args.cmd == "measure":
        payload = {"debug": measure_debug(args.debug_dir)}
        if args.node_log:
            payload["node"] = measure_node(args.node_log)
        _print_measure(payload)
        if args.json:
            with open(args.json, "w", encoding="utf-8") as handle:
                json.dump(payload, handle, indent=2, sort_keys=True)
                handle.write("\n")
            print("\nwrote %s" % args.json)
        return 0

    if args.cmd == "pin":
        pinned = pin(args.debug_dir)
        with open(args.out, "w", encoding="utf-8") as handle:
            json.dump(pinned, handle, indent=2, sort_keys=True)
            handle.write("\n")
        print("pinned %s turns (%s injections) from %s -> %s"
              % (pinned["turns"], pinned["injections"], pinned["debug_dir"], args.out))
        return 0

    result = diff(args.baseline, args.candidate)
    print(json.dumps(result, indent=2, sort_keys=True))
    return 0 if result["verdict"] == "UNCHANGED" else 1


if __name__ == "__main__":
    sys.exit(main())
