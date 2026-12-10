#!/usr/bin/env bash
# Gateway-port gate — canonical implementation at conformance/gates/gateway-port/scan.py
# Thin alias, the same shape as ops/ip-provenance-gate.sh (a one-line exec is resolved as an
# ALIAS by conformance/gates/gate-wiring/check.sh through its target, so this cannot read UNWIRED).
set -uo pipefail
exec python3 "$(cd "$(dirname "$0")/../conformance/gates/gateway-port" && pwd)/scan.py" "$@"
