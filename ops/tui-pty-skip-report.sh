#!/usr/bin/env bash
# #330 — a SKIPPED gate is reported as SKIPPED, never as a pass.
#
# WHY THIS EXISTS. The `feature-tui` job's non-vacuity guard counted `cargo test -- --list` rows,
# and libtest prints an `#[ignore]`d test exactly like a live one (`name: test`). So the count could
# not tell "71 ran + 5 skipped" from "76 ran", and a drift that moved a live acceptance row to
# `#[ignore]` stayed green. The issue's acceptance is not "fewer ignores"; it is that a skip is
# VISIBLE and cannot be mistaken for evidence.
#
# WHAT THIS DOES. It reads the RUN log (not `--list`), takes libtest's own summary line for the
# counts, prints every skipped gate with its reason under a `SKIPPED` heading, and enforces two
# things that a silently-added `#[ignore]` cannot satisfy:
#
#   1. ALLOWLIST — the set of ignored gate NAMES must be a SUBSET of the constant below. An added
#      `#[ignore]` renames/extends the set and REDs here, because the allowed set is a literal in
#      this file, not derived from the suite (a derived allowlist moves both sides together and can
#      never fire).
#   2. TRACKER — every allowed skip's reason must name an issue (`#<digits>`). A skip whose reason
#      is prose cannot be found again by whoever inherits the row.
#
# Both are proven reachable by `--self-test` below: it feeds synthetic logs that ADD an ignored
# gate, DROP the tracker, and VANISH the summary, and asserts each one REDs. A guard only ever
# seen to pass is a claim, not a gate.
#
# Usage:
#   tui-pty-skip-report.sh <log>          report + gate against the real run log
#   tui-pty-skip-report.sh --self-test    prove every RED branch fires
#
# NOTE for the #331 lane: BOTH child-notice rows this file used to allowlist are now LIVE —
# `accept_306_milestone_is_posted_without_a_prompt` with the #331 surface wire, and
# `accept_306_stalled_child_is_flagged_not_cancelled` when the stall watcher landed — so their
# lines are gone. The third #306 row, `accept_306_live_status_lines_show_running_children`, was
# always ABSENT: it is LIVE at main (its green is evidence), so allowlisting it would let a later
# re-ignore of it pass silently — the exact defect this gate exists to stop.
set -u

MODE="${1:---usage}"
LOG="${1:-}"

# The ONLY gates permitted to be `#[ignore]`d in crates/jack-cli/tests/tui_pty.rs.
# Each names the tracker that must land before it can be un-ignored (#330's "fixed or tracked").
ALLOWED="
accept_303_thread_tier_objective_switch_and_done
"

# Print every skipped gate (with reason) and count it. Sets SKIPPED_COUNT and emits one line per
# skip in a stable shape so the trace is greppable on its own.
_report_skips() { # $1 = log
  SKIPPED_COUNT=0
  echo "SKIPPED GATES (#330) — these did NOT run; a green pipeline is not evidence for them:"
  # libtest run lines: `test <name> ... ignored, <reason>`
  while IFS= read -r line; do
    name="$(printf '%s' "$line" | sed -nE 's/^test ([^ ]+) \.\.\. ignored.*/\1/p')"
    reason="$(printf '%s' "$line" | sed -nE 's/^test [^ ]+ \.\.\. ignored, //p')"
    [ -n "$name" ] || continue
    SKIPPED_COUNT=$((SKIPPED_COUNT + 1))
    printf '  SKIPPED  %s — %s\n' "$name" "${reason:-<no reason given>}"
  done < <(grep -E '^test [^ ]+ \.\.\. ignored' "$1" 2>/dev/null || true)
  if [ "$SKIPPED_COUNT" -eq 0 ]; then
    echo "  (none)"
  fi
  # Stale-entry report (non-fatal): an ALLOWED name that did NOT run as skipped has been un-ignored
  # (progress — delete its line) or renamed (the allowlist no longer matches the suite). Printed so
  # the rot is visible on every run without turning a cross-lane un-ignore into a red here.
  while IFS= read -r a; do
    [ -n "$a" ] || continue
    grep -qE "^test ${a} \.\.\. ignored" "$1" 2>/dev/null \
      || echo "  NOTE     $a is allowlisted but did NOT run as skipped — if it is live now, delete its ALLOWED line"
  done <<EOF
$ALLOWED
EOF
}

# Gate the skip set. Returns 1 with a named reason on the first violation.
_gate_skips() { # $1 = log
  local fail=0 line name reason allowed
  while IFS= read -r line; do
    name="$(printf '%s' "$line" | sed -nE 's/^test ([^ ]+) \.\.\. ignored.*/\1/p')"
    reason="$(printf '%s' "$line" | sed -nE 's/^test [^ ]+ \.\.\. ignored, //p')"
    [ -n "$name" ] || continue
    if ! printf '%s\n' "$ALLOWED" | grep -qx "$name"; then
      echo "RED: '$name' is #[ignore]d but is NOT in this script's ALLOWED list (#330)."
      echo "     Either fix the gate and drop its #[ignore], or add it here AND open a tracking"
      echo "     issue whose number goes in the #[ignore] reason. A skip nobody named is a lost test."
      fail=1
      continue
    fi
    if ! printf '%s' "$reason" | grep -qE '#[0-9]+'; then
      echo "RED: '$name' is skipped with a reason that names no issue: '${reason:-<empty>}' (#330)."
      echo "     The reason must carry #<issue> so the row can be found after this pipeline is gone."
      fail=1
    fi
  done < <(grep -E '^test [^ ]+ \.\.\. ignored' "$1" 2>/dev/null || true)
  return "$fail"
}

