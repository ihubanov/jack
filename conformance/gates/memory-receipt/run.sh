#!/usr/bin/env bash
# Turn-end memory receipt gate (#494). One command; owner jack-core, runner jack-architect.
# Stdlib-only python3; no Cargo, no network.
#
#   conformance/gates/memory-receipt/run.sh --self-test   # prove every check goes RED when it should
#   conformance/gates/memory-receipt/run.sh               # check this worktree
#
# Exit: 0 clean; 1 a violation (or a self-test failure).
set -uo pipefail
exec python3 "$(cd "$(dirname "$0")" && pwd)/check.py" "$@"
