#!/usr/bin/env bash
# Fixture publication scan (#98 residual): secrets / redaction leaks / third-party material.
# Advisory until remediated; exits 1 while any item is present. See
# docs/fixtures-publication-scan.md.
set -uo pipefail
exec python3 "$(cd "$(dirname "$0")" && pwd)/scan.py" "$@"