# The run's own summary. `--list` cannot be used: it prints ignored rows as live ones (the defect).
_summary_counts() { # $1 = log -> "<passed> <ignored>"
  local summary
  summary="$(grep -E '^test result:' "$1" 2>/dev/null | tail -1)"
  if [ -z "$summary" ]; then
    echo ""
    return 0
  fi
  printf '%s %s\n' \
    "$(printf '%s' "$summary" | sed -nE 's/.* ([0-9]+) passed.*/\1/p')" \
    "$(printf '%s' "$summary" | sed -nE 's/.* ([0-9]+) ignored.*/\1/p')"
}

_self_test() {
  local tmp fail=0 out saved_allowed
  out="$(mktemp)"
  tmp="$(mktemp -d)"

  # (a) a well-formed run: one allowed skip with a tracker, one live pass. Must PASS, and an
  # allowlisted row that did NOT run as skipped must be reported stale (the ratchet's progress
  # branch). The ghost is injected into ALLOWED for this arm only — the real list stays honest, so
  # deleting a now-live row cannot silently remove the branch's only witness.
  saved_allowed="$ALLOWED"
  ALLOWED="$ALLOWED
zz_ghost_gate"
  printf 'test a_live_gate ... ok\ntest accept_303_thread_tier_objective_switch_and_done ... ignored, objective restore after thread switch not implemented (#303)\ntest result: ok. 70 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out\n' >"$tmp/good.log"
  if _report_skips "$tmp/good.log" >"$out" 2>&1 && _gate_skips "$tmp/good.log" >>"$out" 2>&1; then
    :
  else
    echo "SELFTEST FAILED: a well-formed skip set was rejected: $(cat "$out")"
    fail=1
  fi
  if ! grep -q 'SKIPPED  accept_303_thread_tier_objective_switch_and_done' "$out"; then
    echo "SELFTEST FAILED: the skip was not printed as SKIPPED"
    fail=1
  fi
  if ! grep -q 'NOTE     zz_ghost_gate' "$out"; then
    echo "SELFTEST FAILED: an allowlisted row that did not run as skipped was not reported stale"
    fail=1
  fi
  ALLOWED="$saved_allowed"

  # (b) an ADDED ignore that is not allowlisted. Must RED.
  printf 'test a_live_gate ... ok\ntest some_new_gate ... ignored, not done yet\ntest result: ok. 70 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out\n' >"$tmp/added.log"
  if _gate_skips "$tmp/added.log" >"$out" 2>&1; then
    echo "SELFTEST FAILED: an un-allowlisted #[ignore] was accepted"
    fail=1
  fi
  grep -q 'NOT in this script.s ALLOWED list' "$out" || {
    echo "SELFTEST FAILED: the un-allowlisted RED did not name the allowlist"; fail=1; }

  # (c) an allowlisted skip whose reason names no tracker. Must RED.
  printf 'test accept_303_thread_tier_objective_switch_and_done ... ignored, someday\ntest result: ok. 70 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out\n' >"$tmp/notracker.log"
  if _gate_skips "$tmp/notracker.log" >"$out" 2>&1; then
    echo "SELFTEST FAILED: a skip with no tracker in its reason was accepted"
    fail=1
  fi
  grep -q 'names no issue' "$out" || {
    echo "SELFTEST FAILED: the no-tracker RED did not say why"; fail=1; }

  # (d) a log with NO summary line (a vacuous run — e.g. the target compiled to zero tests).
  printf '' >"$tmp/empty.log"
  if [ -n "$(_summary_counts "$tmp/empty.log")" ]; then
    echo "SELFTEST FAILED: an empty log produced counts, so a vacuous run would read as measured"
    fail=1
  fi

  rm -rf "$tmp" "$out"
  if [ "$fail" -ne 0 ]; then
    echo "SELFTEST FAILED"
    return 1
  fi
  echo "SELFTEST PASS: a well-formed skip set passes; an added ignore, a tracker-less reason and a vacuous log each go RED."
  return 0
}

case "$MODE" in
  --self-test)
    _self_test
    exit $?
    ;;
  --usage | "")
    echo "usage: $0 <cargo-test-log> | --self-test" >&2
    exit 2
    ;;
esac

if [ ! -r "$LOG" ]; then
  echo "RED: run log '$LOG' is missing or unreadable — cannot tell skipped from passed (#330)." >&2
  exit 1
fi

counts="$(_summary_counts "$LOG")"
if [ -z "$counts" ]; then
  echo "RED: no 'test result:' summary in '$LOG' — the pty target ran NOTHING (#330)." >&2
  echo "     A run with zero tests is a vacuous pass, not coverage." >&2
  exit 1
fi
passed="${counts%% *}"
ignored="${counts##* }"
echo "tui_pty: ${passed:-0} passed, ${ignored:-0} skipped (from the RUN summary, not --list)"

_report_skips "$LOG"
_gate_skips "$LOG" || exit 1
echo "OK: every skipped gate is allowlisted and names its tracker (#330)."
