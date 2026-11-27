#!/usr/bin/env bash
# Bundled-session smoke: classify the LAST token (#484).
#
# WHY THIS EXISTS. The classifier used to live inline in `.gitlab-ci.yml` (job
# `bundle-session-smoke`) as a `case "$last"` whose arms are WHOLE-LINE GLOBS:
#
#     *'PREFLIGHT REFUSED'*)    ...
#     'SMOKE ARM '*' REFUSED'*) ...
#
# Those arms never check WHICH FIELD carries the verdict. `SMOKE ARM <n> FAIL <text>` is a product
# red, but if <text> happens to contain the literal ` REFUSED` the second pattern matches and the
# run is reported as an ENVIRONMENT REFUSAL — a real failure laundered into "we could not run
# here". The same shape misreads a FAIL line whose text ENDS in ` PASS` as a runner KILL. Ordering
# only decides which wrong label wins; the defect is positional.
#
# THE CONTRACT (the fields emitted by scripts/bundle-session-smoke.sh and
# scripts/bundle-darwin-session-smoke.sh):
#
#     SMOKE PASS                          field 2 = PASS
#     SMOKE ARM <n> PASS                  field 4 = PASS      (arm progress; a kill, not a verdict)
#     SMOKE ARM <n> FAIL <text>           field 4 = FAIL      (product red)
#     SMOKE ARM <n> REFUSED <reason>      field 4 = REFUSED   (the environment declined the arm)
#     SMOKE PREFLIGHT REFUSED <reason>    field 3 = REFUSED   (declined before any arm)
#
# The class is read from THAT field and nothing else. Text after it is data: it is printed, never
# examined, so a FAIL whose message quotes another token stays RED.
#
# Usage:
#   ops/classify-smoke-token.sh <last-token-line> [smoke-rc]
#   ops/classify-smoke-token.sh --self-test [classifier-command]
#
# Prints one classified line. Exit 0 iff the class is PASS; every other class exits 1 (the CI job
# is a gate). `--self-test` grades THIS classifier, or the script named as the argument — that hook
# is how the pre-fix logic is proven to fail the same table (pass a copy of the old `case`).
set -uo pipefail

# The output label is the JOB name, so the CI line a reader sees is unchanged by the extraction.
PROG=bundle-session-smoke

# classify <last-token-line> [rc] — print the class line; return 0 (PASS) or 1 (not a pass).
classify() {
    local line="${1:-}" rc="${2:-?}"
    local -a f=()
    local f1 f2 f3 f4
    read -r -a f <<< "$line" || true
    f1="${f[0]:-}"; f2="${f[1]:-}"; f3="${f[2]:-}"; f4="${f[3]:-}"

    if [ -z "$line" ]; then
        printf '%s: NO TERMINAL TOKEN — killed or aborted before a verdict (rc=%s); this is NOT a product red\n' \
            "$PROG" "$rc"
        return 1
    fi

    # PASS is a bare two-field token; nothing else is a pass.
    if [ "$f1" = SMOKE ] && [ "$f2" = PASS ]; then
        printf '%s: PASS — terminal token SMOKE PASS (rc=%s)\n' "$PROG" "$rc"
        return 0
    fi

    # Preflight refusal: the REFUSED must be the THIRD field, not text inside a later reason.
    if [ "$f1" = SMOKE ] && [ "$f2" = PREFLIGHT ] && [ "$f3" = REFUSED ]; then
        printf "%s: ENVIRONMENT REFUSAL — '%s' (rc=%s); the smoke could not run here, so this is NOT a #272 verdict\n" \
            "$PROG" "$line" "$rc"
        return 1
    fi

    # Arm token: the class is the FOURTH field, whatever the arm number or the text that follows.
    if [ "$f1" = SMOKE ] && [ "$f2" = ARM ] && [[ "$f3" =~ ^[0-9]+$ ]]; then
        case "$f4" in
            PASS)
                printf "%s: KILLED — last token is arm progress ('%s', rc=%s); the run died before a verdict, NOT a product red — retry the job\n" \
                    "$PROG" "$line" "$rc"
                return 1
                ;;
            REFUSED)
                printf "%s: ENVIRONMENT REFUSAL — '%s' (rc=%s); the arm never ran here, so this is NOT a #272 verdict\n" \
                    "$PROG" "$line" "$rc"
                return 1
                ;;
            FAIL)
                printf "%s: RED — terminal token '%s' (rc=%s)\n" "$PROG" "$line" "$rc"
                return 1
                ;;
        esac
    fi

    # Unknown vocabulary is a red the operator must read, never a silent pass.
    printf "%s: RED — terminal token '%s' (rc=%s)\n" "$PROG" "$line" "$rc"
    return 1
}

