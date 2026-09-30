#!/usr/bin/env bash
# Run the PINNED reference claude-local to observe its behavior (the behavioral oracle).
# Allowed by the clean-room guard — this EXECUTES the reference, it does not read it.
# Usage:  probe-reference.sh --version
#         probe-reference.sh --print --output-format stream-json "say hi"
set -euo pipefail
REF="${JACK_REFERENCE_TREE:-/media/data/fun-noSync/tools/claude-local}"
exec "$REF/run.sh" "$@"
