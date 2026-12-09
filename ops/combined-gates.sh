#!/usr/bin/env bash
# #884 Part 2 — run the small CI gates inside ONE job, each printing its own verdict.
#
# WHY. On a typical MR pipeline the small gates cost ~16 runner-minutes, of which ~5 are pure
# per-job setup (measured 5-9 s each: container start, checkout, cache probe, teardown). The gates
# themselves are bash/python over the checkout. Folding deletes the setup multiplication but must
# NOT delete the per-gate verdict: a red has to keep NAMING the gate that failed, exactly as a red
# job did before — the rule #309 followed when it folded six gates into `lint-gates`.
#
# The gate's own steps are read from STDIN, so each gate keeps its exact (and multi-line) script,
# including the `--self-test` that proves it can still go RED. That self-test is why a broken gate
# reds the job (#884 proof c).
#
# USAGE, from the job's `script:` — the gate PATH stays in .gitlab-ci.yml, which is what
# conformance/gates/gate-wiring/check.sh scans for, so folding cannot unwire a gate:
#
#   bash ops/combined-gates.sh required licence-coherence <<'GATE'
#   bash conformance/gates/licence-coherence/run.sh --self-test
#   bash conformance/gates/licence-coherence/run.sh
#   GATE
#
#   bash ops/combined-gates.sh summary
#
# `required` failure REDs the job: `summary` exits 1. (Each call still exits 0 itself, because
# `set -e` in the job shell would otherwise abort before the remaining gates ran.) `advisory` is
# for a gate that is `allow_failure: true` today — folding it as required would silently PROMOTE
# it to blocking, which is a real semantic change hidden in a speed-up. `summary` also FAILS on
# zero gates run, because a folded job that executes nothing is a vacuous green.
#
# `required-on-mr` is for a gate whose pre-fold job was MERGE-REQUEST ONLY. It SKIPs (recorded as
# `SKIP`, never counted as a failure) on every other pipeline source, and gates as `required` on an
# MR. The fold made the job `when: always` on the default branch too, which is right for the
# path-gated members and wrong for an MR-only one: `ci-freshness` then read an unset
# CI_MERGE_REQUEST_DIFF_BASE_SHA and reddened main on EVERY push (#884 - main went red on the very
# merge that added the fold), while `mr-closing-guard` passed on two EMPTY variables, a vacuous
# green that reads as coverage which never ran. Before the fold BOTH jobs carried
# `if: $CI_PIPELINE_SOURCE == "merge_request_event"` and nothing else
# (git show 0a1aa2af4^:.gitlab-ci.yml). This mode restores exactly that rule, and prints the skip
# in `summary` so it is visible rather than a silent absence.
set -uo pipefail

RESULTS="${TMPDIR:-/tmp}/combined-gates.results"
MODE="$1"
shift

