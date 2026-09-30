#!/usr/bin/env bash
# Fire the Jack dev team: one tmux window per session, Architect first.
# Each session loads the jack-dev plugin (via run-jack-session.sh) and gets its bus identity.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SESS="${JACK_TMUX_SESSION:-jack}"
ROLES=(jack-architect jack-spec jack-core jack-tools jack-tui)

if tmux has-session -t "$SESS" 2>/dev/null; then
  echo "tmux session '$SESS' already exists. Attach with:  tmux attach -t $SESS"
  exit 0
fi

# Architect first — it opens the board and (later) broadcasts the roster.
tmux new-session -d -s "$SESS" -n "${ROLES[0]}" -c "$ROOT" "$ROOT/run-jack-session.sh ${ROLES[0]}"
for r in "${ROLES[@]:1}"; do
  sleep 2   # stagger so identity registration / SAGE bus warm-up is ordered
  tmux new-window -t "$SESS" -n "$r" -c "$ROOT" "$ROOT/run-jack-session.sh $r"
done
tmux select-window -t "$SESS:${ROLES[0]}"

echo "Team fired in tmux session '$SESS'."
echo "  attach :  tmux attach -t $SESS"
echo "  windows:  ${ROLES[*]}"
echo "Fire the rest later (M2/M5/M6):  ./run-jack-session.sh jack-mcp | jack-qa | jack-crown"
