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
    RED_BODY='echo boom >&2; false'
    GREEN_BODY='true'
    # Each case gets its OWN results file: reusing one leaks a previous case's FAIL into the next
    # summary, which is exactly how the first draft of this self-test reported a false failure.
    case_dir() { C="$(mktemp -d)"; }
    cleanup() { rm -rf "$C"; }

    # (a) on an MR it runs and its red VOTES.
    case_dir
    TMPDIR="$C" CI_PIPELINE_SOURCE=merge_request_event bash "$0" required-on-mr ci-freshness >"$C/a.out" 2>&1 <<<"$RED_BODY"
    grep -q "FAIL ci-freshness" "$C/a.out" || bad "an MR-only gate did not run and RED on an MR pipeline"
    TMPDIR="$C" CI_PIPELINE_SOURCE=merge_request_event bash "$0" summary >"$C/a.sum" 2>&1
    [ $? -eq 1 ] || bad "the MR red did not vote on the job verdict"
    grep -q "FAILED: ci-freshness" "$C/a.sum" || bad "summary did not NAME the failed gate"
    cleanup

    # (b) on a push it skips, does not vote, and is still reported. A passing sibling gate keeps the
    # pipeline non-vacuous, so this isolates the skip from case (c).
    case_dir
    TMPDIR="$C" CI_PIPELINE_SOURCE=push bash "$0" required-on-mr ci-freshness >"$C/b.out" 2>&1 <<<"$RED_BODY"
    grep -q "SKIP ci-freshness" "$C/b.out" || bad "an MR-only gate did not SKIP on a push pipeline"
    TMPDIR="$C" CI_PIPELINE_SOURCE=push bash "$0" required mr-closing-guard >"$C/b2.out" 2>&1 <<<"$GREEN_BODY"
    TMPDIR="$C" CI_PIPELINE_SOURCE=push bash "$0" summary >"$C/b.sum" 2>&1
    [ $? -eq 0 ] || bad "summary failed on a push pipeline whose only failing gate was a skipped MR-only one"
    grep -q "SKIPPED BY DESIGN: ci-freshness" "$C/b.sum" || bad "the skip was not reported as by design"
    grep -q "1 gate(s) ran" "$C/b.sum" || bad "the skip was counted as a gate that ran (only the sibling should count)"
    cleanup

    # (c) all-skip is still refused as vacuous.
    case_dir
    TMPDIR="$C" CI_PIPELINE_SOURCE=push bash "$0" required-on-mr ci-freshness >"$C/c.out" 2>&1 <<<"$GREEN_BODY"
    TMPDIR="$C" CI_PIPELINE_SOURCE=push bash "$0" summary >"$C/c.sum" 2>&1
    [ $? -eq 1 ] || bad "an all-skip pipeline was not refused as vacuous"
    grep -q "zero gates" "$C/c.sum" || bad "the vacuous refusal did not name zero gates"
    cleanup

    # (d) plain `required` still runs and REDs on a push (no skip).
    case_dir
    TMPDIR="$C" CI_PIPELINE_SOURCE=push bash "$0" required licence-coherence >"$C/d.out" 2>&1 <<<"$RED_BODY"
    grep -q "FAIL licence-coherence" "$C/d.out" || bad "plain `required` was skipped on a push"
    cleanup

    # (e) `advisory` still WARNs rather than FAILs.
    case_dir
    TMPDIR="$C" bash "$0" advisory m8-clean-container-gate-selftest >"$C/e.out" 2>&1 <<<"$RED_BODY"
    grep -q "WARN m8-clean-container-gate-selftest" "$C/e.out" || bad "`advisory` stopped WARNing"
    cleanup

    [ "$st" -eq 0 ] || { echo "SELF-TEST FAIL" >&2; exit 1; }
    echo "SELF-TEST PASS: an MR-only gate RUNS and REDs on an MR, SKIPs and is still reported on a push, and both older arms are untouched."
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
