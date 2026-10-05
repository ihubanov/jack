#!/usr/bin/env bash
# Provenance IP / clean-room gate (#98). One command; owner jack-spec, runner
# jack-architect (owner != runner). Stdlib-only python3; no Cargo, no network.
#
#   conformance/gates/ip-provenance/run.sh              # scan the repo, exit 1 on any flag
#   conformance/gates/ip-provenance/run.sh --self-test   # prove the scan catches a planted row
#
# Exit: 0 clean; 1 a row cites the reference source (or a self-test failure).
set -uo pipefail
exec python3 "$(cd "$(dirname "$0")" && pwd)/scan.py" "$@"