# `--self-test` (§6.4.1: a check only ever seen to pass is a claim). Drives the MR-only arm in BOTH
# directions on a throwaway TMPDIR, so a future edit cannot quietly turn the skip into a silent
# no-op (a gate skipped on an MR too) or leave it reddening main. Also re-proves the two older
# arms are untouched.
if [ "$MODE" = "--self-test" ]; then
    st=0
    bad() { echo "SELF-TEST FAIL: $*" >&2; st=1; }
    # The arms are driven from a `bash -e` script, exactly as the JOB runs them, and the script's
    # own exit status is read back. Both matter: the job executes under `set -e`, so a member that
    # exits non-zero for the WRONG reason aborts the job before `summary` and reds the pipeline.
    # Driving the arms without `-e` and only grepping the text (the first draft) could not see
    # that: mutant `exit 1` on the skip still PASSED, while under `-e` it re-broke main (#884).
    RED='echo boom >&2; false'
    GREEN='true'
    # Case dir + a helper that runs a case script with the job's shell options and returns its rc.
    case_dir() { C="$(mktemp -d)"; }
    cleanup() { rm -rf "$C"; }
    job() {  # job <script> <outfile> [source]
        local f="$1" out="$2" src="${3:-push}"
        TMPDIR="$C" CI_PIPELINE_SOURCE="$src" bash -euo pipefail "$f" >"$out" 2>&1
    }

    # (a) on an MR the gate RUNS, its red votes, and summary NAMES it.
    case_dir
    { printf '%s\n' "bash '$PWD/$0' required-on-mr ci-freshness <<'GATE'" "$RED" 'GATE'
      printf '%s\n' "bash '$PWD/$0' summary"; } >"$C/a.sh"
    job "$C/a.sh" "$C/a.out" merge_request_event; rc=$?
    [ "$rc" -eq 1 ] || bad "an MR red did not red the job (rc $rc, expected 1)"
    grep -q "FAIL ci-freshness" "$C/a.out" || bad "an MR-only gate did not run and RED on an MR pipeline"
    grep -q "FAILED: ci-freshness" "$C/a.out" || bad "summary did not NAME the failed gate"
    cleanup

    # (b) on a push the gate SKIPs, ITS OWN rc IS 0, it does not vote, and it is still reported.
    # The rc assertion is the point of this case: under `-e` a skip that exited 1 would abort here.
    case_dir
    { printf '%s\n' "bash '$PWD/$0' required-on-mr ci-freshness <<'GATE'" "$RED" 'GATE'; } >"$C/b0.sh"
    job "$C/b0.sh" "$C/b0.out"; rc=$?
    [ "$rc" -eq 0 ] || bad "the skip itself exited $rc — under the job's -e that aborts before summary"
    grep -q "SKIP ci-freshness" "$C/b0.out" || bad "an MR-only gate did not SKIP on a push pipeline"
    # And the whole job, under -e, with a passing sibling so the pipeline is not vacuous.
    { printf '%s\n' "bash '$PWD/$0' required-on-mr ci-freshness <<'GATE'" "$RED" 'GATE'
      printf '%s\n' "bash '$PWD/$0' required mr-closing-guard <<'GATE'" "$GREEN" 'GATE'
      printf '%s\n' "bash '$PWD/$0' summary"; } >"$C/b.sh"
    job "$C/b.sh" "$C/b.out"; rc=$?
    [ "$rc" -eq 0 ] || bad "the push job did not stay green with a skipped MR-only gate (rc $rc)"
    grep -q "SKIPPED BY DESIGN: ci-freshness" "$C/b.out" || bad "the skip was not reported as by design"
    grep -q "1 gate(s) ran" "$C/b.out" || bad "the skip was counted as a gate that ran (only the sibling should)"
    cleanup

    # (c) an all-skip pipeline is still refused as vacuous — by `summary`, not by an abort.
    case_dir
    { printf '%s\n' "bash '$PWD/$0' required-on-mr ci-freshness <<'GATE'" "$GREEN" 'GATE'
      printf '%s\n' "bash '$PWD/$0' summary"; } >"$C/c.sh"
    job "$C/c.sh" "$C/c.out"; rc=$?
    [ "$rc" -eq 1 ] || bad "an all-skip pipeline was not refused (rc $rc, expected 1)"
    grep -q "zero gates" "$C/c.out" || bad "the vacuous refusal did not name zero gates (an abort is not the refusal)"
    cleanup

    # (d) plain `required` is unchanged: it still runs and REDs on a push.
    case_dir
    { printf '%s\n' "bash '$PWD/$0' required licence-coherence <<'GATE'" "$RED" 'GATE'; } >"$C/d.sh"
    job "$C/d.sh" "$C/d.out"; rc=$?
    [ "$rc" -eq 0 ] || bad "a plain required gate's FAIL leaked as an abort instead of reaching summary"
    grep -q "FAIL licence-coherence" "$C/d.out" || bad "plain `required` was skipped on a push"
    cleanup

    # (e) `advisory` is unchanged: it WARNs rather than FAILs.
    case_dir
    { printf '%s\n' "bash '$PWD/$0' advisory m8-clean-container-gate-selftest <<'GATE'" "$RED" 'GATE'; } >"$C/e.sh"
    job "$C/e.sh" "$C/e.out"
    grep -q "WARN m8-clean-container-gate-selftest" "$C/e.out" || bad "`advisory` stopped WARNing"
    cleanup

    [ "$st" -eq 0 ] || { echo "SELF-TEST FAIL" >&2; exit 1; }
    echo "SELF-TEST PASS: under the job's -e an MR-only gate SKIPs with rc 0 on a push and still RUNS and REDs on an MR; plain required and advisory are untouched."
    exit 0
