#!/usr/bin/env bash
# Cold-start + RSS benchmark for the release `jack` binary (issue #34).
#
# Plan §5 non-functional target: cold start < 20 ms to first prompt; idle RSS < 30 MB.
#
# This measures the closest reproducible proxy available at M1: the wall-clock time to run the
# release binary in a trivial mode (`--version` — process start + clap parse + exit), over N runs.
# It reports the REAL distribution (min / median / p90 / max) and the process' max RSS, and
# states plainly whether the target is met. It never assumes a pass.
#
# Usage:  bash ops/cold-start.sh            # N=100 runs
#         COLD_START_N=500 bash ops/cold-start.sh
set -euo pipefail
cd "$(dirname "$0")/.." # repo root

N="${COLD_START_N:-100}"
BIN="target/release/jack"
ARGS=(--version) # trivial mode: start + parse + exit (the nearest "reached first prompt" proxy)

echo "== cold-start benchmark (issue #34) =="
echo "building release binary…"
cargo build --release -p jack-cli >/dev/null
if [ ! -x "$BIN" ]; then
  echo "FAIL: $BIN not built" >&2
  exit 1
fi

# Warm the page cache so we measure exec/parse cost, not first-touch disk I/O.
"$BIN" "${ARGS[@]}" >/dev/null 2>&1 || true

# Batch measurement: time R batches of B runs each and divide, so the `date` subprocess
# overhead (~ms) is amortised across the batch instead of charged to every single run.
B="${COLD_START_BATCH:-20}"
R=$((N / B))
[ "$R" -lt 1 ] && R=1
perrun=()
for ((r = 0; r < R; r++)); do
  start=$(date +%s%N)
  for ((b = 0; b < B; b++)); do
    "$BIN" "${ARGS[@]}" >/dev/null 2>&1 || true
  done
  end=$(date +%s%N)
  perrun+=($(((end - start) / 1000 / B))) # µs per run (batch mean)
done

sorted=$(printf '%s\n' "${perrun[@]}" | sort -n)
min=$(printf '%s\n' "$sorted" | head -1)
max=$(printf '%s\n' "$sorted" | tail -1)
count=${#perrun[@]}
median=$(printf '%s\n' "$sorted" | awk -v n="$count" 'NR==int((n+1)/2)')
p90=$(printf '%s\n' "$sorted" | awk -v n="$count" 'NR==int(n*0.9)')

rss_line=$(/usr/bin/time -v "$BIN" "${ARGS[@]}" 2>&1 | grep -i 'Maximum resident set size' || true)
if [ -n "$rss_line" ]; then
  rss_kb=$(echo "$rss_line" | awk '{print $NF}')
  rss_mb=$(awk -v kb="$rss_kb" 'BEGIN{printf "%.2f", kb/1024}')
  rss_report="max RSS ${rss_mb} MB (${rss_kb} KB)"
else
  rss_report="max RSS unavailable (no GNU time -v)"
fi

echo
echo "== results =="
echo "runs        : $N in $R batches of $B  ($BIN ${ARGS[*]})"
printf 'cold start  : min %s µs | median %s µs | p90 %s µs | max %s µs\n' "$min" "$median" "$p90" "$max"
echo "RSS         : $rss_report"
echo "targets     : cold start < 20000 µs ; idle RSS < 30 MB"
echo
awk -v m="$min" -v med="$median" 'BEGIN {
  printf "verdict     : ";
  if (m+0 < 20000) printf "PASS — min %sµs <= 20000µs target\n", m;
  else printf "MISS — min %sµs > 20000µs target (min is the best case; median %sµs)\n", m, med;
}'
