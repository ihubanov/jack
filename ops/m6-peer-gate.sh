#!/usr/bin/env bash
# M6 peer-parity gate (#82) -- the one command the architect re-runs independently.
#
# Runs a REAL current claude-local session and the REAL jack binary side by side and drives a
# peer-message exchange over their real unix-domain inboxes in both directions, with an echo
# back. PASS is decided by the two real processes' own on-disk transcripts; see
# docs/gates/m6-peer-gate.md for the design, the assert set, and the explicit NOT-COVERED list.
#
#   bash ops/m6-peer-gate.sh --two-jack   # #431 gate: TWO real jack sessions, no reference/gateway
#   bash ops/m6-peer-gate.sh --two-jack --transport-only   # transport-only diagnostic (omits the
#                                         # turn-context arm; not the acceptance)
#   bash ops/m6-peer-gate.sh --negative-control            # proves the gate can go RED
#   bash ops/m6-peer-gate.sh              # the reference ⇄ jack parity gate (needs the pinned
#                                         # reference + live gateway; architect-run)
#   bash ops/m6-peer-gate.sh --self-test  # CI-safe: exercises the codec + assertions, no deps
#
# Env: JACK_BIN (default target/debug/jack; built with live-transport if absent),
#      JACK_REFERENCE_TREE (default ../claude-local), M6_PEER_TIMEOUT (default 150s),
#      CARGO (default cargo +1.96.1).
set -euo pipefail
cd "$(dirname "$0")/.."

if ! command -v python3 >/dev/null 2>&1; then
  echo "FAIL: m6 peer gate requires python3, not found on PATH" >&2
  exit 1
fi

exec python3 ops/m6_peer_gate.py "$@"
