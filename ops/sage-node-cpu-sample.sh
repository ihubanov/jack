#!/usr/bin/env bash
# Sample the LIVE managed SAGE node's CPU for issue #72's after-measurement.
#
# READ-ONLY: never restarts, signals or re-spawns the node. It only reads
# /proc/<pid>/stat, so it is safe to run against a node serving real recall.
#
# The pid comes from `ps -eo pid,args` matched on the `opt/jack/bin/sage-gui serve`
# command line — never `pgrep -f`, whose #127 sweep rewrite replaces the pattern
# with `| xargs kill` and takes the pattern-matching shell down with it.
#
# Reports AVERAGE CORES over the window: the CPU clock ticks the process burned
# (utime+stime at the end minus at the start) divided by (CLK_TCK * seconds
# elapsed). 1.0 = one whole core saturated. The #72 "before" figure was 0.3355
# core.
#
# Usage: ops/sage-node-cpu-sample.sh [minutes] [interval_seconds]
#        defaults: 10 minutes, 10-second interval
set -u

MINUTES="${1:-10}"
INTERVAL="${2:-10}"
HZ="$(getconf CLK_TCK)"
NODE_PATTERN='opt/jack/bin/sage-gui serve'

node_pid() {
    ps -eo pid,args | grep -F -- "$NODE_PATTERN" | grep -v grep | awk 'NR==1{print $1}'
}

# Measured CPU time in clock ticks, read from the aggregate utime (field 14) and
# stime (field 15) of /proc/<pid>/stat. The comm field can hold spaces and parens,
# so the parse is anchored on the LAST ')' rather than by splitting from the start
# of the line — otherwise every field index is off for a renamed process.
cpu_ticks() {
    local pid="$1" stat rest
    stat="$(cat "/proc/$pid/stat" 2>/dev/null)" || return 1
    rest="${stat##*) }"
    # shellcheck disable=SC2086
    set -- $rest
    echo $(( ${12} + ${13} ))
}

PID="$(node_pid)"
if [ -z "$PID" ]; then
    echo "no live managed SAGE node matching '$NODE_PATTERN' — nothing to sample" >&2
    exit 1
fi
echo "sampling pid $PID for ${MINUTES}m at ${INTERVAL}s intervals (CLK_TCK=$HZ)"
echo "started  $(date -u +%Y-%m-%dT%H:%M:%SZ)"

START_TICKS="$(cpu_ticks "$PID")" || { echo "could not read /proc/$PID/stat at start" >&2; exit 1; }
START_EPOCH="$(date +%s)"

read -r -d '' -a _ < <(sleep "$INTERVAL"); :
END_EPOCH=0
SAMPLES=0
while :; do
    sleep "$INTERVAL"
    SAMPLES=$(( SAMPLES + 1 ))
    # A respawn moves the pid; re-resolve and only ever report the node we are
    # sampling end to end. If it vanishes, say so rather than printing a number
    # measured across two different processes.
    NOW_PID="$(node_pid)"
    if [ "$NOW_PID" != "$PID" ]; then
        if [ -z "$NOW_PID" ]; then
            echo "node $PID disappeared after ${SAMPLES} sample(s); no average" >&2
            exit 2
        fi
        echo "node re-spawned as $NOW_PID after ${SAMPLES} sample(s); restart this sample" >&2
        exit 3
    fi
    END_EPOCH="$(date +%s)"
    [ $(( END_EPOCH - START_EPOCH )) -ge $(( MINUTES * 60 )) ] && break
done

END_TICKS="$(cpu_ticks "$PID")" || { echo "could not read /proc/$PID/stat at end" >&2; exit 1; }

ELAPSED=$(( END_EPOCH - START_EPOCH ))
DELTA=$(( END_TICKS - START_TICKS ))
if [ "$ELAPSED" -le 0 ]; then
    echo "zero elapsed seconds — no average" >&2
    exit 1
fi

# Integer math throughout: hundred-thousandths of a core, then formatted.
CORES_E5=$(( DELTA * 100000 / (HZ * ELAPSED) ))
printf 'elapsed=%ss ticks=%s samples=%s\n' "$ELAPSED" "$DELTA" "$SAMPLES"
printf 'average cores = %d.%05d\n' $(( CORES_E5 / 100000 )) $(( CORES_E5 % 100000 ))
echo "finished $(date -u +%Y-%m-%dT%H:%M:%SZ)"
