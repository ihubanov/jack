#!/usr/bin/env python3
"""#699 stage-1 activation witness — did the prefetch reach the wire, and what did it save?

    witness.py check  --arm control|treatment DIR [DIR ...]
    witness.py check  --arm treatment --prefix jack-memory-prefetch: --json OUT DIR
    witness.py wsum   DIR [DIR ...]

Reads CAPTURED TRIAL OUTPUT ONLY. It never starts Jack, never calls a node, and writes
nothing unless `--json` is given. Same discipline as conformance/ab/recall-690/probe.py.

## Why this is a separate gate from the pass read-out

§3's activation gate: *an arm that never fired is INCONCLUSIVE, never a win.* Two defects on
record make that a rule rather than a formality:

* **#640** — `Agent::with_reasoning` had no production caller, so `JACK_REASONING_AGENT=1`
  armed nothing and every arm of a recovery A/B collapsed to "agent off" while looking like
  an experiment (`crates/jack-cli/tests/reasoning_agent_wiring_640.rs` documents it).
* **#549** — Δ=+0.0000, CI [−0.2692, +0.3077] on a fixture that was AT CEILING. A treatment
  at ceiling is unmeasurable, not negative.

So "the switch was set in the yaml" is never evidence. This script reads the line the
mechanism emits, and if that line is absent it says the arm is INVISIBLE rather than
scoring it.

## The invisibility defect this script exists to catch

§3: in #690 the recall hit path was invisible *by construction* — the only
`jack-sage-recall: {status} via {mode}` line sat at `crates/jack-cli/src/sage.rs:1482`,
after the hit early-return at `:1463`. A working prefetch and a dead one were byte-identical
on the log. The same trap is live here in a second form, measured in this repo:

    `jack_provider::debug::log` is a NO-OP unless a sink was installed, and the sink is
    installed only when `--debug` or `--debug-file` is passed
    (crates/jack-cli/src/main.rs:1557-1597, `debug::sink(...)`), while the TB adapter on
    origin/main passes NEITHER (verified: `git show origin/main:bench/tbench2-adapter/
    jack_agent.py | grep -c -- "--debug-file"` → 0, and it does not read JACK_DEBUG_FILE
    either).

`jack-midturn:` lines ride that seam (`Agent::mid_turn_debug`, agent.rs:9214). **If the
stage-1 witness is emitted the same way, it will not appear in any trial artifact at all.**
That is not a hypothesis: it is why `bench/tbench2-sample/sample.py` carries
`patched_adapter()` to insert `--debug-file`. This script therefore distinguishes three
failures that a naive `grep -c` would merge into one zero:

    DEAD        the line exists nowhere, and the sink WAS installed -> the mechanism did
                not run (switch did not reach the process, or the launch was never made)
    INVISIBLE   no line AND no proof the seam was armed -> the measurement could not be
                made. Never "no effect".
    LIVE        lines present, t0..t3 parse, and the slot was taken

## The witness contract (what the implementation lane must emit)

One line per recall event, on every path INCLUDING the hit path and ahead of any early
return (the #690 lesson, restated as a requirement):

    jack-memory-prefetch: t0=<ms> t1=<ms> t2=<ms> t3=<ms> slot=<hit|miss> prefetched=<n> used=<n> key=<str>

with the four timestamps from §3's definitions, taken on a monotonic clock:

    t0  the turn loop concludes another model call is needed (tool result folded,
        prompt assembly not yet begun)
    t1  the recall request is issued to the node
    t2  the recall returns
    t3  the assembled request is handed to the provider

`slot=hit` means the answer already existed at t0 (t2 < t0); `slot=miss` means it did not
and the on-path recall ran. `prefetched` is how many entries the prefetch produced for the
turn, `used` how many of them the request actually carried — the pair that makes §3's
precision computable.

The prefix is a contract, not a preference. `--prefix` exists so a deliberate rename can be
recorded rather than the gate silently passing on a line it does not understand; an
unrecognised line is a FAILURE here, never a miss.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

DEFAULT_PREFIX = "jack-memory-prefetch:"

FIELDS = {
    "t0": int,
    "t1": int,
    "t2": int,
    "t3": int,
    "slot": str,
    "prefetched": int,
    "used": int,
}

INT_RE = re.compile(r"(?<![\w.])(?P<key>[a-z_0-9]+)=(?P<value>-?\d+)(?![\w.])")
SLOT_RE = re.compile(r"(?<![\w.])slot=(?P<value>[a-z_]+)(?![\w])")

# The sink seam's own startup line. Its presence proves the debug file we are reading was
# actually written by an armed sink, so an empty parse means DEAD rather than INVISIBLE.
SINK_MARKER = "debug mode enabled"

# Pre-registered activation verdicts. These are STRUCTURAL (did the mechanism run and did the
# slot ever get taken), deliberately not "how well" — §3 defers the coverage FLOOR to a
# measurement (§6 item 3), so inventing one here would be exactly the guessed number §6
# forbids. Adoption quality is read separately; activation is the gate before any number.
MIN_EVENTS = 1


class Event:
    __slots__ = ("path", "lineno", "values", "raw")

    def __init__(self, path, lineno, values, raw):
        self.path, self.lineno, self.values, self.raw = path, lineno, values, raw

    @property
    def w(self) -> int:
        """Blocked-recall wait: t2-t1 on a MISS; zero on a hit (the answer pre-existed t0)."""
        if self.values["slot"] == "hit":
            return 0
        return max(0, self.values["t2"] - self.values["t1"])

    @property
    def t_total(self) -> int:
        return max(0, self.values["t3"] - self.values["t0"])


def parse_line(line: str, prefix: str):
    """Return the field dict, or None if the line is not a witness line at all."""
    idx = line.find(prefix)
    if idx < 0:
        return None
    body = line[idx + len(prefix):]
    found: dict[str, object] = {}
    for match in INT_RE.finditer(body):
        key = match.group("key")
        if key in FIELDS and FIELDS[key] is int:
            found[key] = int(match.group("value"))
    slot = SLOT_RE.search(body)
    if slot:
        found["slot"] = slot.group("value")
    return found


def collect(dirs, prefix: str):
    """Every witness line under the given trial/agent directories, with parse failures kept."""
    events: list[Event] = []
    malformed: list[str] = []
    mkdir = 0
    for root in dirs:
        base = Path(root)
        if not base.exists():
            malformed.append(f"{base}: path does not exist")
            continue
        files = [base] if base.is_file() else sorted(base.rglob("*"))
        for path in files:
            if not path.is_file():
                continue
            try:
                text = path.read_text(errors="replace")
            except OSError as err:
                malformed.append(f"{path}: unreadable ({err})")
                continue
            if SINK_MARKER in text:
                mkdir += 1
            for lineno, line in enumerate(text.splitlines(), 1):
                if prefix not in line:
                    continue
                values = parse_line(line, prefix)
                if values is None:
                    malformed.append(f"{path}:{lineno}: not a witness line: {line[:160]}")
                    continue
                missing = [k for k in FIELDS if k not in values]
                if missing:
                    malformed.append(
                        f"{path}:{lineno}: witness line missing {missing}: {line[:160]}")
                    continue
                if str(values["slot"]).lower() not in ("hit", "miss"):
                    malformed.append(
                        f"{path}:{lineno}: slot={values['slot']!r} is neither hit nor miss")
                    continue
                events.append(Event(path, lineno, values, line))
    return events, malformed, mkdir


def measure(events: list[Event]) -> dict:
    hits = [e for e in events if e.values["slot"] == "hit"]
    misses = [e for e in events if e.values["slot"] == "miss"]
    prefetched = sum(e.values["prefetched"] for e in events)
    used = sum(e.values["used"] for e in events)
    return {
        "events": len(events),
        "hits": len(hits),
        "misses": len(misses),
        # §3's two rates, computed over EVENTS this script can see.
        "hit_rate": (len(hits) / len(events)) if events else None,
        "sum_w_ms": sum(e.w for e in events),
        "sum_w_hit_ms": 0,
        "sum_w_miss_ms": sum(e.w for e in misses),
        # §3 precision = entries actually asked for / entries prefetched.
        "entries_prefetched": prefetched,
        "entries_used": used,
        "precision": (used / prefetched) if prefetched else None,
        "wait_p50_miss_ms": _pct([e.w for e in misses], 50),
        "wait_p90_miss_ms": _pct([e.w for e in misses], 90),
        "turn_ms_p50": _pct([e.t_total for e in events], 50),
    }


def _pct(values, p):
    """Nearest-rank percentile over a non-empty list."""
    if not values:
        return None
    ordered = sorted(values)
    k = max(0, min(len(ordered) - 1, (p * len(ordered) + 99) // 100 - 1))
    return ordered[k]


def verdict(arm: str, events, malformed, sink_files) -> tuple[str, str]:
    """Structural activation only. Returns (verdict, reason)."""
    if malformed:
        return "MALFORMED", (
            f"{len(malformed)} line(s) mention the prefix but do not satisfy the witness "
            f"contract — fix the emitter or the --prefix, do not score this arm")
    if events:
        hits = sum(1 for e in events if e.values["slot"] == "hit")
        if arm == "treatment" and hits == 0:
            return "DEAD", (
                f"{len(events)} witness event(s) but ZERO slot=hit: the mechanism ran and "
                f"never admitted an answer. §1's silent latch (in_flight never cleared) "
                f"presents exactly this way. INCONCLUSIVE, not a null result")
        return "LIVE", (f"{len(events)} witness event(s), {hits} hit(s)"
                        + ("; the control must have ZERO" if arm == "control" else ""))
    if sink_files:
        return "DEAD", (
            f"no witness line in {sink_files} file(s) that DO carry the debug sink's startup "
            f"marker — the seam was armed and emitted nothing, so the switch never reached "
            f"the launch site")
    return "INVISIBLE", (
        "no witness line, and no file carries the sink startup marker: the debug seam was "
        "never installed (the adapter passes no --debug-file on origin/main). This arm is "
        "UNMEASURED — never read it as 'no effect'")


def cmd_check(args) -> int:
    events, malformed, sink_files = collect(args.dirs, args.prefix)
    verdict_name, reason = verdict(args.arm, events, malformed, sink_files)
    stats = measure(events)
    stats.update({"arm": args.arm, "verdict": verdict_name, "reason": reason,
                  "prefix": args.prefix, "sink_marker_files": sink_files,
                  "malformed": malformed[:20]})

    if args.json:
        Path(args.json).write_text(json.dumps(stats, indent=2, sort_keys=True) + "\n")

    print(f"arm            : {args.arm}")
    print(f"prefix         : {args.prefix}")
    print(f"sink-marker    : {sink_files} file(s) carry the debug sink startup line")
    print(f"events         : {stats['events']}  (hit {stats['hits']} / miss {stats['misses']})")
    if stats["events"]:
        print(f"hit rate       : {_fmt_pct(stats['hit_rate'])}  (coverage proxy; see §3)")
        print(f"precision      : {_fmt_pct(stats['precision'])}"
              f"  ({stats['entries_used']}/{stats['entries_prefetched']} entries used)")
        print(f"sum W          : {stats['sum_w_ms']} ms total, "
              f"{stats['sum_w_miss_ms']} ms on misses")
        print(f"W per miss     : p50 {stats['wait_p50_miss_ms']} ms, "
              f"p90 {stats['wait_p90_miss_ms']} ms")
    for note in malformed[:5]:
        print(f"malformed      : {note}")
    if len(malformed) > 5:
        print(f"malformed      : ... {len(malformed) - 5} more")
    print(f"VERDICT        : {verdict_name} — {reason}")
    return 0 if verdict_name == "LIVE" or (verdict_name == "DEAD" and args.arm == "control") else 1


def _fmt_pct(value):
    return "n/a" if value is None else f"{value * 100:.1f}%"


def cmd_wsum(args) -> int:
    """ΣW only: the cell-B primary number, printed as a plain integer of milliseconds."""
    events, malformed, _ = collect(args.dirs, args.prefix)
    if malformed:
        for note in malformed[:5]:
            print(f"malformed: {note}", file=sys.stderr)
        return 1
    print(measure(events)["sum_w_ms"])
    return 0


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description="#699 stage-1 activation witness")
    sub = parser.add_subparsers(dest="cmd", required=True)

    check = sub.add_parser("check", help="activation verdict for one arm")
    check.add_argument("--arm", required=True, choices=("control", "treatment"))
    check.add_argument("--prefix", default=DEFAULT_PREFIX)
    check.add_argument("--json")
    check.add_argument("dirs", nargs="+")

    wsum = sub.add_parser("wsum", help="blocked-recall wait total (ms) for one arm")
    wsum.add_argument("--prefix", default=DEFAULT_PREFIX)
    wsum.add_argument("dirs", nargs="+")

    args = parser.parse_args(argv)
    return cmd_check(args) if args.cmd == "check" else cmd_wsum(args)


if __name__ == "__main__":
    sys.exit(main())
