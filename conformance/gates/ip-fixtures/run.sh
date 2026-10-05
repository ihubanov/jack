#!/usr/bin/env bash
# Fixture publication scan (#98 residual): secrets / redaction leaks / third-party material.
# Enforced, not advisory: the `ip-publication` CI job runs this live scan with no allow_failure,
# so a finding exits 1 and fails the pipeline. See docs/fixtures-publication-scan.md.
set -uo pipefail
exec python3 "$(cd "$(dirname "$0")" && pwd)/scan.py" "$@"
