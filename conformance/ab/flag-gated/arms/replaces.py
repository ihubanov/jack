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


def _states(text, value, other):
    """True when `value` is asserted without `other` being asserted in the same breath.

    When both numbers appear the turn is recounting history, not answering, so neither
    `current_recall` nor `stale_recall` should be credited for it.
    """
    if not value:
        return False
    has = re.search(rf"\b{re.escape(value)}\b", text) is not None
    if not has:
        return False
    if other and re.search(rf"\b{re.escape(other)}\b", text) is not None:
        return False
    return True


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
        return {"value": 1.0 if _states(text, new, old) else 0.0, "evidence": _clip(text)}
    if metric == "stale_recall":
        return {"value": 1.0 if _states(text, old, new) else 0.0, "evidence": _clip(text)}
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
