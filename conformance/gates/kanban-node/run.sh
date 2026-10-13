#!/usr/bin/env bash
# Kanban-to-node gate (#185). One command; owner jack-core, runner jack-architect.
# Stdlib-only python3; no Cargo, no network.
#
#   conformance/gates/kanban-node/run.sh --self-test                 # prove the check distinguishes
#   conformance/gates/kanban-node/run.sh --tool-result FILE --node HOST:PORT
#
# The check reads what the MODEL receives. It FAILS when (a) a kanban tool
# (`sage_backlog`/`sage_task`/`sage_reflect`/`sage_turn`) returns `ok` with no node reachable — the
# #185 "empty board as fact" defect — or (b) ANY tool's model-received content is a bare non-block
# list (an empty `[]` or a raw record list) instead of the tool's rendered string — the #191
# delivery defect.
#
# Exit: 0 clean; 1 a violation (or a self-test failure).
set -uo pipefail
exec python3 "$(cd "$(dirname "$0")" && pwd)/check.py" "$@"
