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
set -uo pipefail

RESULTS="${TMPDIR:-/tmp}/combined-gates.results"
MODE="$1"
shift

if [ "$MODE" = "summary" ]; then
    if [ ! -f "$RESULTS" ]; then
        echo "combined-gates: ERROR — no gate ran at all"
        exit 1
    fi
    total=$(grep -c . "$RESULTS" || true)
    failed=$(grep -c '^FAIL ' "$RESULTS" || true)
    warned=$(grep -c '^WARN ' "$RESULTS" || true)
    echo "combined-gates: $total gate(s) ran, $failed failed, $warned advisory-failed"
    if [ "$failed" -gt 0 ]; then
        grep '^FAIL ' "$RESULTS" | sed 's/^FAIL /  FAILED: /'
    fi
    # An advisory gate is one that is `allow_failure: true` in the individual-job shape, so it is
    # printed loudly but does not get a vote on the job verdict.
    if [ "$warned" -gt 0 ]; then
        grep '^WARN ' "$RESULTS" | sed 's/^WARN /  ADVISORY FAILED (not gating): /'
    fi
    if [ "$total" -eq 0 ]; then
        echo "combined-gates: zero gates — vacuous, refusing"
        exit 1
    fi
    [ "$failed" -eq 0 ] || exit 1
    exit 0
fi

NAME="$1"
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
