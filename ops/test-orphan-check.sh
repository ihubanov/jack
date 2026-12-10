#!/usr/bin/env bash
# #914: fail a test run that leaves processes behind.
#
# The leak: a test spawns an endless `while :` loop or a `sleep 600`, returns before anything kills
# it, and the process is reparented to init. On the build host one such shell had inherited the fd
# of the run's shared `flock`, so it held the build lock for 61 minutes and queued three other lanes
# behind it. Nothing in the pipeline could see it — the run was green, and only `/proc/locks` showed
# the queue.
#
# HOW. The command under test is started in its OWN SESSION (`setsid`), so every process it forks
# shares one session id that no other job on the same runner can collide with. When the command
# exits, anything still carrying that session id is a survivor by definition: its parent is gone.
# `pgrep -s` lists them; the set is printed and the run is RED.
#
# The session id is the setsid leader's pid. Captured from a pid file rather than `$!` where
# possible — but `setsid` may fork to become the leader, in which case `$!` is the shim, so the
# leader is read from `/proc/<pid>/stat` after the fact.
#
#   ops/test-orphan-check.sh -- cargo test --workspace ...
#   ops/test-orphan-check.sh --self-test
#
# `--self-test` proves the refusal FIRES: a command that leaves a `sleep` behind must go RED, and
# one that cleans up must go green. A guard only ever seen to pass is a claim, not a gate (§6.4.1).
set -uo pipefail

# How long to wait for the survivors to exit on their own after the command returns. A process
# killed but not yet reaped is gone to `pgrep` almost at once; this covers a shell that is still
# running its exit trap.
GRACE_SECS=2
# The poll interval. Kept separate from the deadline: `SECONDS` is whole-second granularity.
POLL_SECS=0.2

survivors_of() {
    local sid="$1"
    pgrep -s "$sid" 2>/dev/null || true
}

# Run "$@" in a fresh session, wait for it, then report and refuse any survivor.
run_checked() {
    local sid_file
    sid_file=$(mktemp)
    # `--wait` is load-bearing: without it `setsid` FORKS and returns at once, so the wrapper would
    # judge an empty session while the command was still starting. With it, `setsid` blocks on the
    # leader and yields the leader's own status. `--fork` is explicit so `setsid` always creates the
    # new session in the CHILD (the grandchild), which is the pid written below — the session id
    # every process the command forks inherits.
    # NO `shift`: with `bash -c SCRIPT "$0" ...` the first extra word IS `$0` and `$@` already
    # starts at the real command, so shifting would drop the program name and `exec` would read
    # `-c` as its own flag.
    setsid --fork --wait bash -c 'echo $$ > "$0"; exec "$@"' "$sid_file" "$@" &
    local shim=$!

    wait "$shim"
    local status=$?
    local sid
    sid=$(cat "$sid_file" 2>/dev/null)
    rm -f "$sid_file"
    if [ -z "$sid" ]; then
        echo "RED: the command never started a session — nothing to check for survivors" >&2
        return 1
    fi

    local deadline=$((SECONDS + GRACE_SECS))
    local left
    while :; do
        left=$(survivors_of "$sid")
        [ -z "$left" ] && break
        awk -v now="$SECONDS" -v end="$deadline" 'BEGIN { exit !(now >= end) }' && break
        sleep "$POLL_SECS"
    done

    if [ -n "$left" ]; then
        echo "RED: the test run left processes behind (session $sid):" >&2
        # shellcheck disable=SC2086 # word-split of the pid list is intended
        ps -o pid,ppid,sess,stat,etime,args -p "$(echo $left | tr ' ' ',')" >&2 || true
        echo "RED: these outlive the binary; a guard must kill the process GROUP on drop (#914)" >&2
        return 1
    fi
    return "$status"
}

self_test() {
    local tmp
    tmp=$(mktemp -d)

    echo "self-test 1/4: a run that leaks a child must go RED"
    if run_checked bash -c 'sleep 300 & ' >/dev/null 2>&1; then
        echo "FAIL: a leaked child was accepted" >&2
        return 1
    fi
    echo "ok: the leaker went red"
    pkill -f 'sleep 300' 2>/dev/null || true

    echo "self-test 2/4: a run that cleans up must go green"
    if ! run_checked bash -c 'sleep 300 & kill $!' >/dev/null 2>&1; then
        echo "FAIL: a cleaned-up run was refused" >&2
        return 1
    fi
    echo "ok: the clean run went green"

    echo "self-test 3/4: the command's OWN exit status must survive the wrapper"
    if run_checked bash -c 'exit 7' >/dev/null 2>&1; then
        echo "FAIL: a failing command was reported green" >&2
        return 1
    fi
    echo "ok: a non-zero command is still non-zero"

    # A command substitution would hang here: the leaked `sleep` inherits the write end of the
    # pipe and `$( )` waits for EVERY writer to close it, not for the script. So this arm writes to
    # a FILE and greps it — and that is also the honest way to run the guard in CI.
    echo "self-test 4/4: the leak report must NAME the process, not just fail"
    local report="$tmp/report"
    run_checked bash -c 'sleep 302 &' >"$report" 2>&1 || true
    if ! grep -q 'sleep 302' "$report"; then
        echo "FAIL: the report did not name the survivor:" >&2
        sed 's/^/    /' "$report" >&2
        return 1
    fi
    echo "ok: the survivor is named in the report"
    pkill -f 'sleep 302' 2>/dev/null || true
    rm -rf "$tmp"
    echo "PASS: all four arms hold"
}

case "${1:-}" in
    --self-test)
        self_test
        ;;
    --)
        shift
        [ "$#" -gt 0 ] || { echo "usage: $0 -- <command...>" >&2; exit 2; }
        run_checked "$@"
        ;;
    *)
        echo "usage: $0 -- <command...> | --self-test" >&2
        exit 2
        ;;
esac
