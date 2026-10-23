#!/bin/bash
# #178 witness: run a CI-built jack artifact inside a herdr-OWNED pane and observe the launch path.
# Invoked via `herdr pane run <pane> <this-script> <args>` so every HERDR_* var is written by the
# pane owner. No --env is ever passed.
#
# args: <artifact-dir> <run-cwd> <config-dir> <out-dir> <window-secs>
set -u
ART=${1:?artifact dir}; RUN=${2:?run cwd}; CFG=${3:?config dir}; OUT=${4:?out dir}; W=${5:-100}
mkdir -p "$OUT" "$CFG" "$RUN" || exit 9

# Scratch config home: trust exactly this run cwd, so #188's pre-attach refusal does not fire.
python3 - "$RUN" "$CFG/trusted-workspaces.json" <<'PY'
import json, os, sys
run = os.path.realpath(sys.argv[1]); path = sys.argv[2]
os.makedirs(os.path.dirname(path), exist_ok=True)
with open(path, "w") as f:
    json.dump([run], f)
print("trusted-workspaces.json:", json.dumps([run]))
PY

cd "$RUN" || exit 9
export JACK_CONFIG_DIR="$CFG"
# Inert provider knobs: `prepare()` refuses without a model and a base URL, but NO TURN IS EVER SENT
# (stdin is a silent sleep), so these are never contacted. Recorded in the row as inert.
export JACK_BASE_URL="http://127.0.0.1:9"
JACK_MODEL_ARG="local-model"

# Pane env, captured before the artifact starts: this is what the pane OWNER wrote.
env | grep -E '^(HERDR_[A-Z_]+|XDG_RUNTIME_DIR)=' | sort > "$OUT/pane-env"

# Socket sampler: mode/owner/type/inode + the listener pid, sampled for the whole window.
(
  while :; do
    for s in "${XDG_RUNTIME_DIR:-/tmp}"/jack-herdr-*.sock; do
      [ -e "$s" ] || continue
      printf '%s SOCK %s stat=%s rc=%s\n' "$(date -u +%H:%M:%S.%3NZ)" "$s" \
        "$(stat -c 'mode=%a owner=%U type=%F inode=%i' "$s" 2>&1)" "$?"
    done
    ss -xlpn 2>/dev/null | grep -F 'jack-herdr' | sed "s/^/$(date -u +%H:%M:%S.%3NZ) SS /"
    sleep 2
  done
) > "$OUT/socket-samples" 2>&1 &
SAMPLER=$!

# The window: stdin stays open exactly W seconds, so the held session lives that long.
T0=$(date -u +%s.%N)
sleep "$W" | strace -f -tt -e trace=execve -o "$OUT/exec.log" -- \
  "$ART/jack" --input-format stream-json --output-format stream-json --model "$JACK_MODEL_ARG" \
  > "$OUT/stdout" 2> "$OUT/stderr"
RC=$?
T1=$(date -u +%s.%N)
kill "$SAMPLER" 2>/dev/null
wait "$SAMPLER" 2>/dev/null

# Designed teardown: Advertisement's Drop removes the socket at process exit
# (herdr_launch.rs:250-254 @ subject sha). ABSENCE here is the PASS for this row.
{
  for s in "${XDG_RUNTIME_DIR:-/tmp}"/jack-herdr-*.sock; do
    if [ -e "$s" ]; then
      printf 'POST-EXIT %s stat=%s rc=%s (UNEXPECTED: socket survived the process)\n' \
        "$s" "$(stat -c 'mode=%a owner=%U type=%F inode=%i' "$s" 2>&1)" "$?"
    else
      printf 'POST-EXIT %s ABSENT rc=%s (expected: Drop removed it)\n' "$s" "$?"
    fi
  done
  # glob with no match prints the literal pattern: treat that as ABSENT too, stated explicitly
  printf 'POST-EXIT glob=%s\n' "${XDG_RUNTIME_DIR:-/tmp}/jack-herdr-*.sock"
} >> "$OUT/socket-samples" 2>&1

python3 - "$T0" "$T1" "$RC" > "$OUT/window" <<'PY'
import sys
t0, t1, rc = float(sys.argv[1]), float(sys.argv[2]), sys.argv[3]
w = t1 - t0
print(f"t0={t0:.3f} t1={t1:.3f} window={w:.3f}s rc={rc} expected_pairs_A={1 + int(w // 45)}")
PY
cat "$OUT/window"
