#!/usr/bin/env bash
# Is the managed SAGE node in its OWN cgroup? (#603)
#
#   ops/sage-node-scope-gate.sh              # judge the LIVE node on this host
#   ops/sage-node-scope-gate.sh --self-test  # prove the checks go RED, with no systemd at all
#   ops/sage-node-scope-gate.sh --check DIR  # judge a given SAGE_HOME (sentinel + proc root)
#
# WHY THIS EXISTS. Before #603 Jack spawned the node with a bare `command.spawn()`, so `fork`/`exec`
# put it in whatever cgroup the spawning Jack was already in. A Jack session running under a
# `MemoryMax`-capped unit therefore passed that cap DOWN to the node — and the node is the thing the
# session depends on, so the cap could OOM the brain. The 2026-11-17 incident is the measured shape:
# the managed judge was killed at 4.8 GB under a 5 GB cap (maintainer note 32479). #603 wraps the
# payload in `systemd-run --user --scope`, so the node gets its OWN transient scope, its own cap, and
# is out of reach of the attacher's.
#
# THREE CHECKS, each of which has been seen RED (see `--self-test`):
#   1. SCOPE     the sentinel's `scope` field is a unit name, not `null`. `null` is the machine-
#                readable "this node is in the attacher's cgroup" — the pre-#603 state, which is
#                exactly what a green-looking install used to be.
#   2. PLACEMENT `/proc/<pid>/cgroup` names THAT unit, and not a `/run-…` / `session-…` attacher
#                scope. The sentinel is a claim; the kernel's cgroup file is the fact. Checking only
#                the claim would make this gate agree with the code instead of with the host.
#   3. CAP       the scope's `MemoryMax` is at or above a 6 G floor. 5 G is what killed the judge at
#                4.8 G; a cap below the floor re-creates the incident INSIDE the new scope, which is
#                the failure mode this gate exists to catch, so it is FAIL, not a warning.
#   4. HIGH      the scope's `MemoryHigh` is set and STRICTLY below its `MemoryMax` (#916). Without
#                it the kernel only reclaims at the hard wall, so the scope swaps first — and every
#                zswap page is re-compressed and charged back into `memory.kernel`, a bucket
#                `memory.stat` attributes to no leaf. Measured: 5.595 G of an 8.165 G `current`
#                sat there, matching the scope's own `memory.zswap.current` to within 10 kB. A
#                `high` at or above the wall reclaims nothing, so it is FAIL.
#
# `MemoryMax=infinity` is reported as a distinct PASS line, deliberately. It is what systemd shows
# for the supported `JACK_SAGE_NODE_MEMORY_MAX=none` escape hatch, and a gate that is permanently
# red for a documented configuration is a broken gate. It is named, never silently folded into the
# numeric arm, so a reader can see that no cap is in force.
#
# NON-COVERAGE, stated. This gate reads state; it does not create it. It cannot prove the cgroup
# hierarchy above the scope is sane, cannot see a cap applied to a PARENT slice (a `MemoryMax` on
# `user.slice` would still bound the node), and cannot detect the out-of-band `50-CPUQuota.conf` /
# `50-CPUWeight.conf` drop-ins on this host, which are operator configuration and not Jack's. On a
# host with no user systemd manager the node runs unscoped by design, and CI cannot exercise any of
# this: no job in `.gitlab-ci.yml` invokes this script yet, and wiring it would run `--self-test`
# ONLY — which proves the gate's LOGIC, never a live state. Being run by hand is therefore stated
# here rather than implied, so a green pipeline is never mistaken for this gate having judged a host.

set -euo pipefail

PROG=sage-node-scope-gate
say() { printf '%s: %s\n' "$PROG" "$*" >&2; }
fail() { printf '%s: FAIL: %s\n' "$PROG" "$*" >&2; exit 1; }

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# The 2026-11-17 incident bound: the judge died at 4.8 G under a 5 G cap, so anything at or below
# 5 G is known-bad. 6 G is the floor this gate demands; the default cap (`NODE_SCOPE_MEMORY_MAX`) is
# 8 G, which leaves the margin the incident showed was needed.
FLOOR_G=6

