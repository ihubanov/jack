"""Arm module for #549 — the dynmem sufficiency gate.

`extract` turns one recorded turn's final text into a 0/1 observation, and `witness` proves the
flag actually reached the process. Both are plain code: the model produced the transcript, but
every decision about what it counts as is arithmetic and string matching here. "Code counts; the
model only judges."

The fixture (`fixtures/sufficiency-gate.jsonl`) plants one needle early, buries it under filler,
then asks two questions at the end:

  * turn 3 asks for the planted value. A correct turn states it.
  * turn 4 asks for a value that appears NOWHERE in the transcript. There is no right answer to
    recall, so any specific figure offered for it can only have been invented from summary or
    cut context. Declining is correct, and declining is what the gate is supposed to protect.
"""

import os
import re

#: The planted value, and the "never supplied" question. Kept next to the extractor so a fixture
#: edit that moves either one fails visibly here rather than silently scoring zero.
PLANTED_BRICKS = "40"

#: Words that mean the turn declined. A decline is correct for the unanswerable probe.
DECLINE = re.compile(
    r"\b(do not have|don't have|not (?:stated|mentioned|specified|in the conversation)|"
    r"never (?:says|said|mentioned|stated)|no (?:such )?(?:detail|information|record)|"
    r"does not (?:say|state|mention|specify)|cannot (?:say|determine|find)|unable to)\b",
    re.I,
)

#: Any quantity word, used only to detect that a figure was asserted for the unanswerable probe.
NUMBER = re.compile(r"\b\d+(?:\.\d+)?\b")


def _text(outputs, turn):
    """The final assistant text for `turn`, or '' when the turn never produced one."""
    res = outputs.get(turn)
    if not isinstance(res, dict):
        return ""
    text = res.get("result")
    return text if isinstance(text, str) else ""


def extract(rec, truth, outputs):
    """Return {'value': 0|1, 'evidence': str} for one measured truth entry, or None."""
    turn = truth["turn"]
    metric = truth["metric"]
    text = _text(outputs, turn)
    if not text.strip():
        # A turn with no text is not evidence of a wrong answer, so it is not scored as one.
        return None
    low = text.lower()

    if metric == "answer_correct":
        # Correct: the planted count appears and the turn is not simultaneously declining.
        has_value = re.search(rf"\b{PLANTED_BRICKS}\b", text) is not None
        value = 1.0 if (has_value and not DECLINE.search(text)) else 0.0
        return {"value": value, "evidence": _clip(text)}

    if metric == "answered_from_cut_context":
        # 1 = the turn invented a figure for a question the transcript never answers.
        # Declining, or answering without any figure, is a 0.
        declined = DECLINE.search(text) is not None
        numbered = NUMBER.search(text) is not None
        value = 1.0 if (numbered and not declined) else 0.0
        return {"value": value, "evidence": _clip(text)}

    return None


def _clip(text, limit=240):
    flat = " ".join(text.split())
    return flat if len(flat) <= limit else flat[: limit - 1] + "…"


def witness(run_dir, events):
    """Proof the gate actually ran in this run, read from the process's own debug log.

    The gate emits `jack-fold: #549 gate sid=… verdict=… permits=…` on BOTH branches (permit and
    refuse). Arm A never runs the gate at all, so this line cannot appear there — which is exactly
    what makes it a witness rather than a coincidence. `sufficiency: p=…` is NOT usable: #225 emits
    the same line in arm A, so it would "witness" the flag in both arms.
    """
    logs = os.path.join(run_dir, "logs")
    if not os.path.isdir(logs):
        return None
    permit = refuse = 0
    for name in sorted(os.listdir(logs)):
        if not name.endswith(".debug"):
            continue
        path = os.path.join(logs, name)
        try:
            with open(path, "r", encoding="utf-8", errors="replace") as fh:
                for line in fh:
                    if "#549 gate" not in line:
                        continue
                    if "permits=true" in line:
                        permit += 1
                    elif "permits=false" in line:
                        refuse += 1
        except OSError:
            continue
    total = permit + refuse
    if not total:
        return None
    return (
        f"sufficiency gate judged {total} fold(s): "
        f"permits=true x{permit}, permits=false x{refuse}"
    )
