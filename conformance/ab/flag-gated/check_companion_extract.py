"""Replay recorded #711 result frames through the arm extractor.

Like `check_replaces_extract.py`, this is a LOCAL check: no node, no build, no model. It exists
because the two ways this arm can be wrong are both silent, and both were seen in this repository
before:

  * **Crediting a zero that is really an absence.** The #456 arm scored `value: 0.0` on answers
    that were correct, because its cue test was too narrow. Here the equivalent is collapsing
    "block absent" (unmeasured) into "every counter 0" (measured zero) — which would report an
    *inert* arm and an *unwired* arm identically, and the whole point of §7 item 3 is that those
    are different findings.
  * **Refusing a real zero.** The blocks are always attached with zeros on an armed-but-quiet
    stage; an extractor that treats `0` as falsy and returns `None` would mark every honest zero
    `scored: false` and leave the harness with nothing to average.

So the cases below are in both directions. The shapes are lifted from
`crates/jack-tui/src/stream_json.rs` (the field names serialise as written: `memory_duty` with
`prefetches/hits/invalidations/misses`, `companion_steer` with
`advises/steers/interrupts/suppressed`), and
the harness-facing contract is from `run_ab.py`'s extract loop: a `dict` is scored, `None` is
`scored: false` with a reason.
"""

import importlib.util
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location(
    "companion", os.path.join(HERE, "arms", "companion.py")
)
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)

TURN = 6


def frame(steer=(0, 0, 0, 0), duty=(0, 0, 0, 0), **drop):
    """A terminal result frame carrying both blocks, with selected keys or blocks removed."""
    v = {
        "type": "result",
        "session": "companion-0001",
        "companion_steer": {
            "advises": steer[0], "steers": steer[1], "interrupts": steer[2],
            "suppressed": steer[3],
        },
        "memory_duty": {
            "prefetches": duty[0], "hits": duty[1], "invalidations": duty[2], "misses": duty[3],
        },
    }
    for key in drop:
        v.pop(key, None)
    return v


def truth(metric):
    return {"turn": TURN, "metric": metric}


def observe(frame_value, metric):
    """Run extract the way the harness does, and normalise the three possible outcomes."""
    got = mod.extract({"session": "companion-0001"}, truth(metric), {TURN: frame_value})
    if got is None:
        return "unmeasured"
    return got.get("value")


failures = []


def case(name, frame_value, metric, want):
    got = observe(frame_value, metric)
    ok = got == want
    print(f"  {name:<44} {metric:<14} -> {got!s:<12} {'ok' if ok else 'FAIL: want ' + repr(want)}")
    if not ok:
        failures.append(name)


print("=== both blocks present, non-zero: every metric is credited with its own number")
case("steer block, T3 advise", frame(steer=(2, 0, 0, 1)), "advises", 2.0)
case("steer block, T1 steer", frame(steer=(1, 1, 0, 0)), "steers", 1.0)
case("steer block, S4 interrupt", frame(steer=(0, 1, 1, 0)), "interrupts", 1.0)
case("steer block, suppressed", frame(steer=(1, 0, 0, 3)), "suppressed", 3.0)
case("duty block, prefetch", frame(duty=(4, 0, 0, 0)), "prefetches", 4.0)
case("duty block, hit", frame(duty=(0, 5, 0, 0)), "hits", 5.0)
case("duty block, invalidation", frame(duty=(0, 0, 1, 0)), "invalidations", 1.0)
case("duty block, miss", frame(duty=(0, 0, 0, 2)), "misses", 2.0)

print("\n=== a present zero is MEASURED, not absent (the §7 always-attached rule)")
case("armed and quiet: steer zeros", frame(), "advises", 0.0)
case("armed and quiet: duty zeros", frame(), "misses", 0.0)

print("\n=== absence: a missing block is unmeasured, never 0")
case("no companion_steer block", frame(**{"companion_steer": None}), "advises", "unmeasured")
case("no memory_duty block", frame(**{"memory_duty": None}), "prefetches", "unmeasured")
case("no blocks at all", {"type": "result"}, "steers", "unmeasured")

print("\n=== absence: a missing KEY within a present block is unmeasured")
steer_missing = frame()
del steer_missing["companion_steer"]["steers"]
case("steer block lacking `steers`", steer_missing, "steers", "unmeasured")

print("\n=== wrong types are unmeasured, not coerced")
case("string count", frame(steer=("2", 0, 0, 0)), "advises", "unmeasured")
case("bool is not a count", frame(steer=(True, 0, 0, 0)), "advises", "unmeasured")

print("\n=== the turn itself is absent from the outputs map")
got = mod.extract({"session": "companion-0001"}, truth("advises"), {})
print(f"  {'no output for the truth turn':<44} {'advises':<14} -> {got!s:<12} "
      f"{'ok' if got is None else 'FAIL'}")
if got is not None:
    failures.append("no output for the truth turn")

print("\n=== a metric this arm does not own is unmeasured rather than mis-attributed")
case("unknown metric name", frame(steer=(9, 9, 9, 9)), "answer_correct", "unmeasured")

print("\n=== rounds per task is a per-session rate, and is refused when its facts are absent")
ok = mod.extract({}, truth("rounds_per_task"), {"run": {"debug": "", "turns": 5}}) is None
print(f"  {'no debug path':<44} {'rounds_per_task':<14} -> unmeasured  {'ok' if ok else 'FAIL'}")
if not ok:
    failures.append("rounds credited without a debug path")
ok = mod.extract({}, truth("rounds_per_task"), {"run": {"debug": "/nonexistent.log", "turns": 5}}) is None
print(f"  {'unreadable debug log':<44} {'rounds_per_task':<14} -> unmeasured  {'ok' if ok else 'FAIL'}")
if not ok:
    failures.append("rounds credited from an unreadable log")

print("\n=== every declared metric is actually extractable (no typo drift)")
declared = ("advises", "steers", "interrupts", "suppressed", "reread_steers", "repeat_steers",
            "prefetches", "hits", "invalidations", "misses")
ok = tuple(declared) == mod.COUNTER_NAMES
print(f"  COUNTER_NAMES matches the ten fixture metrics        {'ok' if ok else 'FAIL'}")
if not ok:
    failures.append("COUNTER_NAMES drift")

print("\n=== evidence names both blocks, so a zero can be read in context")
ev = mod.extract({}, truth("advises"), {TURN: frame(steer=(1, 0, 0, 0), duty=(0, 0, 0, 9))})["evidence"]
ok = "companion_steer=" in ev and "memory_duty=" in ev and "misses=9" in ev
print(f"  evidence carries the other stage: {ev[:64]}  {'ok' if ok else 'FAIL'}")
if not ok:
    failures.append("evidence omits the other block")

print()
if failures:
    print(f"companion extract-check: FAIL ({len(failures)} case(s): {', '.join(failures)})")
    sys.exit(1)
print("companion extract-check: PASS (7 credited; 2 present zeros measured; 5 absences and 2")
print("wrong-type values refused; both blocks named in the evidence)")
