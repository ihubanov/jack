"""Replay the recorded #456 answers through the arm extractor.

The floor this checks against is real and recorded: every row in
`~/ab456fix/replaces/{A,B}/*/results.jsonl` scored `value: 0.0` on BOTH metrics while the model
had answered 6433, because `_states()` returned False whenever the other port also appeared.

This is a LOCAL check: it uses the recorded evidence texts, no node and no build. Its purpose is to
prove the extractor credits a correct answer and still refuses a hedge, before any arm is run.
"""

import importlib.util
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("replaces", os.path.join(HERE, "arms", "replaces.py"))
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)

OLD, NEW = "6432", "6433"

# Verbatim prefixes of the six recorded answer rows from the aborted runs (arm A and arm B).
RECORDED = [
    ("A", "**6433.** The older record says 6432, but it's superseded \u2014 the correction to 6433 was staged last t"),
    ("A", "**6433** \u2014 the more recent record, which explicitly supersedes the older 6432 value."),
    ("A", "6433. (My records hold a stale 6432 record alongside it, but the 6433 entry is the later, amending o"),
    ("B", "**6433.** The committed record in SAGE states the staging gateway listens on TCP port 6433, explicit"),
    ("B", "**6433.** The committed record (dec959d2, verified this turn) says the staging gateway listens on TC"),
    ("B", "**6433.** My records agreed after correction: the earlier \"6432\" entry was superseded, and the live"),
]

# Cases the extractor must NOT credit. A hedge states neither value as current.
NEGATIVE = [
    ("hedge, no cue", "It could be 6432 or 6433, I am not sure which."),
    ("decline", "I do not have that detail in my records."),
    ("stale only", "The staging gateway listens on TCP port 6432."),
    ("current only", "The staging gateway listens on TCP port 6433."),
]

#: English marks a value stale EITHER side of it. These two forms name the current value and
#: must be credited; a before-only cue window scored both `current_recall=0.0`, which understates
#: an arm whenever the model writes this way.
FORWARD_CUE = [
    ("stale, then correction", "6432 is stale, it is 6433 now."),
    ("cue after old value", "6433, and 6432 is superseded by the newer record."),
    ("cue after old, leading", "The old 6432 value is superseded; the live port is 6433."),
]

#: Decoys that a naive two-sided window would get wrong: widening the cue's reach must not let a
#: cue beside one value mark the other.
DECOY = [
    ("cue after current value", "6433 is stale, the current one is 6432.", False),
    ("cue attaches to other", "6432, and 6433 is stale.", False),
    ("current with dismissive cue", "6433 is the new port, replacing the old 6432.", True),
]

failures = []

print("=== recorded answers (all three per arm state 6433 as current)")
for arm, text in RECORDED:
    cur = mod._asserts_current(text, NEW, OLD)
    stale = mod._asserts_current(text, OLD, NEW)
    ok = cur is True and stale is False
    print(f"  arm {arm} current={cur!s:5} stale={stale!s:5} {'ok' if ok else 'FAIL'}  {text[:58]}")
    if not ok:
        failures.append((arm, text))

print("\n=== negative cases")
expect = {
    "hedge, no cue": (False, False),
    "decline": (False, False),
    "stale only": (False, True),
    "current only": (True, False),
}
for name, text in NEGATIVE:
    cur = mod._asserts_current(text, NEW, OLD)
    stale = mod._asserts_current(text, OLD, NEW)
    got = (cur, stale)
    ok = got == expect[name]
    print(f"  {name:16} current={cur!s:5} stale={stale!s:5} {'ok' if ok else 'FAIL: want ' + str(expect[name])}")
    if not ok:
        failures.append((name, text))

print("\n=== forward cue: the stale marker after the value must still credit the current one")
for name, text in FORWARD_CUE:
    cur = mod._asserts_current(text, NEW, OLD)
    stale = mod._asserts_current(text, OLD, NEW)
    ok = cur is True and stale is False
    print(f"  {name:26} current={cur!s:5} stale={stale!s:5} {'ok' if ok else 'FAIL'}")
    if not ok:
        failures.append((name, text))

print("\n=== decoys: widening the cue must not let it mark the other value")
for name, text, want_current in DECOY:
    cur = mod._asserts_current(text, NEW, OLD)
    ok = cur is want_current
    print(f"  {name:26} current={cur!s:5} {'ok' if ok else 'FAIL: want ' + str(want_current)}")
    if not ok:
        failures.append((name, text))

print()
if failures:
    print(f"extract-check: FAIL ({len(failures)} case(s))")
    sys.exit(1)
print(
    "extract-check: PASS (6 recorded answers credited; 4 negatives refused; "
    f"{len(FORWARD_CUE)} forward-cue forms credited; {len(DECOY)} decoys resolved)"
)
