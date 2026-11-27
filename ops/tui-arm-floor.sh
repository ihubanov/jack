#!/usr/bin/env bash
# #586 — count the `tui::tests::` arms that RAN, out of a trace that OTHER writers also write to.
#
# WHY THIS EXISTS. `test` guards that jack-tui's `tui::tests` module actually executed by counting
# result rows in `target/test-trace.log`:
#
#     n=$(grep -c '^test tui::tests::' target/test-trace.log || true)
#
# That anchor is a claim about BYTE POSITION, and the trace is a MERGED stream: libtest's own
# stdout and the raw fd-2 `witness()` output of the tests under it land in the same file
# (`stderr=subprocess.STDOUT` in `scripts/ci-test-integrity.py`). libtest announces a test before it
# runs — `test <name> ... ` with NO newline — and the test body then writes its witness. Those are
# separate syscalls from separate threads, so the order is not fixed. On pipeline 10539 (job
# 254048) the witness's payload, libtest's `test ...` prefix and the witness's own `\n` landed as
#
#     #513 live status row: "…"test tui::tests::join_rows_joins_a_soft_wrap_and_trims_padding ...
#     ok
#
# The arm DID run and DID pass, but its result row no longer began at column 0, so the anchored
# grep counted 146 instead of 147 and the floor guard refused a correct run. The sibling trace on
# pipeline 10543 (job 254261) interleaved the other way and counted 147 — same tree, same arms.
#
# WHAT THIS CHANGES. The count is by ARM NAME, not by line position: every `test tui::tests::<name>
# ...` occurrence anywhere in the trace, deduplicated by name. A witness line glued to the front of
# a result row can no longer hide that row, and dedup means a doubled row cannot inflate the count.
# The invariant the floor expresses is "how many of the module's arms did libtest announce", which
# is a property of the run, not of where a newline happened to land.
#
# WHAT THIS DOES NOT COVER, stated plainly. Counting ANNOUNCED arms cannot, on its own, tell a
# finished arm from one that started and hung; that is why the guard is not the only gate — the
# suite's own exit status reds the job on any FAILED/aborted arm, a hang reds it by job timeout,
# and `crates/jack-tui/src/tui.rs`'s `witness()` now emits its newline in the SAME write as its
# payload (#586) so this merge cannot produce the glued shape in the first place. Both halves are
# kept: the writer stops creating the glue, and the counter stops being defeated by it.
#
# Usage:
#   tui-arm-floor.sh <trace> <floor>   gate a real run; prints the arm count on success
#   tui-arm-floor.sh --self-test       prove the RED and GREEN branches both fire
set -u

# Distinct `tui::tests::<name>` arms announced anywhere in the trace. Deduplicated by name so an
# arm reported twice counts once, and unanchored so a glued witness cannot hide the row.
_count_arms() { # $1 = trace
  grep -oE 'test tui::tests::[A-Za-z0-9_:]+ \.\.\.' "$1" 2>/dev/null | sort -u | wc -l | tr -d ' '
}

# The OLD rule, kept only so --self-test can demonstrate the #586 shape defeats it. Never used to
# gate a run: it is the defect this script replaces.
_count_anchored() { # $1 = trace
  grep -c '^test tui::tests::' "$1" 2>/dev/null || true
}

_require_min_gates() { # $1 = observed arm count, $2 = floor
  if [ "$1" -lt "$2" ]; then
    echo "tui arms: only $1 compiled, floor is $2 — the tui::tests module did not run (#369)"
    return 1
  fi
}

_self_test() {
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  rc=0

  # (1) A vacuous (0-arm) trace must be REJECTED — the #369 non-vacuity case.
  : > "$tmp/empty.log"
  n=$(_count_arms "$tmp/empty.log")
  if _require_min_gates "$n" 2; then
    echo "SELFTEST FAILED: the guard accepted a 0-arm trace"; rc=1
  else
    echo "self-test ok: a 0-arm trace is rejected"
  fi

  # (2) The #586 shape: a witness glued to the front of a result row. Byte-for-byte the pipeline
  #     10539 interleaving, including the result token arriving on the NEXT line (where the
  #     witness's own trailing newline landed). The arm RAN — the name-based count must see it.
  {
    printf '%s' '#513 live status row: "x"test tui::tests::join_rows_joins_a_soft_wrap_and_trims_padding ... '
    printf '\n'
    printf 'ok\n'
    printf 'test tui::tests::markdown_headings_are_bold_and_underlined ... ok\n'
  } > "$tmp/glued.log"
  anchored=$(_count_anchored "$tmp/glued.log")
  names=$(_count_arms "$tmp/glued.log")
  if [ "$anchored" -ne 1 ]; then
    echo "SELFTEST FAILED: the fixture does not reproduce #586 (anchored count $anchored, want 1)"; rc=1
  elif [ "$names" -ne 2 ]; then
    echo "SELFTEST FAILED: the name-based count missed the glued arm ($names, want 2)"; rc=1
  elif ! _require_min_gates "$names" 2; then
    echo "SELFTEST FAILED: the guard rejected a trace whose arms all ran"; rc=1
  else
    echo "self-test ok: a witness glued to a result row no longer hides the arm (anchored=$anchored, names=$names)"
  fi

  # (3) A trace that GENUINELY lost an arm must still be REJECTED. Without this the fix would be
  #     indistinguishable from lowering the floor: only the glued arm is recovered, never a real
  #     loss, because a missing arm has no name in the trace at all.
  if _require_min_gates "$names" 3; then
    echo "SELFTEST FAILED: the guard accepted a trace that lost an arm (floor 3, counted $names)"; rc=1
  else
    echo "self-test ok: a genuinely absent arm is still rejected"
  fi

  # (4) The exact floor is ACCEPTED — the guard is a strict `-lt`, so adding arms never needs an
  #     edit and a count equal to the floor is not a violation.
  if ! _require_min_gates "$names" 2; then
    echo "SELFTEST FAILED: the guard rejected a count exactly equal to the floor"; rc=1
  else
    echo "self-test ok: a count exactly equal to the floor is accepted"
  fi

  return $rc
}

if [ "${1:---usage}" = "--self-test" ]; then
  _self_test
  exit $?
fi

TRACE="${1:?usage: tui-arm-floor.sh <trace> <floor> | --self-test}"
FLOOR="${2:?usage: tui-arm-floor.sh <trace> <floor> | --self-test}"

if [ ! -f "$TRACE" ]; then
  # A missing trace is not "0 arms": `cargo test` never ran, which is the same refusal by another
  # road. Say which one it is so a red names its cause.
  echo "tui arms: no trace at $TRACE — the suite produced no output, floor is $FLOOR"
  exit 1
fi

n=$(_count_arms "$TRACE")
_require_min_gates "$n" "$FLOOR" || exit 1
echo "tui arms: $n tui::tests arms ran in the required test job"
