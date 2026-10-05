#!/usr/bin/env bash
# IP / clean-room provenance gate (#98) — thin alias so it sits beside ops/m6-peer-gate.sh.
# One command; owner jack-spec, runner jack-architect (owner != runner).
#
#   ops/ip-provenance-gate.sh              # scan the repo; exit 1 if any row cites the reference source
#   ops/ip-provenance-gate.sh --self-test   # prove the scan catches a planted bad row
#
# Canonical implementation + the not-covered list: conformance/gates/ip-provenance/.
set -uo pipefail
exec bash "$(cd "$(dirname "$0")/.." && pwd)/conformance/gates/ip-provenance/run.sh" "$@"