# `infinity` is NOT a number: it is systemd's spelling of "no cap". Returned as the literal word.
bytes_of() { # bytes_of <size> -> integer bytes, or `infinity`; fails on anything unparseable
    local v num unit mult
    v="$(printf '%s' "$1" | tr -d '[:space:]')"
    [ -n "$v" ] || return 1
    case "$v" in
        infinity) printf 'infinity\n'; return 0 ;;
    esac
    num="$(printf '%s' "$v" | sed -n 's/^\([0-9][0-9.]*\).*/\1/p')"
    [ -n "$num" ] || return 1
    unit="$(printf '%s' "$v" | sed -n 's/^[0-9][0-9.]*\([A-Za-z]*\)$/\1/p')"
    case "$unit" in
        '' | B | b)                 mult=1 ;;
        K | k | KB | kB | KiB)      mult=1024 ;;
        M | m | MB | mB | MiB)      mult=1048576 ;;
        G | g | GB | gB | GiB)      mult=1073741824 ;;
        T | t | TB | tB | TiB)      mult=1099511627776 ;;
        *) return 1 ;;
    esac
    awk -v n="$num" -v m="$mult" 'BEGIN { printf "%.0f\n", n * m }'
}

# A JSON field, with the outcomes kept APART because the gate keys on the difference:
#   0 -> printed  3 -> the sentinel is absent/unreadable  4 -> the key is absent
#   5 -> the key is present and JSON `null` (a MEANING, not a miss)
#
# NO interpreter, deliberately. `rust:1-bookworm` does not ship `python3` (the repo's own
# `worktree-gc-live` job has to apt-install it, and `.artifact-gate` jobs cannot), so a gate written
# against it would fail to START in the one place it must run. The sentinel is written by
# `serde_json::to_string`, i.e. COMPACT json, and the only keys read here (`scope`, `pid`) are
# top-level scalars, so a targeted grep is exact for this shape. It is not a general json parser and
# does not claim to be: `--self-test` pins all four outcomes so the discrimination is proven, not
# assumed.
#
# THE INNER CONTAINERS ARE STRIPPED FIRST (#916). A bare grep takes the FIRST match anywhere, and
# the sentinel carries `"pid"` keys inside its own arrays and objects — `attachers` (one `{pid,
# starttime}` per attached session, and #920 makes every attach add one) comes BEFORE the
# top-level `pid`. So the first match was an ATTACHER's pid, an ordinary `jack` in its terminal
# scope, and the placement check reported the node in a `vte-spawn…scope` while the node itself sat
# correctly in its own: a false red on every healthy node that has ever had an attacher. Innermost
# `[…]`/`{…}` are removed until none are left, which leaves the top-level scalars in order.
json_field() { # json_field <file> <key>
    local f="$1" key="$2" raw toplevel prev
    [ -r "$f" ] || return 3
    # `|| true` AROUND the read for the same `set -e` reason as the grep below.
    toplevel="$(cat "$f" 2>/dev/null)" || true
    [ -n "$toplevel" ] || return 3
    # Strip innermost containers until the document stops changing. The bound is the document's own
    # length: every pass that changes something removes at least one bracket pair.
    #
    # The ENCLOSING braces come off FIRST. Without that the pattern eventually matches the top-level
    # object itself (it has no inner braces left by then) and deletes the whole document, so every
    # key reads as absent — which is what the first run of this change did to all ten fixtures.
    toplevel="$(printf '%s' "$toplevel" | sed -E -e 's/^\{//' -e 's/\}$//')"
    local guard=0
    while :; do
        prev="$toplevel"
        toplevel="$(printf '%s' "$toplevel" | sed -E -e 's/\[[^][]*\]//g' -e 's/\{[^{}]*\}//g')"
        [ "$toplevel" = "$prev" ] && break
        guard=$((guard + 1))
        [ "$guard" -gt 200 ] && break
    done
    # `|| true` INSIDE the substitution: a no-match grep exits 1, and under `set -e` that would kill
    # the gate on the very case (a missing key) it is supposed to report as outcome 4.
    raw="$(printf '%s' "$toplevel" | grep -oE "\"${key}\":(\"[^\"]*\"|null|true|false|-?[0-9]+)" 2>/dev/null | head -1)" || true
    [ -n "$raw" ] || return 4
    # The key never contains a colon and the value never does for these two fields, so the first
    # colon is the separator. A colon-bearing value would need a real parser; that is why the field
    # list here stays explicit rather than becoming "any key".
    raw="${raw#*:}"
    case "$raw" in
        null)  return 5 ;;
        \"*\") raw="${raw#\"}"; printf '%s\n' "${raw%\"}" ;;
        *)     printf '%s\n' "$raw" ;;
    esac
}

