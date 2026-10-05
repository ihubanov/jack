#!/usr/bin/env bash
# M5 gate runner (#78) — the scripted side-by-side usability pass (plan §7 acceptance).
#
# Runs the SAME scripted session through the reference CLI and the Jack TUI, each under a real
# PTY, against a live gateway, and checks both against the #72 pins (`m5_checklist.py`). Writes a
# committed capture + report. Re-runnable by anyone — the **Architect runs the gate**.
#
# Runnable the moment its two dependencies land:
#   1. the M5 widgets — #75(NEEDED: permission dialog)/#76/#77 (all in !81); and
#   2. a **Jack interactive (no-`-p`) launch path** in `jack-cli` (owns: jack-core). Today
#      `jack-cli/src/main.rs` returns SUCCESS on the no-prompt path without starting the TUI;
#      until it wires `TuiUi`, `JACK_CMD` will exit immediately and the gate will report gaps.
#
# Usage:
#   ANTHROPIC_BASE_URL=http://127.0.0.1:PORT/v1 \
#     conformance/tools/m5_gate.sh
# Env overrides:
#   REF_TREE        reference tree              (default <reference-repo>)
#   REF_CMD         command that launches the reference TUI (default: node <tree>/dist/cli.mjs)
#   JACK_CMD        command that launches the Jack TUI (default: the built `jack` binary)
#   JACK_BUILD_CMD  how to build Jack with the TUI (default: cargo build -p jack-tui --features tui
#                   + jack-cli wiring once it exists). Set to "" to skip the build.
#   OUT             artifact dir                    (default conformance/out/m5)
set -euo pipefail
cd "$(dirname "$0")/../.." # repo root

REF_TREE="${REF_TREE:-}"
case "$REF_TREE" in
  ""|*"<reference-repo>"*)
    echo "m5_gate: set REF_TREE=<path to the reference claude-local tree> (the built-in default" >&2
    echo "         was redacted for publication); or set REF_CMD directly." >&2
    exit 2 ;;
esac
# The reference side is a COMMAND (not just the tree): the entrypoint run directly, so the PTY
# captures the reference's real TUI. run.sh is avoided — it suppresses stderr (cli-surface §7).
REF_CMD="${REF_CMD:-node $REF_TREE/dist/cli.mjs}"
JACK_CMD="${JACK_CMD:-target/debug/jack}"
JACK_BUILD_CMD="${JACK_BUILD_CMD:-cargo build -p jack-cli}"
OUT="${OUT:-conformance/out/m5}"
: "${ANTHROPIC_BASE_URL:?set ANTHROPIC_BASE_URL to the local gateway (the gate needs a live turn)}"

echo "== M5 gate =="
echo "  reference: $REF_CMD"
echo "  jack:      $JACK_CMD"

if [ -n "$JACK_BUILD_CMD" ]; then
  echo "-- building Jack (TUI) --"
  # shellcheck disable=SC2086
  eval "$JACK_BUILD_CMD"
fi

# Preflight: the Jack command must be runnable. A missing/!wired interactive path is a *loud*
# failure here, not a silent empty capture.
if ! command -v "${JACK_CMD%% *}" >/dev/null 2>&1 && [ ! -x "${JACK_CMD%% *}" ]; then
  echo "FAIL: Jack command '$JACK_CMD' not found/executable." >&2
  echo "      (jack-cli must provide an interactive TUI launch; see the header.)" >&2
  exit 2
fi

echo "-- running the same scripted session through both --"
set +e
python3 conformance/tools/side_by_side.py --run \
  --ref-cmd "$REF_CMD" --jack "$JACK_CMD" \
  --script conformance/tools/m5_script.txt \
  --outdir "$OUT"
sb=$?
set -e

# --- Liveness precondition (issue #78) ---------------------------------------------------------
# A gate that compares a BLANK Jack capture against a checklist of features NEITHER side shows
# scores every `no/no` row as PARITY and reads 23-of-25 green while Jack rendered nothing
# (observed: docs/evidence/m5-author-run/jack-screen.txt was 0 bytes, yet report.md scored 23
# PARITY). Enforced here, at the gate entry point, so no later gate can repeat the trick: if either
# capture is empty or lacks the composer line `❯`, the run is INVALID and must not be scoreable.
JACK_SCREEN="$OUT/jack/screen.txt"
REF_SCREEN="$OUT/reference/screen.txt"
invalid() {
  echo "INVALID: $1" >&2
  echo "         the run is not scoreable — a no/no row may not count as parity when a side" >&2
  echo "         rendered nothing, so #78 does not close on a blank capture." >&2
  exit 3
}
[ -s "$REF_SCREEN" ] || invalid "reference capture is empty ($REF_SCREEN)"
[ -s "$JACK_SCREEN" ] || invalid "Jack rendered no frame ($JACK_SCREEN is empty)"
grep -q '❯' "$REF_SCREEN" || invalid "reference capture has no composer line (❯)"
grep -q '❯' "$JACK_SCREEN" || invalid "Jack capture has no composer line (❯) — the main UI did not render"
echo "liveness: OK — reference $(wc -c <"$REF_SCREEN") bytes, Jack $(wc -c <"$JACK_SCREEN") bytes; both show the composer."

echo "-- artifacts: $OUT/reference/screen.txt, $OUT/jack/screen.txt, $OUT/report.md --"
cat <<'NOTES'

== WHAT THIS GATE DOES **NOT** COVER (state it in the gate report; never infer) ==
 - §7 / not-reproduced behaviors: streaming-render animation, the model picker, status beyond the
   effort token (`● high · /effort`), the `? for shortcuts` overlay, and diff colors / word-level /
   multi-hunk headers — reported UNCOVERED by the checklist, not failed.
 - **One** terminal size (120x40) and **one** keystroke script (`m5_script.txt`); no resize, no
   alternate scripts, no multi-line paste.
 - The stripped renderer (#72) loses inter-span spacing and live redraw layout; a transient screen
   is only caught if the pyte frame path captured it.
 - **Non-`A && B` compound commands** — the Bash allow-always option-2 shape was only observed for a
   2-part `A && B` (#72 §5.2); the general compound grammar is not established.
 - It is **not a unit test**: a scripted usability pass over rendered terminals, driving real turns.
NOTES

# Propagate the harness verdict: 0 = no parity gaps, 1 = parity gaps; INVALID already exited 3.
exit "$sb"
