#!/usr/bin/env bash
# Launch a Jack dev session with the project plugin forced on and its bus identity set.
# Usage: ./run-jack-session.sh <session-name>      e.g. ./run-jack-session.sh jack-core
set -euo pipefail
NAME="${1:?usage: ./run-jack-session.sh <session-name>   (e.g. jack-architect, jack-core)}"; shift || true
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CLAUDE_LOCAL_RUN="${CLAUDE_LOCAL_RUN:-$ROOT/../claude-local/run.sh}"

export JACK_SESSION="$NAME"
export BEAST_SAGE_MSG_BUS=1
export JACK_REFERENCE_TREE="${JACK_REFERENCE_TREE:-$ROOT/../claude-local}"

exec "$CLAUDE_LOCAL_RUN" --beast-sage \
  --plugin-dir "$ROOT/.claude-local/plugins/jack-marketplace/plugins/jack-dev" \
  "$@"
