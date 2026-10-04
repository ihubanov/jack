#!/usr/bin/env bash
# Jack conformance runner — SKELETON (M0 fixture layout).
#
# The full replay harness (§6.4 of JACK_REWRITE_PLAN.md — replay captured HTTP/CLI/socket/tool
# fixtures against the built Rust binary) is issue #13. Until that lands, this runner validates
# that the committed fixture set is well-formed, so the CI `conformance` gate is meaningful and
# not merely "the directory exists". It asserts structure, never against Jack.
#
# Exit 0 = fixture set well-formed; non-zero = a fixture is missing/corrupt.
set -euo pipefail
cd "$(dirname "$0")"

fail=0
note() { echo "  $*"; }
err()  { echo "FAIL: $*" >&2; fail=1; }

echo "== conformance: fixture set validation (skeleton) =="

# Every non-hidden directory under fixtures/ must contain at least one fixture file, and any
# *.json must parse. This catches truncated/committed-empty captures.
shopt -s nullglob globstar
fixture_dirs=(fixtures/*/)
if [ ${#fixture_dirs[@]} -eq 0 ]; then
  err "no fixture directories under conformance/fixtures/"
fi

for d in "${fixture_dirs[@]}"; do
  files=("$d"*)
  if [ ${#files[@]} -eq 0 ]; then
    err "empty fixture dir: $d"
    continue
  fi
  note "$d (${#files[@]} file(s))"
  for f in "$d"*.json; do
    if command -v python3 >/dev/null 2>&1; then
      python3 -c "import json,sys; json.load(open(sys.argv[1]))" "$f" \
        || err "invalid JSON: $f"
    else
      err "python3 unavailable — cannot validate $f"
    fi
  done
done

# Fixture *metadata* (a JSON object) must declare the reference revision it was captured against.
# Raw *payload* fixtures (a JSON array, e.g. the captured `tools` array) are exempt — their
# provenance lives in the neighbouring metadata object / README.
for f in fixtures/**/*.json; do
  kind=$(python3 -c "import json,sys;print(type(json.load(open(sys.argv[1]))).__name__)" "$f" 2>/dev/null)
  if [ "$kind" = "dict" ] && ! grep -q '"captured_against_commit"' "$f"; then
    err "$f (metadata object) missing captured_against_commit"
  fi
done

if [ "$fail" -ne 0 ]; then
  echo "== conformance: FAILED ==" >&2
  exit 1
fi
echo "== conformance: OK (fixture set well-formed) =="
