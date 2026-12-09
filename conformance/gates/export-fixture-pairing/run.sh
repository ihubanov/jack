#!/usr/bin/env bash
# Export/exclusion pairing gate (#897): a test may read an excluded path only if it SKIPS when the
# file is absent. Enforced — `--self-test` proves the RED is reachable before the live check runs.
# See check.py for the rule and why the two lists are derived from one source.
set -uo pipefail
exec python3 "$(cd "$(dirname "$0")" && pwd)/check.py" "$@"
