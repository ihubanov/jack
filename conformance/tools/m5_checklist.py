#!/usr/bin/env python3
"""The M5 side-by-side checklist — the observable TUI pins (issue #78).

Derived **only** from `docs/spec/tui/interactive.md` (#72) — the clean-room observation of the
reference TUI under a PTY. Each entry is a substring that the reference's stripped screen carries.
The gate (#78) checks **both** the reference and Jack carry it.

An entry is `(id, section, needles, established)`:
  * ``needles`` — every substring must appear in the screen text for the item to PASS.
  * ``established=True`` — pinned by #72 observation; a Jack miss is a **parity failure**.
  * ``established=False`` — listed in §7 "not reproduced"; the gate reports it as **UNCOVERED**,
    never a failure — we do not infer behavior #72 did not observe.

This module is data-only; the driver is ``side_by_side.py``.
"""

# NOTE on spacing: the stripped renderer collapses inter-span spacing, so needles avoid relying on
# exact columns; they are the distinctive *text* the spec quotes.
CHECKLIST = [
    # §2 First-run onboarding.
    ("onboarding/welcome-banner", "onboarding", ["Welcome to Claude Code"], True),
    ("onboarding/get-started", "onboarding", ["Let's get started."], True),
    ("onboarding/picker-hint", "onboarding", ["Choose the text style"], True),
    ("onboarding/picker-cursor", "onboarding", ["❯ 1. Dark mode"], True),
    ("onboarding/effective-mark", "onboarding", ["✔"], True),
    ("onboarding/theme-command", "onboarding", ["/theme"], True),
    ("onboarding/theme-keybinding", "onboarding", ["ctrl+t"], True),
    # §3 Diff sample (onboarding renders it).
    ("diff/context", "diff", ["function greet()"], True),
    ("diff/removal", "diff", ["Hello, World!"], True),
    ("diff/addition", "diff", ["Hello, Claude!"], True),
    # §4 Main UI surface.
    ("main/composer-prompt", "main", ["❯ "], True),
    ("main/startup-notice", "main", ["✓ "], True),
    ("main/plugin-hint", "main", ["· /plugin"], True),
    ("main/effort-token", "main", ["● high · /effort"], True),
    # §5 Write permission dialog (default mode).
    ("perm-write/header", "perm-write", ["● Write("], True),
    ("perm-write/title", "perm-write", ["Create file"], True),
    ("perm-write/question", "perm-write", ["Do you want to create "], True),
    ("perm-write/opt-yes", "perm-write", ["1. Yes"], True),
    ("perm-write/opt-always", "perm-write", ["allow all edits during this session"], True),
    ("perm-write/opt-no", "perm-write", ["3. No"], True),
    ("perm-write/footer", "perm-write", ["Esc to cancel · Tab to amend"], True),
    # §5.1 Bash permission dialog (mutating command, default mode).
    ("perm-bash/header", "perm-bash", ["● Bash("], True),
    ("perm-bash/title", "perm-bash", ["Bash command"], True),
    ("perm-bash/question", "perm-bash", ["Do you want to proceed?"], True),
    ("perm-bash/footer-explain", "perm-bash", ["ctrl+e to explain"], True),
    # §6 Keybindings (only the composer hint was observed).
    ("keys/shortcuts-hint", "keys", ["? for shortcuts"], True),
    # §7 NOT reproduced — reported as UNCOVERED, never failed.
    ("notrepro/streaming-render", "streaming", [], False),
    ("notrepro/model-picker", "model-picker", [], False),
    ("notrepro/status-beyond-effort", "status", [], False),
    ("notrepro/shortcuts-overlay", "keys", [], False),
]


def check(screen: str):
    """Evaluate the checklist against one stripped `screen` string.

    Returns `(passed, failed, uncovered)` where each is a list of item ids. Items with
    ``established=False`` are always *uncovered*; established items pass iff every needle appears.
    """
    passed, failed, uncovered = [], [], []
    for cid, _section, needles, established in CHECKLIST:
        if not established:
            uncovered.append(cid)
            continue
        if all(n in screen for n in needles):
            passed.append(cid)
        else:
            failed.append(cid)
    return passed, failed, uncovered


# --- Liveness precondition (issue #78) -------------------------------------------------------
# A side-by-side gate that compares a BLANK capture against a checklist of features NEITHER side
# shows scores every `no/no` row as PARITY and reads 23-of-25 green while nothing was rendered
# (observed: docs/evidence/m5-author-run/jack-screen.txt was 0 bytes, yet report.md scored 23
# PARITY). A `no/no` row is only meaningful when the capture PROVES the TUI actually rendered its
# main surface. So: a run is scoreable only if BOTH captures are non-empty AND carry the composer
# prompt `❯` — the pin that says the main UI (banner + composer) is on screen. A blank capture is
# INVALID and must never be scored or counted as parity.
LIVENESS_NEEDLES = ["❯"]  # composer prompt: the main UI rendered (banner + composer line)


def is_live(screen: str) -> bool:
    """True iff `screen` shows the TUI actually rendered its main surface (see LIVENESS_NEEDLES)."""
    return bool(screen.strip()) and all(n in screen for n in LIVENESS_NEEDLES)
