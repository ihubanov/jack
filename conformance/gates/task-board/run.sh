#!/usr/bin/env bash
# Task-board gate (#175). One command; owner jack-core (spec/crate), runner jack-architect.
# Stdlib-only python3; no Cargo, no network.
#
#   conformance/gates/task-board/run.sh --self-test        # prove the checker distinguishes
#   conformance/gates/task-board/run.sh --board DIR        # validate an on-disk board
#   conformance/gates/task-board/run.sh --jack /path/jack  # run the shipped board round trip
#
# Exit: 0 clean; 1 a violation (or a self-test failure).
set -uo pipefail
exec python3 "$(cd "$(dirname "$0")" && pwd)/check.py" "$@"
