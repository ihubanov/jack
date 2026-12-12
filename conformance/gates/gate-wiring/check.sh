#!/usr/bin/env bash
# Gate-wiring meta-gate (#194, widened by #203) — is every gate in the repo actually EXECUTED?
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
# WIDENED (#203). The first version of this check enumerated `conformance/gates/` only — and gates
# also live in `ops/` as `*gate*.{sh,py}`. It reported 9 of 9 wired while SIX ops gates ran never,
# including `ops/workspace-trust-gate.sh`, the #188 gate nobody had executed. A meta-gate scoped to
# one of the two places gates live is the exact defect it was written to prevent, and it is HARDER
# to spot than the original, because the check is green and specific. Enumerate the CLASS, not the
# instance that prompted you.
#
# So the invariant, mechanically: every directory under conformance/gates/ AND every `*gate*`
# script under ops/ or scripts/ must be named in `.gitlab-ci.yml`, or declared in `manual-only.txt` WITH A REASON. A new
# gate that nothing runs FAILS this check at the moment it is added.
#
#   check.sh              # PASS(0) / FAIL(1)
#   check.sh --self-test  # prove RED is reachable (synthetic trees), then run the real check
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../../.." && pwd)"

# Which files are the sources of execution. GitLab is RETIRED (#195): nothing reads
# `.gitlab-ci.yml` any more, so scanning it ALONE greened gates that can never run — which is the
# same vacuous pass this gate exists to deny, one level up. Every workflow that can carry a job is
# scanned as well, and the UNION decides "referenced": wired in either place counts, wired nowhere
# does not. If no CI file is readable we still FAIL.
CI_RELS=".gitlab-ci.yml .github/workflows/internal.yml .github/workflows/pr-gate.yml"

