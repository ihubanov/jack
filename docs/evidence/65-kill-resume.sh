#!/usr/bin/env bash
# Kill/resume durability demonstration for issue #65 / the #69 gate.
#
# Proves that a REAL turn writes its transcript to disk, an abrupt `SIGKILL` loses nothing
# already written, and a later `--resume <id>` reconstructs full prior context so the model
# continues the same conversation.
#
# Requirements:
#   - a `jack` binary built with the live transport:
#       cargo build -p jack-cli --features live-transport
#   - a reachable gateway: ANTHROPIC_BASE_URL (+ ANTHROPIC_AUTH_TOKEN / ANTHROPIC_MODEL as
#     your gateway needs). CI cannot run this (no egress), so it is a manual/gate step.
#
# Usage:  ANTHROPIC_BASE_URL=... ANTHROPIC_MODEL=... ./65-kill-resume.sh [path/to/jack]
set -u
BIN="${1:-target/debug/jack}"
BIN="$(cd "$(dirname "$BIN")" && pwd)/$(basename "$BIN")"

ROOT="$(mktemp -d "${TMPDIR:-/tmp}/jack-65-killresume.XXXXXX")"
trap 'rm -rf "$ROOT"' EXIT
mkdir -p "$ROOT/cwd" "$ROOT/cfg"
export CLAUDE_CONFIG_DIR="$ROOT/cfg"
export ANTHROPIC_BASE_URL ANTHROPIC_MODEL ANTHROPIC_AUTH_TOKEN
SID="$(python3 -c 'import uuid;print(uuid.uuid4())')"
cd "$ROOT/cwd"

echo "### SESSION ID: $SID"
echo "### TURN 1 (new session): establish the code word"
"$BIN" -p "Remember this code word: PLINTH-7731. Reply with exactly: stored." \
  --session-id "$SID" --output-format json > "$ROOT/turn1.out" 2>"$ROOT/turn1.err"
echo "turn1 exit=$?"
T="$(find "$ROOT/cfg" -name "$SID.jsonl")"
echo "transcript: $T"
echo "--- turn1.out ---"; cat "$ROOT/turn1.out"

echo "### TURN 2 (resume + SIGKILL mid-turn)"
"$BIN" -p "Also remember a second code word: BANANA-42. Reply with exactly: noted." \
  --resume "$SID" --output-format json > "$ROOT/turn2.out" 2>"$ROOT/turn2.err" &
PID=$!
for i in $(seq 1 300); do
  n=$(grep -c '"type":"user"' "$T" 2>/dev/null || true)
  if [ "${n:-0}" -ge 2 ]; then break; fi
  sleep 0.1
done
echo "user records on disk before kill: ${n:-0}"
kill -9 "$PID" 2>/dev/null
wait "$PID" 2>/dev/null
echo "SIGKILL sent (wait status $?)"
echo "turn2 stdout bytes: $(wc -c < "$ROOT/turn2.out") (0 = killed before it could print)"

echo "### TURN 3 (resume by id after the kill): expect PLINTH-7731"
"$BIN" -p "What code word did I ask you to remember first? Reply with only the code word." \
  --resume "$SID" --output-format json > "$ROOT/turn3.out" 2>"$ROOT/turn3.err"
echo "turn3 exit=$?"
cat "$ROOT/turn3.out"
echo
if grep -q 'PLINTH-7731' "$ROOT/turn3.out"; then
  echo "RESULT: PASS — the model referenced the turn-1 fact after the SIGKILL"
else
  echo "RESULT: FAIL — turn-1 context was not recovered"
  exit 1
fi
echo "final transcript: $(wc -l < "$T") records at $T"