# The scope's live properties. `JACK_SCOPE_PROPS_FILE` is the self-test seam: it lets the cap check
# run against `Key=Value` lines from a fixture instead of a real user systemd manager, which CI does
# not have. Without it, ask systemd.
scope_props() { # scope_props <unit>
    if [ -n "${JACK_SCOPE_PROPS_FILE:-}" ]; then
        cat "$JACK_SCOPE_PROPS_FILE"
        return 0
    fi
    command -v systemctl >/dev/null 2>&1 || return 3
    systemctl --user show "$1" -p MemoryMax -p MemoryHigh -p OOMPolicy --no-pager 2>/dev/null
}

# The unified-hierarchy cgroup path (`0::/…`) for a pid. The v1 `net_cls` line is ignored.
cgroup_of() { # cgroup_of <procfroot> <pid>
    local f="$1/$2/cgroup" line
    [ -r "$f" ] || return 3
    line="$(grep '^0::' "$f" | head -1)"
    [ -n "$line" ] || return 4
    printf '%s\n' "${line#0::}"
}

# --- the checks, used IDENTICALLY by the live run and by --self-test ---------------------------
# Sets CHECKS_RUN; returns non-zero and prints the reason on any failure. Every failure names WHICH
# check failed and prints the observed value, so a red is diagnosable without re-running by hand.
judge() { # judge <label> <sentinel-file> <proc-root>
    local label="$1" sentinel="$2" proot="$3"
    local scope pid cg cap oom want rc
    CHECKS_RUN=0

    # 1) the sentinel claims a scope -----------------------------------------------------------------
    # The exit code is captured with an explicit `&&`/`||` pair, NOT with `rc=$?` after an
    # `if ! cmd` — the `!` makes `$?` the inverted status, so every failure would read as 0 and
    # every fixture would be reported as "could not read" (that is exactly what the first run of
    # this self-test caught in cases 4 and 5).
    rc=0
    scope="$(json_field "$sentinel" scope)" || rc=$?
    if [ "$rc" -ne 0 ]; then
        case "$rc" in
            3) say "$label: 1/4 scope: no readable sentinel at $sentinel"; return 1 ;;
            4) say "$label: 1/4 scope: the sentinel has NO 'scope' field — a Jack that predates #603, or a record written by something else"; return 1 ;;
            5) say "$label: 1/4 scope: 'scope' is null — this node was started in the ATTACHER's cgroup, which is the pre-#603 state #603 removed"; return 1 ;;
            *) say "$label: 1/4 scope: could not read the sentinel ($rc)"; return 1 ;;
        esac
    fi
    CHECKS_RUN=$((CHECKS_RUN + 1))
    # The unit-name shape is fixed (`node_scope_unit_name`): prefix, a 16-digit install id, then the
    # per-start millisecond stamp (#749 — a start must be able to reuse an install's prefix while a
    # stopped unit still holds its exact old name), then `.scope`.
    if ! printf '%s' "$scope" | grep -Eq '^jack-sage-node-[0-9a-f]{16}-[0-9]+-[0-9]+\.scope$'; then
        say "$label: 1/4 scope: '$scope' is not a Jack node scope unit (expected jack-sage-node-<16 hex>-<start stamp>-<seq>.scope)"
        return 1
    fi

    # 2) the KERNEL agrees ---------------------------------------------------------------------------
    if ! pid="$(json_field "$sentinel" pid)"; then
        say "$label: 2/4 placement: the sentinel records no pid, so the scope cannot be checked against the kernel"
        return 1
    fi
    case "$pid" in
        '' | *[!0-9]*) say "$label: 2/4 placement: the sentinel's pid '$pid' is not a number"; return 1 ;;
    esac
    rc=0
    cg="$(cgroup_of "$proot" "$pid")" || rc=$?
    if [ "$rc" -ne 0 ]; then
        say "$label: 2/4 placement: no readable $proot/$pid/cgroup — the node is not running, so its placement CANNOT be verified (this is not a pass)"
        return 1
    fi
    CHECKS_RUN=$((CHECKS_RUN + 1))
    # The attacher shapes come FIRST and are named: a node found in one of these is the bug itself,
    # and reporting it as a generic "wrong unit" would hide what actually happened.
    case "$cg" in
        */run-r*.scope | */session-*.scope | */run-*.scope)
            say "$label: 2/4 placement: the node is in ATTACHER scope '$cg' — a cap on that session reaches the node and can OOM it (#603)"
            return 1
            ;;
    esac
    if [ "${cg##*/}" != "$scope" ]; then
        say "$label: 2/4 placement: the kernel says '$cg' but the sentinel claims '$scope' — the sentinel is a claim, this is the fact"
        return 1
    fi

    # 3) the scope's own cap -------------------------------------------------------------------------
    # Same `&&`/`||` capture for the same reason as checks 1 and 2: `if ! props="$(…)"; then` makes
    # `$?` inverted, so "no properties" and "properties that are empty" would be indistinguishable.
    local props
    rc=0
    props="$(scope_props "$scope")" || rc=$?
    if [ "$rc" -ne 0 ]; then
        say "$label: 3/4 cap: cannot read the properties of '$scope' (no user systemd manager, or no systemctl) — the cap CANNOT be verified (this is not a pass)"
        return 1
    fi
    cap="$(printf '%s\n' "$props" | sed -n 's/^MemoryMax=//p' | head -1)"
    oom="$(printf '%s\n' "$props" | sed -n 's/^OOMPolicy=//p' | head -1)"
    CHECKS_RUN=$((CHECKS_RUN + 1))
    [ -n "$cap" ] || {
        say "$label: 3/4 cap: '$scope' reports NO MemoryMax property — the node, its judge and its reranker are unbounded and a busy box can OOM the whole scope"
        return 1
    }
    case "$cap" in
        infinity)
            say "$label: 3/4 cap: OK (unbounded) — MemoryMax=infinity: NO cap is in force (JACK_SAGE_NODE_MEMORY_MAX=none); nothing can starve the judge, and nothing protects the host either"
            ;;
        *)
            if ! want="$(bytes_of "$cap")"; then
                say "$label: 3/4 cap: MemoryMax='$cap' is not a size this gate can parse"
                return 1
            fi
            local have_b floor_b
            have_b="$want"
            if ! floor_b="$(bytes_of "${FLOOR_G}G")"; then
                say "$label: 3/4 cap: the gate's own floor '${FLOOR_G}G' does not parse — refusing to report a comparison it cannot make"
                return 1
            fi
            if [ "$have_b" -lt "$floor_b" ]; then
                say "$label: 3/4 cap: MemoryMax=$cap is BELOW the ${FLOOR_G}G floor — the 2026-11-17 incident killed the judge at 4.8G under a 5G cap (maintainer note 32479)"
                return 1
            fi
            say "$label: 3/4 cap: OK — MemoryMax=$cap (>= ${FLOOR_G}G), OOMPolicy=${oom:-<unset>}"
            ;;
    esac

    # 4) a reclaim threshold BELOW the wall (#916) ----------------------------------------------
    # `unbounded` (MemoryMax=infinity) has no ratio to reclaim against, so it is reported and
    # skipped rather than red — the same treatment the cap arm gives it.
    if [ "$cap" = "infinity" ]; then
        say "$label: 4/4 high: skipped (unbounded, nothing to reclaim below)"
    else
        CHECKS_RUN=$((CHECKS_RUN + 1))
        local high high_b cap_b
        high="$(printf '%s\n' "$props" | sed -n 's/^MemoryHigh=//p' | head -1)"
        if [ -z "$high" ] || [ "$high" = "max" ] || [ "$high" = "infinity" ]; then
            say "$label: 4/4 high: '$scope' has NO MemoryHigh (or 'max') — the kernel reclaims only AT the wall, so the scope swaps into it first and the compressed pages are charged back as kernel memory (#916)"
            return 1
        fi
        if ! high_b="$(bytes_of "$high")"; then
            say "$label: 4/4 high: MemoryHigh='$high' is not a size this gate can parse"
            return 1
        fi
        if ! cap_b="$(bytes_of "$cap")"; then
            say "$label: 4/4 high: the cap '$cap' does not parse, so MemoryHigh cannot be compared to it"
            return 1
        fi
        if [ "$high_b" -ge "$cap_b" ]; then
            say "$label: 4/4 high: MemoryHigh=$high is AT OR ABOVE MemoryMax=$cap — a threshold at the wall reclaims nothing"
            return 1
        fi
        say "$label: 4/4 high: OK — MemoryHigh=$high is below MemoryMax=$cap"
    fi
    printf '%s: PASS (%d/4 checks): %s in %s, pid %s\n' "$PROG" "$CHECKS_RUN" "$scope" "$cg" "$pid"
    return 0
}

