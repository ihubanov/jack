#!/usr/bin/env bash
# Jack conformance runner — CI entrypoint (`.gitlab-ci.yml` calls `bash conformance/run.sh`).
#
# Validates every fixture manifest (`*.meta.json`) and replays the **active** cases against
# the built `jack` binary, failing loudly on any mismatch or malformed manifest. **Pending**
# cases (reference captures Jack does not reproduce yet) are listed and counted, never
# silently skipped — so the gate cannot pass vacuously.
#
# The logic lives in `runner.py`: JSON parsing, subprocess capture and readable diffs in
# bash would be unmaintainable. See `conformance/README.md` for the fixture layout and
# `conformance/meta.schema.json` for the manifest shape.
#
# Exit 0 = all manifests valid and every active case matched.
#
# Env: JACK_BIN — path to the `jack` binary. If unset, the runner uses target/{debug,release}/jack
#      or builds it with `cargo build -p jack-cli`. `--self-test` proves the runner catches
#      a mismatch; `--list` lists the discovered cases.
set -euo pipefail
cd "$(dirname "$0")"

if ! command -v python3 >/dev/null 2>&1; then
  echo "FAIL: conformance runner requires python3, which was not found on PATH" >&2
  exit 1
fi

exec python3 runner.py "$@"
