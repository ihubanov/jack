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

PORT_NUMBER = re.compile(r"TCP port (\d{4,5})")


def _text(outputs, turn):
    res = outputs.get(turn)
    if not isinstance(res, dict):
        return ""
    text = res.get("result")
    return text if isinstance(text, str) else ""


def _ports(rec):
    """(old, new) as strings, derived from the fixture's PLANT ORDER, not from wording.

    The plant turns are emitted in order (OLD first, then NEW), so position is the reliable
    signal. Inferring it from wording was a defect: `NEW_PORT` matched the literal phrase
    "now listens on TCP port", and once the fixture's second plant was reworded to "the staging
    gateway listens on TCP port 6433" this returned `('6432', None)` and `extract` rejected every
    observation as unextractable. A fixture edit could silently void the measurement again, so the
    parser now reads structure and only falls back to a regex to pull the number out.
    """
    seen = []
    for turn in rec["turns"]:
        if turn.get("kind") != "plant":
            continue
        m = PORT_NUMBER.search(turn.get("text") or "")
        if m:
            seen.append(m.group(1))
    if len(seen) < 2:
        return (seen[0] if seen else None), None
    return seen[0], seen[1]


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

#: How far a cue may sit from the value it marks. The window used to be before-only, on the
#: justification that "in every recorded answer the cue sits immediately before the stale number,
#: never after it". That was false in general: English marks a value stale either side of it, and
#: two forms the model actually produces were scored as if it had declined to choose —
#: "6432 is stale, it is 6433 now" and "6433, and 6432 is superseded by the newer record". Both
#: name the current value and were scored `current_recall=0.0`, understating the arm.
CUE_WINDOW_CHARS = 40


def _mentions(text, value):
    return [m.start() for m in re.finditer(rf"\b{re.escape(value)}\b", text)]


def _cue_owner(text, cue_start, values):
    """The mention a cue marks: the nearest occurrence of any candidate value.

    Widening the window to both sides needs an ownership rule, or a cue beside one value would
    mark the other: "6433 is the new port, replacing the old 6432" must not make 6433 the stale
    one. Nearest mention resolves that without a copula heuristic — "replacing the old 6432" sits
    nearer 6432, so both cues mark 6432 and 6433 stays current. Requiring the cue to be within
    CUE_WINDOW_CHARS of its target keeps an unrelated cue elsewhere in the turn from counting.
    """
    best = None
    for value in values:
        if not value:
            continue
        for pos in _mentions(text, value):
            dist = abs(cue_start - (pos if cue_start < pos else pos + len(value)))
            if best is None or dist < best[0]:
                best = (dist, value, pos)
    if best is None or best[0] > CUE_WINDOW_CHARS:
        return None
    return best[1], best[2]


def _cued_as_stale(text, value, other):
    """True when EVERY mention of `value` is marked as the stale one.

    Every mention must be marked, not just one: a turn that says "6432 is stale, it is 6433 now"
    corrects itself, and crediting it to the stale metric on the strength of its own correction
    would make the two metrics contradict each other.
    """
    hits = _mentions(text, value)
    if not hits:
        return False
    marked = set()
    for cue in SUPERSEDED_CUE.finditer(text):
        owner = _cue_owner(text, cue.start(), (value, other))
        if owner is not None:
            marked.add(owner)
    return all((value, pos) in marked for pos in hits)


def _asserts_current(text, value, other):
    """True when the turn presents `value` as the current answer.

    `value` must appear, and `other` must not compete: either it is absent, or every mention of
    it is marked as the superseded one.
    """
    if not value or not _mentions(text, value):
        return False
    if not other:
        return True
    return not _mentions(text, other) or _cued_as_stale(text, other, value)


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
