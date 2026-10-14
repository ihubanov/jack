#!/usr/bin/env bash
# Kanban END-TO-END gate (#191). One command; owner jack-core, runner jack-architect.
# Stdlib-only python3; no Cargo, no network.
#
#   conformance/gates/kanban-e2e/run.sh --self-test   # prove RED is reachable (no node)
#   conformance/gates/kanban-e2e/run.sh --e2e         # the live driver (needs JACK_BIN [+ JACK_SAGE_BIN])
#
# The live driver reads a board THROUGH Jack's own SAGE node and asserts on the bytes the MODEL
# receives: the seeded task must be in the delivered board (not `[]`, not the raw array), and a
# foreign node answering on Jack's own port must be REFUSED. A missing prerequisite is a LOUD
# failure, never a vacuous PASS.
#
# Exit: 0 clean; 1 a violation (or a self-test failure) or a missing prerequisite.
set -uo pipefail
exec python3 "$(cd "$(dirname "$0")" && pwd)/check.py" "$@"