# Every readable CI file under <root>. Any further workflow counts too, so a gate wired into a new
# workflow is not reported UNWIRED for the crime of not being on the list above.
_ci_files() {
    local root="$1" rel f
    for rel in $CI_RELS; do [ -r "$root/$rel" ] && printf '%s\n' "$root/$rel"; done
    for f in "$root"/.github/workflows/*.yml; do
        [ -r "$f" ] || continue
        case " $CI_RELS " in *" ${f#"$root"/} "*) continue ;; esac
        printf '%s\n' "$f"
    done
    return 0
}

# 0 when ANY CI file names <pattern> outside a comment. ERE (-E), because callers pass alternations
# like `gates/alpha/(run.sh|check.py)`; under the default BRE the `|` is literal and matches nothing.
#
# Comments are stripped first. Without that, a mention in prose counts as wiring and a commented-out
# invocation reads as running: deleting both `run.sh` lines from pr-gate.yml is RED, then adding one
# comment `# run it with: bash .../run.sh` above the guard turns it GREEN with nothing executing
# (measured). That was the third instance of the same shape — the directory satisfied the match, then
# the presence guard, then the entrypoint's name in a comment. A commented-out call SHOULD be red.
_wired() {
    local root="$1" pat="$2" f
    while IFS= read -r f; do
        # Comments are stripped so a commented-out invocation is not wiring. Process substitution,
        # NOT a pipe: under `set -o pipefail` a `sed | grep -q` pipeline yields 141 when grep exits
        # early on a match (sed takes SIGPIPE), so the `&&` would never fire and every wired gate
        # would read UNWIRED.
        grep -qE -- "$pat" <(sed -E 's/(^|[[:space:]])#.*$//' "$f") && return 0
    done < <(_ci_files "$root")
    return 1
}

# A gate is "referenced" when a CI file mentions its path. Matching the PATH (gates/<name>) and
# not the bare name avoids a false green from an unrelated word that happens to equal a gate's name.
_scan() {
    local root="$1"
    local gates="$root/conformance/gates"
    local manual="$root/conformance/gates/gate-wiring/manual-only.txt"
    local name dir f rel
    local unref=0 found=0
    _ci_files "$root" | grep -q . \
        || { echo "FAIL: no readable CI file ($CI_RELS) at $root — cannot judge wiring" >&2; return 1; }
    [ -d "$gates" ] || { echo "FAIL: conformance/gates/ is missing at $root" >&2; return 1; }
    # A declared-manual entry must carry a REASON after `#`, or the list becomes a silencer.
    _declared() {  # _declared <rel-path>  -> 0 when declared WITH a reason
        local want="$1" line path reason
        [ -r "$manual" ] || return 1
        while IFS= read -r line; do
            case "$line" in \#*|"") continue ;; esac
            path="${line%%#*}"; path="$(printf '%s' "$path" | tr -d '[:space:]')"
            [ "$path" = "$want" ] || continue
            # NB `${line#*#}` returns the WHOLE line when there is no `#`, which would make the
            # path itself count as its own reason — the no-reason case would pass. Test for the
            # separator first. (Caught by self-test case (i), which is why it exists.)
            case "$line" in *"#"*) reason="${line#*#}" ;; *) reason="" ;; esac
            reason="$(printf '%s' "$reason" | tr -d '[:space:]')"
            [ -n "$reason" ] && return 0
            echo "  NO-REASON $want is declared manual-only with NO reason — add one" >&2
            return 2
        done < "$manual"
        return 1
    }
    for dir in "$gates"/*/; do
        [ -d "$dir" ] || continue
        name="$(basename "$dir")"
        found=$((found + 1))
        # Match the ENTRYPOINT, not just the directory. A job that merely names `gates/<name>` can
        # stop running the gate and still look wired: with both `run.sh` invocations deleted from
        # pr-gate.yml, the presence GUARD line `[ ! -d conformance/gates/sage-federation-privacy ]`
        # alone still satisfied a directory match and this check stayed green (measured, not
        # argued). A match is now split into two halves: the directory, then this gate's own
        # entrypoint on a comment-stripped line. That is what closed the recorded substring limit
        # (`gates/alpha-extra/run.sh` no longer satisfies `gates/alpha`; case e is RED for it) and the
        # CI-comment hole (case l2). The alternation is built from the entrypoints this gate has.
        eps=""
        for e in run.sh check.sh check.py; do
            [ -f "$dir/$e" ] && eps="${eps:+$eps|}$e"
        done
        # A gate with no entrypoint yet (a fixture, or a half-created dir) still has a canonical one;
        # defaulting keeps the check about the CALL rather than about the file existing.
        eps="${eps:-run.sh|check.sh|check.py}"
        if [ -n "$eps" ] && _wired "$root" "gates/$name/(${eps})\b"; then
            echo "  ok        gates/$name is run by a CI file (entrypoint named)"
        elif [ -n "$eps" ]; then
            echo "  UNWIRED   gates/$name is named but its entrypoint ($eps) never runs — call it, or declare it in manual-only.txt with a reason" >&2
            unref=$((unref + 1))
        else
            echo "  UNWIRED   gates/$name has no entrypoint (run.sh/check.sh/check.py)" >&2
            unref=$((unref + 1))
        fi
    done
    # A thin alias's target, from its `exec` line only (a mention in a comment is not wiring).
    _alias_target() {
        grep -E '^[[:space:]]*exec[[:space:]]' "$1" 2>/dev/null \
            | grep -oE 'conformance/gates/[A-Za-z0-9_.-]+' | head -1 | sed 's|^conformance/||'
    }
    # #203: ops/*gate* scripts are gates too. #709 p2 moved the artifact/smoke gates to
    # scripts/, so that root is enumerated as well — otherwise the move would silently drop
    # bundle-install-gate.sh and bundle-sandbox-gate.sh from this invariant, which is exactly
    # the one-of-two-places defect the #203 widening exists to prevent.
    for f in "$root"/ops/*gate*.sh "$root"/ops/*gate*.py \
             "$root"/scripts/*gate*.sh "$root"/scripts/*gate*.py; do
        [ -e "$f" ] || continue
        rel="${f#"$root"/}"
        found=$((found + 1))
        if _wired "$root" "$(basename "$f")"; then
            echo "  ok        $rel is run by a CI file"
        elif tgt="$(_alias_target "$f")" && [ -n "$tgt" ] && _wired "$root" "$tgt"; then
            # A THIN ALIAS is wired through its target. `ops/ip-provenance-gate.sh` is one line —
            # `exec bash <root>/conformance/gates/ip-provenance/run.sh "$@"` — and CI runs that
            # target under its canonical path. Calling it UNWIRED would be false, and declaring it
            # manual-only would be worse: it would record a hand-run gate that CI runs every push.
            # Only an `exec` line counts, and the TARGET must itself be wired — an alias of an
            # unwired gate stays RED (self-test case (k)), so this cannot launder one.
            echo "  alias     $rel execs $tgt, which a CI file runs"
        else
            # `_declared` returns 1 when the gate is NOT declared, and under `set -e` a bare
            # failing call exits the WHOLE check before the case below can print UNWIRED or the
            # FAIL summary. That is how the #217 defect was reported: `ops/gate-verdict.py` was
            # genuinely unwired, exit 1 was correct, and the explanation — the only part a reader
            # needs — was swallowed. `_declared "$rel"; rc=$?` does NOT fix it: errexit fires on
            # that first command and `rc=$?` never runs. The call must sit in a context errexit
            # tolerates, which is what the `||` list below is for.
            rc=0
            _declared "$rel" || rc=$?
            case $rc in
                0) echo "  manual    $rel is declared manual-only (with a reason)" ;;
                2) unref=$((unref + 1)) ;;
                *) echo "  UNWIRED   $rel is run by NOTHING — wire it, or declare it in manual-only.txt with a reason" >&2
                   unref=$((unref + 1)) ;;
            esac
        fi
    done
    # Zero gates found would make this check trivially green: that is the vacuous pass, so it FAILS.
    [ "$found" -gt 0 ] || { echo "FAIL: no gate directories found — this check would be vacuous" >&2; return 1; }
    [ "$unref" -eq 0 ] || { echo "FAIL: $unref of $found gate(s) are never executed" >&2; return 1; }
    echo "gate-wiring: PASS — all $found gate(s) (conformance/gates/ + ops/*gate*) are wired or declared"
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

# (#217) An exit code of 1 is ALSO what a SWALLOWED diagnosis produces. Under `set -e` the bare
# `_declared` call used to kill the check before UNWIRED or the FAIL summary printed — exit 1 with
# no explanation, which is how the unwired `ops/gate-verdict.py` was reported. Every control above
# reads only the exit code, so every control above stayed green while the diagnosis was gone.
#
# This one runs the SCRIPT AS CI DOES — a fresh `bash check.sh`, bare top-level `_scan`, errexit
# live and un-suppressed — against the same synthetic tree, and asserts the text on stderr. Calling
# `_scan` in-process would NOT do it: a function invoked as an `if` condition runs with `-e`
# suppressed, so the in-process form cannot reach the bug it is meant to catch.
_expect_cli_diagnosis() {  # _expect_cli_diagnosis <label> <root> <grep -E pattern>...
    local label="$1" root="$2"; shift 2
    local out pat rc
    # The synthetic tree gets the real script at the path its own CI file names.
    cp "$0" "$root/conformance/gates/gate-wiring/check.sh"
    if out="$(bash "$root/conformance/gates/gate-wiring/check.sh" 2>&1 >/dev/null)"; then
        rc=0
    else
        rc=$?
    fi
    if [ "$rc" -ne 1 ]; then
        printf '[self-test] %-52s -> exit %s (want 1) MISMATCH\n' "$label" "$rc" >&2
        return 1
    fi
    for pat in "$@"; do
        if ! printf '%s\n' "$out" | grep -Eq -- "$pat"; then
            printf '[self-test] %-52s -> stderr MISSING: %s\n' "$label" "$pat" >&2
            printf '%s\n' "$out" | sed 's/^/    | /' >&2
            return 1
        fi
    done
    printf '[self-test] %-52s -> exit 1 + diagnosis printed ok\n' "$label"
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
    # (e) a substring must not satisfy the reference: wiring `gates/alpha-extra/run.sh` does NOT run
    # gate `alpha`. This used to PASS (the match was a bare substring); requiring the entrypoint on
    # the directory closes it, so it is RED now.
    mkdir -p "$tmp/e/conformance/gates/alpha"
    printf 'script:\n  - bash conformance/gates/alpha-extra/run.sh\n' > "$tmp/e/.gitlab-ci.yml"
    _expect FAIL "substring only: gates/alpha-extra does NOT satisfy gates/alpha" "$tmp/e"
    # ---- #203: the ops/ half. These three are the branches the widening added. ----
    # (f) an ops gate wired in CI -> GREEN
    mkdir -p "$tmp/f/conformance/gates/alpha" "$tmp/f/ops" "$tmp/f/conformance/gates/gate-wiring"
    : > "$tmp/f/ops/thing-gate.sh"
    printf 'script:\n  - bash conformance/gates/alpha/run.sh\n  - bash conformance/gates/gate-wiring/check.sh\n  - bash ops/thing-gate.sh\n' > "$tmp/f/.gitlab-ci.yml"
    _expect PASS "an ops gate named in CI" "$tmp/f"
    # (g) an ops gate run by nothing and not declared -> RED WITH ITS REASON. The live defect's
    # exact shape, including the #217 half: the exit code alone can be right while the UNWIRED
    # line and the FAIL summary are swallowed by `set -e`. Asserted on stderr, as CI sees it.
    mkdir -p "$tmp/g/conformance/gates/alpha" "$tmp/g/ops" "$tmp/g/conformance/gates/gate-wiring"
    : > "$tmp/g/ops/orphan-gate.sh"
    printf 'script:\n  - bash conformance/gates/alpha/run.sh\n  - bash conformance/gates/gate-wiring/check.sh\n' > "$tmp/g/.gitlab-ci.yml"
    _expect_cli_diagnosis "an ops gate run by NOTHING (says WHY)" "$tmp/g" \
        'UNWIRED +ops/orphan-gate\.sh is run by NOTHING — wire it, or declare it in manual-only\.txt with a reason' \
        'FAIL: 1 of [0-9]+ gate\(s\) are never executed'
    # (h) the same gate, declared manual-only WITH a reason -> GREEN
    mkdir -p "$tmp/h/conformance/gates/alpha" "$tmp/h/ops" "$tmp/h/conformance/gates/gate-wiring"
    : > "$tmp/h/ops/orphan-gate.sh"
    printf 'script:\n  - bash conformance/gates/alpha/run.sh\n  - bash conformance/gates/gate-wiring/check.sh\n' > "$tmp/h/.gitlab-ci.yml"
    printf 'ops/orphan-gate.sh  # needs a live endpoint CI cannot reach\n' > "$tmp/h/conformance/gates/gate-wiring/manual-only.txt"
    _expect PASS "declared manual-only WITH a reason" "$tmp/h"
    # (i) declared with NO reason -> RED. The declaration must not become a silencer.
    mkdir -p "$tmp/i/conformance/gates/alpha" "$tmp/i/ops" "$tmp/i/conformance/gates/gate-wiring"
    : > "$tmp/i/ops/orphan-gate.sh"
    printf 'script:\n  - bash conformance/gates/alpha/run.sh\n  - bash conformance/gates/gate-wiring/check.sh\n' > "$tmp/i/.gitlab-ci.yml"
    printf 'ops/orphan-gate.sh\n' > "$tmp/i/conformance/gates/gate-wiring/manual-only.txt"
    _expect FAIL "declared manual-only with NO reason" "$tmp/i"
    # (j) a thin `exec` ALIAS of a gate CI runs -> GREEN. The alias is wired THROUGH its target.
    mkdir -p "$tmp/j/conformance/gates/alpha" "$tmp/j/ops" "$tmp/j/conformance/gates/gate-wiring"
    printf '#!/usr/bin/env bash\nexec bash "$(dirname "$0")/../conformance/gates/alpha/run.sh" "$@"\n' > "$tmp/j/ops/alpha-gate.sh"
    printf 'script:\n  - bash conformance/gates/alpha/run.sh\n  - bash conformance/gates/gate-wiring/check.sh\n' > "$tmp/j/.gitlab-ci.yml"
    _expect PASS "thin exec-alias of a WIRED gate" "$tmp/j"
    # (k) the same alias, but its TARGET is unwired -> RED. An alias must not launder an unrun gate.
    mkdir -p "$tmp/k/conformance/gates/alpha" "$tmp/k/ops" "$tmp/k/conformance/gates/gate-wiring"
    printf '#!/usr/bin/env bash\nexec bash "$(dirname "$0")/../conformance/gates/alpha/run.sh" "$@"\n' > "$tmp/k/ops/alpha-gate.sh"
    printf 'script:\n  - bash conformance/gates/gate-wiring/check.sh\n' > "$tmp/k/.gitlab-ci.yml"
    _expect FAIL "thin exec-alias of an UNWIRED gate" "$tmp/k"
    # (l) the path appears only in a COMMENT, not on an `exec` line -> RED (a mention is not wiring).
    mkdir -p "$tmp/l/conformance/gates/alpha" "$tmp/l/ops" "$tmp/l/conformance/gates/gate-wiring"
    printf '#!/usr/bin/env bash\n# see conformance/gates/alpha/run.sh for the real thing\necho hi\n' > "$tmp/l/ops/alpha-gate.sh"
    printf 'script:\n  - bash conformance/gates/alpha/run.sh\n  - bash conformance/gates/gate-wiring/check.sh\n' > "$tmp/l/.gitlab-ci.yml"
    _expect FAIL "gate that only MENTIONS a wired gate in a comment" "$tmp/l"
    # (l2) the same prose mention, but in the CI FILE rather than in a script `_ci_files` never scans.
    # This is the third instance of the shape: an actual invocation deleted, one comment left naming
    # the entrypoint, and the check greened with nothing executing. Comments are stripped to stop it.
    mkdir -p "$tmp/l2/conformance/gates/alpha" "$tmp/l2/conformance/gates/gate-wiring"
    printf 'script:\n  # run it with: bash conformance/gates/alpha/run.sh\n  - bash conformance/gates/gate-wiring/check.sh\n' > "$tmp/l2/.gitlab-ci.yml"
    _expect FAIL "entrypoint named ONLY in a CI comment (not called)" "$tmp/l2"
    # (l3) the control for (l2): the same line with the `#` removed IS wiring -> GREEN.
    mkdir -p "$tmp/l3/conformance/gates/alpha" "$tmp/l3/conformance/gates/gate-wiring"
    printf 'script:\n  # run it with: bash conformance/gates/alpha/run.sh\n  - bash conformance/gates/alpha/run.sh\n  - bash conformance/gates/gate-wiring/check.sh\n' > "$tmp/l3/.gitlab-ci.yml"
    _expect PASS "the same entrypoint actually called" "$tmp/l3"
    # (m) GitLab retired (#195): a gate wired ONLY in a GitHub workflow -> GREEN. Scanning the dead
    # file alone would have called this UNWIRED and pushed it back to a CI nobody runs.
    mkdir -p "$tmp/m/conformance/gates/alpha" "$tmp/m/conformance/gates/gate-wiring" "$tmp/m/.github/workflows"
    printf 'script:\n  - bash conformance/gates/gate-wiring/check.sh\n' > "$tmp/m/.gitlab-ci.yml"
    printf 'jobs:\n  x:\n    steps:\n      - run: bash conformance/gates/alpha/run.sh\n' > "$tmp/m/.github/workflows/internal.yml"
    _expect PASS "wired ONLY in a GitHub workflow" "$tmp/m"
    # (n) a gate wired in NEITHER -> RED, with the union in place (the control for (m)).
    mkdir -p "$tmp/n/conformance/gates/alpha" "$tmp/n/conformance/gates/gate-wiring" "$tmp/n/.github/workflows"
    printf 'script:\n  - bash conformance/gates/gate-wiring/check.sh\n' > "$tmp/n/.gitlab-ci.yml"
    printf 'jobs: {}\n' > "$tmp/n/.github/workflows/internal.yml"
    _expect FAIL "wired in neither CI file" "$tmp/n"
    echo "[self-test] PASS — RED is reachable for: an unwired conformance gate; an unwired OPS gate"
    echo "[self-test] WITH its UNWIRED line and FAIL summary printed (asserted on a real child process,"
    echo "[self-test] the form CI actually runs); a manual-only declaration with no reason; a missing CI"
    echo "[self-test] file; an empty gate set; an alias whose TARGET is unwired; and a gate that only"
    echo "[self-test] MENTIONS a wired one"
    echo "[self-test] Remaining limit: the DIRECTORY part is still a substring match, so a job naming"
    echo "[self-test] gates/alpha-extra/run.sh does not run gate alpha (case e, now RED), but a path that"
    echo "[self-test] merely CONTAINS gates/alpha/ plus an entrypoint would satisfy it. Three holes have"
    echo "[self-test] been closed in this shape and each is pinned above: the directory alone (guard line),"
    echo "[self-test] a superstring directory (case e), and a mention in a CI comment (case l2). The match"
    echo "[self-test] now requires the ENTRYPOINT on a comment-stripped line — still a mention, not a call."
    echo "[self-test] What it does catch is the live defect: a gate wired to NOTHING, and one named but"
}

case "${1:-}" in
    --self-test) _self_test; echo; echo "--- the real check ---"; _scan "$ROOT" ;;
    "")          _scan "$ROOT" ;;
    *)           echo "usage: $0 [--self-test]" >&2; exit 2 ;;
esac