# ---- self-test: the laundering controls must go RED on the OLD logic -------------------------
# Each row is "label|token line|rc|expected class prefix|expected exit". The three REGRESSION rows
# are the defect: a FAIL payload whose TEXT contains another token must still classify as RED.
_SELF_CASES=(
    'pass|SMOKE PASS|0|bundle-session-smoke: PASS — terminal token SMOKE PASS|0'
    'empty||1|bundle-session-smoke: NO TERMINAL TOKEN|1'
    'preflight|SMOKE PREFLIGHT REFUSED token log not writable: /tmp/x|3|bundle-session-smoke: ENVIRONMENT REFUSAL|1'
    'arm-progress|SMOKE ARM 1 PASS|0|bundle-session-smoke: KILLED|1'
    'arm-refused|SMOKE ARM 2 REFUSED no python3 on PATH|4|bundle-session-smoke: ENVIRONMENT REFUSAL|1'
    'arm-fail|SMOKE ARM 4 FAIL unpack failed: artifact|1|bundle-session-smoke: RED|1'
    'REGRESSION-REFUSED|SMOKE ARM 3 FAIL install step reported REFUSED for the vendor bundle|1|bundle-session-smoke: RED|1'
    'REGRESSION-PREFLIGHT|SMOKE ARM 3 FAIL child output said PREFLIGHT REFUSED|1|bundle-session-smoke: RED|1'
    'REGRESSION-PASS|SMOKE ARM 3 FAIL stub reported PASS|1|bundle-session-smoke: RED|1'
    'refusal-with-FAIL-text|SMOKE ARM 2 REFUSED the arm FAILED to start (no python3)|4|bundle-session-smoke: ENVIRONMENT REFUSAL|1'
    'preflight-with-FAIL-text|SMOKE PREFLIGHT REFUSED child said FAIL|3|bundle-session-smoke: ENVIRONMENT REFUSAL|1'
    'unknown-arm-class|SMOKE ARM 1 BOGUS text|1|bundle-session-smoke: RED|1'
    'not-a-token|garbage PREFLIGHT REFUSED|1|bundle-session-smoke: RED|1'
)

self_test() {
    local cmd="${1:-}"
    # `cmd` empty means "grade the function in THIS file". A path means "grade that script", which
    # is how the pre-fix `case` is run against the same rows without editing this file.
    local runner="$cmd" fails=0 total=0 row label line rc want want_rc out got_rc
    for row in "${_SELF_CASES[@]}"; do
        IFS='|' read -r label line rc want want_rc <<< "$row"
        total=$((total + 1))
        if [ -z "$runner" ]; then
            out="$(classify "$line" "$rc")"; got_rc=$?
        else
            out="$(bash "$runner" "$line" "$rc" 2>&1)"; got_rc=$?
        fi
        if [[ "$out" == *"$want"* ]] && [ "$got_rc" -eq "$want_rc" ]; then
            printf '  ok   %-22s -> %s (exit %s)\n' "$label" "$want" "$got_rc"
        else
            fails=$((fails + 1))
            printf '  FAIL %-22s -> want %s exit %s, got exit %s: %s\n' \
                "$label" "$want" "$want_rc" "$got_rc" "$out" >&2
        fi
    done
    if [ "$fails" -ne 0 ]; then
        printf 'SELF-TEST FAIL: %d of %d classifier row(s) did not land\n' "$fails" "$total" >&2
        return 1
    fi
    printf 'SELF-TEST PASS: %d row(s); a FAIL payload containing REFUSED/PREFLIGHT REFUSED/PASS text stays RED, and a real refusal stays an ENVIRONMENT REFUSAL\n' \
        "$total"
    return 0
}

case "${1:-}" in
    --self-test)
        shift
        self_test "${1:-}"
        ;;
    -h|--help)
        sed -n '/^# Usage:/,/^# Prints one classified line/p' "$0" | sed 's/^# \{0,1\}//'
        ;;
    *)
        classify "${1:-}" "${2:-?}"
        ;;
esac
