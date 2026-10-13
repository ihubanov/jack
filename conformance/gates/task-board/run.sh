#!/usr/bin/env bash
# Task-board gate (#175). One command; owner jack-core (spec/crate), runner jack-architect.
# Stdlib-only python3; no Cargo, no network.
#
#   conformance/gates/task-board/run.sh --self-test              # prove every check distinguishes
#   conformance/gates/task-board/run.sh --dump FILE             # validate a --dump-tasks payload
#   conformance/gates/task-board/run.sh --sage-wins SAGE VIEW   # the view must agree with SAGE
#   conformance/gates/task-board/run.sh --no-delete SRC         # no delete verb in the crate
#
# Exit: 0 clean; 1 a violation (or a self-test failure).
set -uo pipefail
exec python3 "$(cd "$(dirname "$0")" && pwd)/check.py" "$@"
