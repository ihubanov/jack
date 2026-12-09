#!/usr/bin/env bash
# Does a test run LEAK SAGE node scopes? (#903)
#
#   ops/sage-node-leak-gate.sh --around -- <command...>   # snapshot, run, snapshot, compare
#   ops/sage-node-leak-gate.sh --count                    # just the current unit count
#   ops/sage-node-leak-gate.sh --self-test                # prove the comparison goes RED
#
# WHY THIS EXISTS. A test home with no `JACK_SAGE_URL` makes Jack start a real `sage-gui serve`,
# wrapped in its own `systemd-run --scope` (#603). The scope is OUTSIDE the test process tree, so
# the test exiting, a timeout kill, or `remove_dir_all` of the home does not stop it. 1,650 such
# scopes accumulated on the build host on 2026-12-09; each eventually probed the GPU, ~160 probes
# wedged in D state, and the host had to be rebooted.
#
# The fix has two halves and this gate is the half that cannot be re-remembered: the tests stop
# starting nodes they do not need and stop the ones they do (a `Drop` guard), and the count here
# proves it rather than assuming it.
#
# WHAT IS COMPARED, EXACTLY. The set of `jack-sage-node-*.scope` units, BY NAME, before and after.
# Names are unique per start (#749), so a unit that merely keeps running is not a leak and a new
# name is. Comparing a bare `wc -l` would call a stopped-and-replaced unit a leak and would miss a
# leak whenever something else collected at the same time.
#
# THE ASSERTION IS "NO NEW UNITS", not "zero units": a machine running one real Jack has a node by
# design, and a gate that demanded zero would be permanently red there and therefore ignored.
#
# Exits 0 clean, 1 on a leak (naming every new unit), 3 when the host has no user systemd manager
# (stated, not failed: a scoped leak cannot happen where no scopes exist).

set -euo pipefail

PROG=sage-node-leak-gate
say() { printf '%s: %s\n' "$PROG" "$*" >&2; }
die() { say "FAIL: $*"; exit "${2:-1}"; }

# WHICH units are counted: only this run's own, matched by the path its scratch homes live under.
#
# A host-wide count is the wrong question on a shared build host: three lanes run suites at once,
# so another lane's node appeared in the window and was reported as MY leak — measured, the one
# unit still outstanding after a run whose own files were all clean belonged to `tmp/901`, not to
# this lane's `tmp/903-tmp`. The unit's Description IS the argv it was started with, so the scratch
# home is right there in it; matching that prefix counts this lane's nodes and nobody else's.
#
# Default to `$TMPDIR` (every test home is created under it). `--scope <prefix>` overrides, and
# `--scope ''` goes back to host-wide for a host with one lane on it.
SCOPE_PREFIX="${TMPDIR:-/tmp}"

# The units right now, one per line, sorted. Empty output is a legitimate answer.
#
# ACTIVE only (`--state=active`), not every listed name, because a stopped scope can still appear
# in `list-units --all` for a while afterwards with `LoadState=not-found`: it is stopped and
# unloaded, the stale name just has not been collected. Counting names reded the gate on two units
# that were already dead. "A node survived the run" means a node still RUNNING, which is what this
# asks, and the before list takes the same filter so only a still-running unit can be compared.
units() {
    local u d
    for u in $(systemctl --user list-units "jack-sage-node-*" --all --state=active \
                   --no-legend --plain 2>/dev/null \
               | awk '{print $1}' | grep -E '^jack-sage-node-.*\.scope$'); do
        if [ -n "$SCOPE_PREFIX" ]; then
            d="$(systemctl --user show "$u" -p Description --value 2>/dev/null || true)"
            case "$d" in *"$SCOPE_PREFIX"*) ;; *) continue ;; esac
        fi
        printf '%s\n' "$u"
    done | sort
}

has_manager() { systemctl --user list-units --no-pager >/dev/null 2>&1; }

