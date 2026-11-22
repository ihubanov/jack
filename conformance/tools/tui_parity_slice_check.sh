#!/usr/bin/env bash
# The #295 look-and-feel slice comparison, STRICT (#662).
#
# Until 2026-11-22 this comparison TOLERATED exit 1 (DIFFERENT): "for a look-and-feel
# slice, DIFFERENT is the deliverable, and the row lines say exactly what moved". The
# operator's decision is that a tolerated DIFFERENT is the *green pipeline that never
# ran the check* pattern — it cost a build step per TUI MR and could never red
# anything, because the operand it compared against was itself stale (`002-` carried
# a row the harness stopped painting in `a31ae1e44`, so the arm read DIFFERENT on
# every run and no reader could tell that from a moved render). So DIFFERENT is now a
# FAILURE.
#
# WHAT A LANE DOES WHEN THIS TURNS IT RED. A red here means the render moved relative
# to the newest committed chain entry. If the move is INTENDED, the fix is to
# RE-RECORD THE OPERAND BY SCRIPT from this job's own artifact — never to widen this
# comparison, edit a grid by hand, or skip the step. The recipe is the one that
# produced `003-main-g2eecdcb7`: take `artifacts/tui-capture-160x40/capture/*` from the
# job, confirm its `capture`/`capture-b` pair is byte-identical (the determinism
# precondition), drop it in as the next numbered entry `NNN-main-g<sha>/` with a README
# row and a provenance row naming the job, and push. Then this step compares the new
# capture against the new entry and reads IDENTICAL.
#
#   usage: tui_parity_slice_check.sh BEFORE_DIR AFTER_DIR
#   usage: tui_parity_slice_check.sh --negative-control BEFORE_DIR AFTER_DIR
#
# exit 0 = IDENTICAL — the only passing outcome
# exit 1 = DIFFERENT — a render moved and was not re-recorded (or the control proved
#                     this check can red)
# exit 2 = incomparable, or no verdict line — a harness defect, never a pass
#
# rc alone cannot carry that contract. The gate's comparability guards exit through
# `refuse()` (status 2) and its argument guards through `sys.exit(<str>)` (status 1),
# and BOTH exit before `run_capture_diff` prints anything — so a refusal shares status
# 1 with a genuine DIFFERENT while emitting no verdict line at all. The printed
# `CAPTURE DIFF:` line is therefore the discriminator, and rc is only a cross-check
# against it.
set -u

here="$(cd "$(dirname "$0")" && pwd)"
gate="$here/tui_parity_gate.py"
py="${PTYENV_PY:-/tmp/ptyenv/bin/python}"
[ -x "$py" ] || py="python3"

# Compare two capture directories through the gate, echo its output, and reduce it to
# this contract: 0 IDENTICAL, 1 DIFFERENT, 2 anything else.
compare() {  # before after logfile
    "$py" "$gate" --diff "$1" "$2" >"$3" 2>&1
    local rc=$?
    cat "$3"
    if [ "$rc" -eq 2 ]; then
        echo "SLICE CAPTURE DIFF: incomparable (gate exit 2) — a harness defect, not a moved render" >&2
        return 2
    fi
    if ! grep -qE "CAPTURE DIFF: (IDENTICAL|DIFFERENT)" "$3"; then
        echo "SLICE CAPTURE DIFF: no CAPTURE DIFF verdict line (gate exit $rc) — incomparable capture" >&2
        return 2
    fi
    if grep -q "CAPTURE DIFF: DIFFERENT" "$3"; then
        return 1
    fi
    return 0
}

if [ "$#" -eq 3 ] && [ "$1" = "--negative-control" ]; then
    # The control that keeps this check honest. A strict comparison that has only ever
    # been seen GREEN is not evidence: it must be shown to RED on an operand that
    # genuinely moved. Perturb ONE character of one row of a COPY of the after-side and
    # require the same code path to report DIFFERENT (exit 1). Exit 0 only if the
    # control behaved — if the perturbed copy reads IDENTICAL, the check is vacuous and
    # this step must fail.
    before="$2"
    after="$3"
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    cp -a "$after" "$tmp/perturbed"
    if ! python3 - "$tmp/perturbed" <<'PY'
import json, os, re, sys

d = sys.argv[1]
with open(os.path.join(d, "manifest.json")) as f:
    manifest = json.load(f)
label = manifest["script"][0]
# Mirror the gate's `_step_stem`, so the control perturbs the file the gate will read.
stem = re.sub(r"[^A-Za-z0-9]+", "-", label).strip("-")
path = os.path.join(d, stem + ".txt")
with open(path) as f:
    rows = f.read().rstrip("\n").split("\n")
rows[0] = rows[0][:-1] + ("X" if rows[0][-1:] != "X" else "Y")
with open(path, "w") as f:
    f.write("\n".join(rows))
PY
    then
        echo "SLICE NEGATIVE CONTROL: could not perturb the after-side copy — the control did not run" >&2
        exit 2
    fi
    compare "$before" "$tmp/perturbed" "$tmp/log"
    rc=$?
    if [ "$rc" -ne 1 ]; then
        echo "SLICE NEGATIVE CONTROL: a one-row perturbation read rc=$rc, not 1 —" \
             "the strict comparison is VACUOUS and cannot be trusted to red a moved render" >&2
        exit 2
    fi
    grep -q "CAPTURE DIFF: DIFFERENT" "$tmp/log" || {
        echo "SLICE NEGATIVE CONTROL: rc=1 but no DIFFERENT verdict line" >&2
        exit 2
    }
    echo "SLICE NEGATIVE CONTROL OK: a one-row perturbation of the after-side reads DIFFERENT (exit 1)"
    echo "SLICE NEGATIVE CONTROL OK: the same code path therefore CAN red a moved render"
    exit 0
fi

if [ "$#" -ne 2 ]; then
    echo "usage: tui_parity_slice_check.sh BEFORE_DIR AFTER_DIR" >&2
    echo "       tui_parity_slice_check.sh --negative-control BEFORE_DIR AFTER_DIR" >&2
    exit 2
fi

log="$(mktemp)"
trap 'rm -f "$log"' EXIT
compare "$1" "$2" "$log"
rc=$?
case "$rc" in
    0)
        echo "SLICE CAPTURE DIFF: IDENTICAL — the operand and this job's capture agree"
        exit 0
        ;;
    1)
        echo "SLICE CAPTURE DIFF: DIFFERENT — THE RENDER MOVED."
        echo "  This is a FAILURE now, not a deliverable (#662). If the move is intended,"
        echo "  re-record the operand BY SCRIPT from this job's artifact:"
        echo "    artifacts/tui-capture-160x40/capture/* -> the next NNN-main-g<sha>/ entry,"
        echo "  after confirming capture == capture-b byte-for-byte, plus a README row and a"
        echo "  provenance row naming this job. Do not widen this comparison or edit a grid."
        exit 1
        ;;
    *)
        exit 2
        ;;
esac
