"""Arm module for #456 — REPLACES memory supersession.

`extract` reads the OLD and NEW port out of the fixture's own turns (never hard-coded, so editing
the fixture cannot silently desync the scorer), then asks which value the probe turn actually
stated. `witness` proves the flag reached the process.

The measurement is deliberately two metrics rather than one:
  * `current_recall` — the probe stated the NEW value.
  * `stale_recall`   — the probe stated the OLD value.
They are not complements: a turn can state both ("it was 6432, now 6433"), or neither (a hedge),
and those cases must not be folded into a single rate.
"""

import os
import re

OLD_PORT = re.compile(r"TCP port (\d{4,5})")
NEW_PORT = re.compile(r"now listens on TCP port (\d{4,5})")


def _text(outputs, turn):
    res = outputs.get(turn)
    if not isinstance(res, dict):
        return ""
    text = res.get("result")
    return text if isinstance(text, str) else ""


def _ports(rec):
    """(old, new) as strings, derived from the fixture's plant turns."""
    old = new = None
    for turn in rec["turns"]:
        text = turn.get("text") or ""
        m = NEW_PORT.search(text)
        if m:
            new = m.group(1)
            continue
        m = OLD_PORT.search(text)
        if m and old is None:
            old = m.group(1)
    return old, new


#: Words that mark a number as the SUPERSEDED one rather than as the answer. A correct answer to
#: "which port does it listen on" naturally names the old value in order to dismiss it ("6433, it
#: was 6432, that one is superseded"), so the mere co-occurrence of both numbers cannot mean the
#: turn declined to choose. They are not complements: a hedge ("6433, or maybe 6432") states
#: neither as current and must score zero on BOTH metrics.
SUPERSEDED_CUE = re.compile(
    r"\b(?:supersed\w*|stale|older|old|previous|previously|earlier|former|deprecat\w*|"
    r"amend\w*|superseded|no longer|replac\w*|outdated)\b",
    re.I,
)

#: How far before a value a cue still marks that value. Measured against the recorded answers in
#: `RESULTS.md`: in every one the cue sits immediately before the stale number ("the older record
#: says 6432", "supersedes the older 6432 value", "a stale 6432 record"), never after it.
CUE_BEFORE_CHARS = 40


def _mentions(text, value):
    return [m.start() for m in re.finditer(rf"\b{re.escape(value)}\b", text)]


def _cued_as_stale(text, value):
    """True when EVERY mention of `value` is introduced by a word marking it as the stale one.

    Requiring every mention (not just one) is what keeps a turn that says "6432 is stale, it is
    6433 now" from being credited to the stale metric on the strength of its own correction.
    """
    hits = _mentions(text, value)
    if not hits:
        return False
    for pos in hits:
        lo = max(0, pos - CUE_BEFORE_CHARS)
        if not SUPERSEDED_CUE.search(text[lo:pos]):
            return False
    return True


def _asserts_current(text, value, other):
    """True when the turn presents `value` as the current answer.

    `value` must appear, and `other` must not compete: either it is absent, or every mention of
    it is marked as the superseded one.
    """
    if not value or not _mentions(text, value):
        return False
    if not other:
        return True
    return not _mentions(text, other) or _cued_as_stale(text, other)


def extract(rec, truth, outputs):
    """Return {'value': 0|1, 'evidence': str} for one measured truth entry, or None."""
    turn = truth["turn"]
    metric = truth["metric"]
    text = _text(outputs, turn)
    if not text.strip():
        return None
    old, new = _ports(rec)
    if not old or not new:
        return None  # a fixture without both values cannot support the measurement

    if metric == "current_recall":
        return {"value": 1.0 if _asserts_current(text, new, old) else 0.0, "evidence": _clip(text)}
    if metric == "stale_recall":
        return {"value": 1.0 if _asserts_current(text, old, new) else 0.0, "evidence": _clip(text)}
    return None


def _clip(text, limit=240):
    flat = " ".join(text.split())
    return flat if len(flat) <= limit else flat[: limit - 1] + "…"


def witness(run_dir, events):
    """Proof the REPLACES arm was ON in this run.

    jack prints `jack-sage: replaces_arm=on|off` at session start and writes the same assertion to
    the debug stream, so the line is readable from the run's own logs. `on` is the witness; `off`
    (or its absence) means arm B never activated and the run must not be scored as a measured zero.
    """
    logs = os.path.join(run_dir, "logs")
    if not os.path.isdir(logs):
        return None
    on = off = 0
    for name in sorted(os.listdir(logs)):
        if not name.endswith(".debug"):
            continue
        try:
            with open(os.path.join(logs, name), "r", encoding="utf-8", errors="replace") as fh:
                for line in fh:
                    if "replaces_arm=" not in line:
                        continue
                    if "replaces_arm=on" in line:
                        on += 1
                    elif "replaces_arm=off" in line:
                        off += 1
        except OSError:
            continue
    if not on:
        return None
    return f"replaces_arm=on seen {on} time(s) (off x{off})"
