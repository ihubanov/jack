#!/usr/bin/env bash
# SAGE federation privacy gate (#71). One command; stdlib-only python3; no Cargo, no network.
# The profile that must stay private is the one in a private SAGE base, so the fences that keep it
# from crossing a peer link are graded rather than described.
#
#   conformance/gates/sage-federation-privacy/run.sh --self-test   # prove every check goes RED
#   conformance/gates/sage-federation-privacy/run.sh               # check this worktree
#
# Exit: 0 clean; 1 a violation (or a self-test failure).
set -uo pipefail
exec python3 "$(cd "$(dirname "$0")" && pwd)/check.py" "$@"
