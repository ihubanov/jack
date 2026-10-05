#!/usr/bin/env bash
# M7 crown-jewels gate (#90) — the one command the architect re-runs independently.
#
# Drives the REAL jack binary against a LIVE SAGE node with the egress guard active; PASS is
# decided by the assertions in gate.py. Mirrors ops/m6-peer-gate.sh's shape: a stdlib-only
# python gate with a `--self-test` (positive AND negative samples) that CI runs, so the gate
# cannot pass vacuously.
#
#   bash conformance/gates/m7-crown-jewels/run.sh              # the gate
#   bash conformance/gates/m7-crown-jewels/run.sh --self-test  # CI-safe: no gateway, no SAGE
#
# Env: JACK_BIN (target/debug/jack), ANTHROPIC_BASE_URL, SAGE_HEALTH
#      (http://127.0.0.1:8099/health), JACK_TIMEOUT (120).
set -euo pipefail
cd "$(dirname "$0")/../../.."

if ! command -v python3 >/dev/null 2>&1; then
  echo "FAIL: m7 gate requires python3, not found on PATH" >&2
  exit 1
fi

exec python3 conformance/gates/m7-crown-jewels/gate.py "$@"