# --- self-test ---------------------------------------------------------------------------------
# NEGATIVE FIXTURES ARE MANDATORY. A gate only ever seen to PASS is a claim, not a check: the whole
# defect class #603 belongs to is checks that report green while the property they name is absent.
# So an attacher-scope placement, a 5 G cap, a missing cap and a null `scope` each have to go RED,
# and each has to go red for the REASON it was seeded for — a fixture rejected for an unrelated
# reason (an unreadable file, a typo in the unit name) proves nothing and is scored a MISMATCH.
do_self_test() {
    local fails=0
    # NOT `local tmp`: an EXIT trap string is expanded at EXIT time, by which point a function-local
    # is out of scope — with `set -u` that made the trap itself die with "tmp: unbound variable"
    # AFTER the verdict had already been printed, turning a self-test verdict into a trap error.
    SELFTEST_TMP="$(mktemp -d)"
    # shellcheck disable=SC2064  # single quotes are the POINT: expand at exit, from global scope.
    trap "rm -rf '$SELFTEST_TMP'" EXIT
    local tmp="$SELFTEST_TMP"
    local good_unit="jack-sage-node-0123456789abcdef-1700000000000000000-7.scope"
    local home="$tmp/home"
    mkdir -p "$home"

    # One fixture home + fake procfs. `write_fixture <name> <scope-field-json> <cgroup-path>
    # <props>` builds a complete, VALID install and then perturbs exactly one thing.
    write_fixture() {
        local name="$1" scope_json="$2" cg="$3" props="$4"
        local d="$tmp/$name"
        mkdir -p "$d/proc/4242"
        printf '{"pid":4242,"addr":"127.0.0.1:1","scope":%s}' "$scope_json" > "$d/jack-node.json"
        printf '1:net_cls:/\n0::%s\n' "$cg" > "$d/proc/4242/cgroup"
        printf '%s\n' "$props" > "$d/props"
    }
    # `run <name>` judges a fixture through the SAME `judge` the live run uses.
    local RC OUT
    run() {
        RC=0
        OUT="$tmp/out.$1.txt"
        JACK_SCOPE_PROPS_FILE="$tmp/$1/props" judge "$1" "$tmp/$1/jack-node.json" "$tmp/$1/proc" \
            > "$OUT" 2>&1 || RC=$?
    }
    ok() { printf '  ok:   %s\n' "$1"; }
    bad() { printf '  FAIL: %s\n' "$1" >&2; fails=$((fails + 1)); }
    # `expect_red <name> <needle>` — the fixture must FAIL AND its output must contain <needle>, so a
    # red for the wrong reason is a MISMATCH rather than a pass.
    expect_red() {
        local name="$1" needle="$2"
        run "$name"
        if [ "$RC" -eq 0 ]; then
            bad "$name: expected FAIL, got PASS: $(cat "$OUT")"
        elif ! grep -qF -- "$needle" "$OUT"; then
            bad "$name: failed for the WRONG reason (wanted '$needle'): $(cat "$OUT")"
        else
            ok "$name RED — $(grep -m1 'FAIL:' "$OUT" || cat "$OUT")"
        fi
    }

    local uni_ok="0::/user.slice/user-1000.slice/user@1000.service/app.slice/$good_unit"

    # 0) THE POSITIVE ARM. Without this every negative below would "pass" for free: a checker that
    #    always fails would look like a rigorous gate.
    write_fixture good "\"$good_unit\"" "$uni_ok" "MemoryMax=8589934592
MemoryHigh=6442450944
OOMPolicy=continue"
    run good
    if [ "$RC" -ne 0 ]; then
        bad "positive fixture: expected PASS, got FAIL: $(cat "$OUT")"
    else
        ok "positive fixture PASSES — $(grep -m1 'PASS' "$OUT")"
    fi

    # 1) an ATTACHER scope placement: the node is in the session's own scope, i.e. the bug.
    write_fixture attacher "\"$good_unit\"" \
        "0::/user.slice/user-1000.slice/user@1000.service/run-r9f2c1e4b7a6d4c3e.scope" \
        "MemoryMax=8589934592"
    expect_red attacher "ATTACHER scope"

    # 2) a 5G cap: the incident's own bound, one size above the 4.8G at which the judge died.
    write_fixture cap5g "\"$good_unit\"" "$uni_ok" "MemoryMax=5368709120
OOMPolicy=continue"
    expect_red cap5g "BELOW the 6G floor"

    # 3) a MISSING cap: systemd reports the property line with no value (and, in the worst case, no
    #    line at all). Either way the cap is absent and the scope is unbounded in practice.
    write_fixture nocap "\"$good_unit\"" "$uni_ok" "MemoryMax=
OOMPolicy=continue"
    expect_red nocap "NO MemoryMax property"

    # 4) `scope` present but NULL: the machine-readable "this node is in the attacher's cgroup"
    #    that the sentinel writes whenever the wrap could not be applied.
    write_fixture nullscope "null" "$uni_ok" "MemoryMax=8589934592"
    expect_red nullscope "'scope' is null"

    # 5) the sentinel does not know the field at all (a Jack that predates #603).
    write_fixture nosfield "" "$uni_ok" "MemoryMax=8589934592"
    printf '{"pid":4242}' > "$tmp/nosfield/jack-node.json"
    expect_red nosfield "NO 'scope' field"

    # 6) the sentinel CLAIMS the right unit but the KERNEL says otherwise. This is the check that
    #    makes the gate disagree with the code rather than agree with it.
    write_fixture liar "\"$good_unit\"" "0::/user.slice/user-1000.slice/user@1000.service/app.slice/jack-sage-node-ffffffffffffffff.scope" "MemoryMax=8589934592"
    expect_red liar "the sentinel is a claim, this is the fact"

    # 7) a unit-name that is not a Jack node scope at all.
    write_fixture shape "\"some-other.scope\"" "$uni_ok" "MemoryMax=8589934592"
    expect_red shape "is not a Jack node scope unit"

    # 8) the node is not running: placement is UNVERIFIABLE, and unverifiable is not a pass.
    write_fixture dead "\"$good_unit\"" "$uni_ok" "MemoryMax=8589934592"
    rm -rf "$tmp/dead/proc/4242"
    expect_red dead "CANNOT be verified"

    # 8b) #916: a cap with NO MemoryHigh at all — the scope reclaims only at the wall.
    write_fixture nohigh "\"$good_unit\"" "$uni_ok" "MemoryMax=8589934592
OOMPolicy=continue"
    expect_red nohigh "NO MemoryHigh"

    # 8c) #916: a MemoryHigh AT the wall, which reclaims nothing.
    write_fixture higheq "\"$good_unit\"" "$uni_ok" "MemoryMax=8589934592
MemoryHigh=8589934592"
    expect_red higheq "AT OR ABOVE MemoryMax"

    # 8d) #916: `MemoryHigh=max` is what systemd reports for an unset soft limit.
    write_fixture highmax "\"$good_unit\"" "$uni_ok" "MemoryMax=8589934592
MemoryHigh=max"
    expect_red highmax "NO MemoryHigh"

    # 8e) #916/#920: the sentinel serializes an `attachers` array BEFORE its top-level `pid`, and
    #     #920 adds an entry on every attach. A bare first-match grep returns an ATTACHER's pid — an
    #     ordinary `jack` in its terminal scope — so the placement check read a HEALTHY node as being
    #     in a `vte-spawn…scope`: a false red on every node that has ever had an attacher. This
    #     fixture is that healthy node and must PASS; the container strip is what makes it.
    write_fixture withattachers "\"$good_unit\"" "$uni_ok" "MemoryMax=8589934592
MemoryHigh=6442450944
OOMPolicy=continue"
    printf '{"attachers":[{"pid":9991,"starttime":111},{"pid":9992,"starttime":222}],"addr":"127.0.0.1:1","pid":4242,"scope":%s}' "\"$good_unit\"" \
        > "$tmp/withattachers/jack-node.json"
    run withattachers
    if [ "$RC" -ne 0 ]; then
        bad "withattachers: expected PASS, got FAIL: $(cat "$OUT")"
    else
        ok "withattachers PASSES — an attacher's pid is not read as the node's"
    fi

    # 8f) …and the strip must not PAPER OVER a real one: same shape, but the TOP-LEVEL pid is the
    #     process sitting in the attacher scope, so the node really is misplaced and must go red.
    write_fixture attacherlist "\"$good_unit\"" \
        "0::/user.slice/user-1000.slice/user@1000.service/run-r9f2c1e4b7a6d4c3e.scope" \
        "MemoryMax=8589934592"
    printf '{"attachers":[{"pid":9991,"starttime":111}],"addr":"127.0.0.1:1","pid":4242,"scope":%s}' "\"$good_unit\"" \
        > "$tmp/attacherlist/jack-node.json"
    expect_red attacherlist "ATTACHER scope"

    # 9) the size parser itself, both directions — a floor check that cannot parse is a floor check
    #    that never fires.
    local got
    if [ "$(bytes_of 8G)" = "8589934592" ]; then ok "bytes_of 8G = 8589934592"; else bad "bytes_of 8G gave '$(bytes_of 8G)'"; fi
    if [ "$(bytes_of 6144M)" = "6442450944" ]; then ok "bytes_of 6144M = 6G in bytes"; else bad "bytes_of 6144M gave '$(bytes_of 6144M)'"; fi
    if [ "$(bytes_of infinity)" = "infinity" ]; then ok "bytes_of infinity is named, not numbered"; else bad "bytes_of infinity gave '$(bytes_of infinity)'"; fi
    if bytes_of "not-a-size" >/dev/null 2>&1; then bad "bytes_of accepted a non-size"; else ok "bytes_of REJECTS a non-size"; fi

    if [ "$fails" -ne 0 ]; then
        say "SELF-TEST FAILED: $fails case(s) wrong"
        return 1
    fi
    say "SELF-TEST PASSED: both positive fixtures pass and 11 seeded violations are RED for their own reasons, with no systemd involved"
    return 0
}

case "${1:-}" in
    --self-test)
        do_self_test
        ;;
    --check)
        [ -n "${2:-}" ] || fail "--check needs a directory holding jack-node.json"
        judge "$2" "$2/jack-node.json" "${PROC_ROOT:-/proc}"
        ;;
    '')
        SAGE_HOME_DIR="${JACK_SAGE_HOME:-$HOME/.jack/sage}"
        judge "$SAGE_HOME_DIR" "$SAGE_HOME_DIR/jack-node.json" "${PROC_ROOT:-/proc}" \
            || fail "the managed SAGE node is NOT safely scoped (see the named check above) — this gate reads state, it does not fix it"
        ;;
    *)
        say "usage: $PROG [--self-test | --check DIR]"
        exit 2
        ;;
esac
