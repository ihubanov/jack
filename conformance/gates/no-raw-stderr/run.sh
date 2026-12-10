#!/usr/bin/env bash
# Raw-stderr gate (#791): a layer below the renderer must not write stderr directly — the bytes
# land UNDER the TUI frame and no repaint clears them. Enforced: `--self-test` proves the RED is
# reachable before the live check runs. See check.py for the rule and its two exemptions.
set -uo pipefail
exec python3 "$(cd "$(dirname "$0")" && pwd)/check.py" "$@"
