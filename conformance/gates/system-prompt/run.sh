#!/usr/bin/env bash
# Gate wrapper — #129 system-prompt identity gate. See gate.py.
#   ./run.sh              assert the fixtures (PASS / FAIL)
#   ./run.sh --self-test  prove the predicate distinguishes (mutates fixtures in memory)
set -euo pipefail
exec python3 "$(cd "$(dirname "$0")" && pwd)/gate.py" "$@"
