#!/usr/bin/env python3
"""Real Hunch memory selector — the standalone library hunch-public v1.6.2 (`from hunch import judge`).

One `yesno` check per candidate note; Hunch returns a CALIBRATED p_yes read off the logprobs of THE SAME MAIN
MODEL the harness acts with, and our code thresholds + selects ("the model judges which, code counts"). The judge
model and gateway are passed IN by the caller from the harness's single source of truth (run_ab.CHAT_MODEL /
CHAT_URL) — never hardcoded, so repointing the endpoint moves actor and judge together.

MODE=deliberate is MANDATORY for DeepSeek-V4.1-Flash: it has a real non-thinking path, so Hunch's `auto` probe
resolves it to the order-biased one_token mode (ECE 0.19); allowed to think it is well-calibrated (ECE 0.02). There
is no mode= kwarg (only env / hunch.toml), so we set HUNCH_MODE=deliberate in env and ASSERT the response ran
deliberate — a silent one_token fallback would make every p_yes order-biased garbage."""
import os
import sys

HUNCH_REPO = os.environ.get("HUNCH_REPO", "/media/data/fun-noSync/tools/hunch-public")
if HUNCH_REPO not in sys.path:
    sys.path.insert(0, HUNCH_REPO)
os.environ.setdefault("HUNCH_MODE", "deliberate")   # mandatory for V4.1-Flash; no kwarg, env/toml only
os.environ.setdefault("HUNCH_EFFORT", "low")        # brief thinking is enough for a relevance call

from hunch import HunchError, judge  # noqa: E402


def select(task, notes, model, base_url, k=5, threshold=0.5):
    """notes: the cosine candidate-pool note strings. model/base_url: the harness's main-model + gateway base
    (variables, bare base URL — no /v1). Returns (keep_idxs, pyes): keep_idxs = indices Hunch judged relevant
    (p_yes >= threshold), most-relevant FIRST, capped at k; pyes = p_yes for every candidate (diagnostics).
    [] when notes is empty or Hunch finds none relevant — the honest 'recall nothing' case."""
    if not notes:                                   # judge() raises on empty checks
        return [], []
    checks = {f"n{i}": {"kind": "yesno",
                        "question": f"Does this project-convention note govern how the code for the task must be written?\n\nNOTE:\n{note}",
                        "yes_if": "the note defines a helper, format or rule the task's solution must follow",
                        "no_if": "the note is about a different topic; applying it would not change this task's code (a look-alike or unrelated convention)"}
              for i, note in enumerate(notes)}
    r = judge(task, checks, model=model, base_url=base_url)
    if r.get("mode") != "deliberate":               # fail LOUD rather than trust order-biased one_token p_yes
        raise RuntimeError(f"Hunch ran mode={r.get('mode')!r}, not deliberate — p_yes unreliable on this model. "
                           f"notes={r.get('notes')}")
    pyes = [r["results"][f"n{i}"]["p_yes"] for i in range(len(notes))]
    ranked = sorted(range(len(notes)), key=lambda i: -pyes[i])
    keep = [i for i in ranked if pyes[i] >= threshold][:k]
    return keep, pyes
