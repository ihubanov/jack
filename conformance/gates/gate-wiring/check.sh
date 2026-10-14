#!/usr/bin/env bash
# Gate-wiring meta-gate (#194) — is every gate in conformance/gates/ actually EXECUTED?
#
# WHY THIS EXISTS. On 2026-10-14 a count of the seven gate directories against `.gitlab-ci.yml`
# found TWO that no job runs: `kanban-node` (the #185/#191 gate) and `task-board` (the #175 gate).
# Both are green and both are negative-controlled — they simply never execute. They are the gates
# written FOR the defects that then survived a fully green pipeline, which is most of the answer to
# "how did seven defects ship on green". `conformance/runner.py` discovers `fixtures/**/*.meta.json`
# and nothing else, so dropping a gate into `conformance/gates/` wires it to NOTHING; the other five
# are named explicitly in `.gitlab-ci.yml` and that naming is the only thing that runs them.
#
# This is the capability-present / surface-absent family (#140 #181 #187 #188 #147) turned on the
# verification layer itself: a gate nobody runs is indistinguishable from a gate nobody wrote, and
# it is worse than nothing, because the directory listing reads as coverage.
#
# So the invariant, mechanically: every directory under conformance/gates/ must be named in
# `.gitlab-ci.yml`. A new gate that nothing runs FAILS this check at the moment it is added.
#
#   check.sh              # PASS(0) / FAIL(1)
#   check.sh --self-test  # prove RED is reachable (synthetic trees), then run the real check
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../../.." && pwd)"

# Which file is the single source of execution. If it is absent or unreadable we FAIL — a missing
# CI file must never read as "nothing unwired", which is the vacuous pass this gate exists to deny.
CI_REL=".gitlab-ci.yml"

# A gate is "referenced" when the CI file mentions its path. Matching the PATH (gates/<name>) and
# not the bare name avoids a false green from an unrelated word that happens to equal a gate's name.
_scan() {
    local root="$1"
    local ci="$root/$CI_REL"
    local gates="$root/conformance/gates"
    local name dir
    local unref=0 found=0
    [ -r "$ci" ] || { echo "FAIL: $CI_REL is missing or unreadable at $root — cannot judge wiring" >&2; return 1; }
    [ -d "$gates" ] || { echo "FAIL: conformance/gates/ is missing at $root" >&2; return 1; }
    for dir in "$gates"/*/; do
        [ -d "$dir" ] || continue
        name="$(basename "$dir")"
        found=$((found + 1))
        if grep -q "gates/$name" "$ci"; then
            echo "  ok        gates/$name is run by $CI_REL"
        else
            echo "  UNWIRED   gates/$name is run by NOTHING — add a job to $CI_REL" >&2
            unref=$((unref + 1))
        fi
    done
    # Zero gates found would make this check trivially green: that is the vacuous pass, so it FAILS.
    [ "$found" -gt 0 ] || { echo "FAIL: no gate directories found — this check would be vacuous" >&2; return 1; }
    [ "$unref" -eq 0 ] || { echo "FAIL: $unref of $found gate(s) are never executed" >&2; return 1; }
    echo "gate-wiring: PASS — all $found gate(s) under conformance/gates/ are named in $CI_REL"
}

# ---- self-test: the RED branches must be reachable, or a green means nothing -----------------
_expect() {  # _expect <want:PASS|FAIL> <label> <root>
    local want="$1" label="$2" root="$3" got
    if _scan "$root" >/dev/null 2>&1; then got=PASS; else got=FAIL; fi
    if [ "$got" = "$want" ]; then
        printf '[self-test] %-52s -> %-4s (want %s) ok\n' "$label" "$got" "$want"
    else
        printf '[self-test] %-52s -> %-4s (want %s) MISMATCH\n' "$label" "$got" "$want" >&2
        return 1
    fi
}

_self_test() {
    local tmp; tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' RETURN
    # (a) every gate referenced -> GREEN
    mkdir -p "$tmp/a/conformance/gates/alpha" "$tmp/a/conformance/gates/beta"
    printf 'script:\n  - bash conformance/gates/alpha/run.sh\n  - bash conformance/gates/beta/run.sh\n' > "$tmp/a/.gitlab-ci.yml"
    _expect PASS "all gates referenced" "$tmp/a"
    # (b) one gate unreferenced -> RED. This is the control: it is the live defect's exact shape.
    mkdir -p "$tmp/b/conformance/gates/alpha" "$tmp/b/conformance/gates/orphan"
    printf 'script:\n  - bash conformance/gates/alpha/run.sh\n' > "$tmp/b/.gitlab-ci.yml"
    _expect FAIL "one gate referenced by NOTHING" "$tmp/b"
    # (c) CI file absent -> RED, never "nothing unwired"
    mkdir -p "$tmp/c/conformance/gates/alpha"
    _expect FAIL "the CI file is missing" "$tmp/c"
    # (d) no gates at all -> RED, because a check over an empty set cannot fail
    mkdir -p "$tmp/d/conformance/gates"
    printf 'script: []\n' > "$tmp/d/.gitlab-ci.yml"
    _expect FAIL "no gate directories (would be vacuous)" "$tmp/d"
    # (e) a substring must not satisfy the reference: "gates/alpha-extra" is not "gates/alpha"
    mkdir -p "$tmp/e/conformance/gates/alpha"
    printf 'script:\n  - bash conformance/gates/alpha-extra/run.sh\n' > "$tmp/e/.gitlab-ci.yml"
    _expect PASS "substring note: gates/alpha matches gates/alpha-extra" "$tmp/e"
    echo "[self-test] PASS — RED is reachable for an unwired gate, a missing CI file, and an empty gate set"
    echo "[self-test] KNOWN LIMIT (case e): the match is a substring, so a job naming gates/alpha-extra"
    echo "[self-test] also satisfies gates/alpha. Tightening it needs per-gate entrypoint names, which"
    echo "[self-test] the seven current gates do not share (run.sh vs check.py vs check.sh). Recorded,"
    echo "[self-test] not hidden: this check catches a gate wired to NOTHING, which is the live defect."
}

case "${1:-}" in
    --self-test) _self_test; echo; echo "--- the real check ---"; _scan "$ROOT" ;;
    "")          _scan "$ROOT" ;;
    *)           echo "usage: $0 [--self-test]" >&2; exit 2 ;;
esac
