#!/usr/bin/env bash
# Launch a Jack dev session: project plugin forced on, bus identity set, and — crucially —
# an EXPLICIT session name so /peers and /resume show the role (jack-architect, jack-spec, …)
# instead of claude-local's auto-generated name (jack-kn, jack-dm, …).
# Usage: ./run-jack-session.sh <session-name>      e.g. ./run-jack-session.sh jack-core
set -euo pipefail
NAME="${1:?usage: ./run-jack-session.sh <session-name>   (e.g. jack-architect, jack-core)}"; shift || true
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CLAUDE_LOCAL_RUN="${CLAUDE_LOCAL_RUN:-$ROOT/../claude-local/run.sh}"

# claude-local reads the peer-visible name from CLAUDE_CODE_SESSION_NAME (concurrentSessions),
# and the display/title name from --name. Set both.
export CLAUDE_CODE_SESSION_NAME="$NAME"
export JACK_SESSION="$NAME"                 # our own marker (also used by plugin skills)
export BEAST_SAGE_MSG_BUS=1
export JACK_REFERENCE_TREE="${JACK_REFERENCE_TREE:-$ROOT/../claude-local}"

exec "$CLAUDE_LOCAL_RUN" --beast-sage \
  --plugin-dir "$ROOT/.claude-local/plugins/jack-marketplace/plugins/jack-dev" \
  --name "$NAME" \
  "$@"