fi

if [ "$MODE" = "summary" ]; then
    if [ ! -f "$RESULTS" ]; then
        echo "combined-gates: ERROR — no gate ran at all"
        exit 1
    fi
    failed=$(grep -c '^FAIL ' "$RESULTS" || true)
    warned=$(grep -c '^WARN ' "$RESULTS" || true)
    skipped=$(grep -c '^SKIP ' "$RESULTS" || true)
    # `total` counts gates that actually EXECUTED: a skip is not a run, and counting it would let a
    # pipeline where everything skipped report as busy.
    total=$(( $(grep -c '^PASS ' "$RESULTS" || true) + failed + warned ))
    echo "combined-gates: $total gate(s) ran, $failed failed, $warned advisory-failed, $skipped skipped-by-design"
    if [ "$failed" -gt 0 ]; then
        grep '^FAIL ' "$RESULTS" | sed 's/^FAIL /  FAILED: /'
    fi
    # An advisory gate is one that is `allow_failure: true` in the individual-job shape, so it is
    # printed loudly but does not get a vote on the job verdict.
    if [ "$warned" -gt 0 ]; then
        grep '^WARN ' "$RESULTS" | sed 's/^WARN /  ADVISORY FAILED (not gating): /'
    fi
    # A skip is by DESIGN (the gate's pre-fold job was MR-only), so it is reported but never votes.
    if [ "$skipped" -gt 0 ]; then
        grep '^SKIP ' "$RESULTS" | sed 's/^SKIP /  SKIPPED BY DESIGN: /'
    fi
    if [ "$total" -eq 0 ]; then
        echo "combined-gates: zero gates — vacuous, refusing"
        exit 1
    fi
    [ "$failed" -eq 0 ] || exit 1
    exit 0
fi

NAME="$1"
# #884: an MR-only gate must not even TRY on a push pipeline — its MR variables are unset there, so
# it either reds main outright (ci-freshness) or passes vacuously on empty input (mr-closing-guard).
# Skipping is recorded, not silent, so the drop in coverage is visible in `summary`.
if [ "$MODE" = "required-on-mr" ] && [ "${CI_PIPELINE_SOURCE:-}" != "merge_request_event" ]; then
    echo "=== $NAME (required-on-mr) ==="
    echo "SKIP $NAME - merge-request-only gate, and CI_PIPELINE_SOURCE=${CI_PIPELINE_SOURCE:-unset}"
    echo "SKIP $NAME" >> "$RESULTS"
    exit 0
fi
echo "=== $NAME ($MODE) ==="
OUT="${TMPDIR:-/tmp}/combined-gates.${NAME}.log"
rc=0
# `-e` makes the gate stop at its first failing step, so `rc` is the gate's verdict, not the exit
# of whatever ran last. Output is kept whole on failure and echoed; a pass stays quiet.
bash -e -s >"$OUT" 2>&1 || rc=$?

if [ "$rc" -eq 0 ]; then
    echo "PASS $NAME"
    echo "PASS $NAME" >> "$RESULTS"
else
    cat "$OUT"
    # Advisory vs required decides the TOKEN, not just the message: `summary` counts only `FAIL`.
    # Writing `FAIL` for an advisory gate would re-gate it, which is exactly the semantics change
    # folding is supposed to preserve (m8-clean-container-gate-selftest is `allow_failure: true`).
    if [ "$MODE" = "advisory" ]; then
        echo "WARN $NAME (exit $rc) — advisory, not gating"
        echo "WARN $NAME" >> "$RESULTS"
    else
        echo "FAIL $NAME (exit $rc) — full gate log above"
        echo "FAIL $NAME" >> "$RESULTS"
    fi
fi
# The job verdict is `summary`'s; a failing gate must not abort the remaining ones.
exit 0