# The units AFTER the run, read only once collection has finished (#903).
#
# A plain `sleep 2` is not enough: `--collect` unloads a stopped scope ASYNCHRONOUSLY, so a
# correctly stopped unit can still be listed a moment later — measured, a run that provably left
# nothing behind reded the gate on exactly one unit that had already reached `LoadState=not-found`
# and disappeared seconds afterwards. Polling would be unreliable in the other direction too if it
# stopped at the first smaller count, because collection only shrinks: so read until two
# consecutive samples agree, and give up after a bounded wait rather than hang the gate.
settle() {
    local prev now waited=0
    prev="$(units)"
    while [ "$waited" -lt 30 ]; do
        sleep 1; waited=$((waited + 1))
        now="$(units)"
        [ "$now" = "$prev" ] && { printf '%s\n' "$now"; return 0; }
        prev="$now"
    done
    printf '%s\n' "$now"
}

require_manager() {
    has_manager || die "this host has no user systemd manager, so no scope can leak here" 3
}

# compare BEFORE AFTER — print and fail on every name present in AFTER and not BEFORE.
compare() {
    local before="$1" after="$2" new
    new="$(comm -13 <(printf '%s\n' "$before" | sed '/^$/d') \
                    <(printf '%s\n' "$after"  | sed '/^$/d'))"
    if [ -z "$new" ]; then
        say "OK: no new jack-sage-node scopes"
        return 0
    fi
    say "FAIL: $(printf '%s\n' "$new" | sed '/^$/d' | wc -l | tr -d ' ') new \
jack-sage-node scope(s) survived the run:"
    printf '%s\n' "$new" | while read -r u; do
        [ -n "$u" ] || continue
        # Name the process too: a unit name alone does not say WHICH test leaked it, and the
        # scratch dir in the cgroup usually does.
        local cg
        cg="$(systemctl --user show "$u" -p ControlGroup --value 2>/dev/null || true)"
        say "  $u${cg:+  [$cg]}"
    done
    return 1
}

self_test() {
    # Synthetic sets, because a self-test that needed a real systemd manager could not run in CI.
    local b a rc=0
    b=''          ; a=''          ; compare "$b" "$a" >/dev/null 2>&1 \
        || { say "self-test: no units at all judged a leak"; rc=1; }
    b='jack-sage-node-aa.scope'; a='jack-sage-node-aa.scope'
    compare "$b" "$a" >/dev/null 2>&1 || { say "self-test: a UNIT THAT STAYED was judged a leak"; rc=1; }
    b='jack-sage-node-aa.scope'; a=$'jack-sage-node-aa.scope\njack-sage-node-bb.scope'
    if compare "$b" "$a" >/dev/null 2>&1; then say "self-test: a NEW UNIT was NOT judged a leak"; rc=1; fi
    b=''          ; a='jack-sage-node-cc.scope'
    if compare "$b" "$a" >/dev/null 2>&1; then say "self-test: a leak from EMPTY was NOT caught"; rc=1; fi
    [ "$rc" -eq 0 ] && say "self-test: OK (4 cases)"
    return "$rc"
}

main() {
    # `--scope <prefix>` is peeled off FIRST, before any dispatch, because `units` reads
    # `SCOPE_PREFIX` and the verb below is chosen from `$1`.
    while [ "${1:-}" = "--scope" ]; do
        shift
        [ "$#" -gt 0 ] || die "usage: $PROG [--scope <prefix>] <verb> ..." 2
        SCOPE_PREFIX="$1"; shift
    done

    case "${1:-}" in
        --self-test) self_test ;;
        --count)     require_manager; units | wc -l | tr -d ' ' ;;
        --around)
            shift
            # `if`, not `[ .. ] && shift`: under `set -e` a standalone `[ x ] && y` that DOES NOT
            # shift is a failing list, and would exit here before the command ever ran.
            if [ "${1:-}" = "--" ]; then shift; fi
            [ "$#" -gt 0 ] || die "usage: $PROG --around -- <command...>" 2
            require_manager
            local before after rc
            before="$(units)"
            say "before: $(printf '%s\n' "$before" | sed '/^$/d' | wc -l | tr -d ' ') unit(s)${SCOPE_PREFIX:+ under $SCOPE_PREFIX}"
            # The command's own status is reported FIRST and separately, so a red test run is not
            # misreported as a leak (or a leak as a red run).
            set +e; "$@"; rc=$?; set -e
            after="$(settle)"
            compare "$before" "$after" || exit 1
            [ "$rc" -eq 0 ] || { say "the command itself exited $rc"; exit "$rc"; }
            ;;
        *) die "usage: $PROG --around -- <cmd> | --count | --self-test" 2 ;;
    esac
}

main "$@"
