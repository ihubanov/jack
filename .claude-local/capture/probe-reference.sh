#!/usr/bin/env bash
# SUPERVISOR/OPERATOR CAPTURE PATH — run the PINNED reference to record behavior as fixtures.
# This file lives OUTSIDE the jack-dev plugin (it is not under --plugin-dir), and the
# clean-room guard REFUSES `probe-reference.sh` from any Claude lane session (issue #439).
# Run it from a plain terminal to capture; lanes consume the captured fixtures only.
# Usage:  probe-reference.sh --version
#         probe-reference.sh --print --output-format stream-json "say hi"
set -euo pipefail
REF="${JACK_REFERENCE_TREE:-/media/data/fun-noSync/tools/claude-local}"
exec "$REF/run.sh" "$@"
