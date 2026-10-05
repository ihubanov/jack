#!/usr/bin/env bash
# Licence coherence gate (#114). One command; stdlib-only python3 (needs `cargo` to resolve
# inheritance). Fails when any member crate's effective licence disagrees with the root
# [workspace.package].license — the contradiction `apply.sh apache` would otherwise ship.
#
#   conformance/gates/licence-coherence/run.sh              # scan the repo, exit 1 on disagreement
#   conformance/gates/licence-coherence/run.sh --self-test  # prove the scan catches a planted row
#
# Exit: 0 coherent; 1 a disagreement / missing licence / vacuous scan.
set -uo pipefail
exec python3 "$(cd "$(dirname "$0")" && pwd)/scan.py" "$@"
