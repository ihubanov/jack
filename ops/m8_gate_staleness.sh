#!/usr/bin/env bash
# Is the M8 clean-container gate's PASS evidence still trustworthy? (#121/#123; reduced in #198/#196)
#
#   bash ops/m8_gate_staleness.sh             # OK(0) / STALE(1) / INDETERMINATE(3)
#   bash ops/m8_gate_staleness.sh --self-test # negative-controlled, all branches
#
# ## Why this check is now ONE assertion, not two axes (#196, #198)
#
# It used to check two axes against `gate_sha`:
#   axis 1 (SUBJECT) — the release surface (install.sh, …, Cargo.toml) must not outrun the evidence.
#   axis 2 (TEST)    — the gate runner must not have changed after the evidence.
#
# **Both are now REDUNDANT.** #198 made six evidence fields GENERATED and drift-checked in the
# pipeline that built the artifact (`ops/m8-evidence-generate.py --check`, job `m8-evidence-drift`),
# so a moved surface or a changed runner shows up as a FIELD drift that `--check` catches, NAMES, and
# tells you to fix with `--write`. And `--check` can be satisfied from a BRANCH while the old axis 1
# (compared against the MR's TARGET) could not — it was a wall whose verdict did not depend on the
# branch under review (#196). Removing the axes removes the wall.
#
# **Neither axis covered the one genuine residual.** Generation cannot answer whether the MANUAL A5
# verdict — the live turn's nonce — was taken under the CURRENT assertion. `--write` regenerates the
# `gate_runner_sha` FIELD while leaving the OLD nonce, so a `--check` green can sit over a verdict
# taken under an older runner: PROVISIONAL, silently. That is a fact about the branch's verdict, and
# a gate proving a real model turn happened must not be synthesisable from git metadata — so it is the
# one thing left to check, against a manual field recording the nonce's vintage.
#
#   STALE  iff  `verdict_runner_sha` (manual)  !=  `gate_runner_sha` (generated)
#
# The fix for a STALE is the manual A5 re-run, exactly as before.
set -euo pipefail

EVIDENCE=docs/gates/m8-clean-container-gate.evidence

# Operates on $PWD (a git repo). No `cd` here so the self-test can run it in a throwaway repo.
_check() {
  local runner verdict
  runner="$(sed -n 's/^gate_runner_sha:[[:space:]]*//p' "$EVIDENCE" 2>/dev/null | head -1)"
  verdict="$(sed -n 's/^verdict_runner_sha:[[:space:]]*//p' "$EVIDENCE" 2>/dev/null | head -1)"
  if [ -z "$runner" ]; then
    echo "INDETERMINATE: no 'gate_runner_sha:' line in $EVIDENCE (a generated field)."
    echo "  It is GENERATED from this tree: run 'python3 ops/m8-evidence-generate.py --write', then re-commit $EVIDENCE."
    return 3
  fi
  if [ -z "$verdict" ]; then
    echo "INDETERMINATE: no 'verdict_runner_sha:' line in $EVIDENCE."
    echo "  It records the GATE-RUNNER commit the current nonce was minted under — set it WITH the"
    echo "  nonce on each manual A5 re-run (generation cannot supply it: the turn is manual on purpose)."
    return 3
  fi
  if [ "$runner" != "$verdict" ]; then
    echo "STALE: the A5 verdict is PROVISIONAL — taken under gate runner ${verdict:0:10}, runner is now ${runner:0:10}."
    echo "  A verdict under the OLD assertion is provisional under the current one, and generation"
    echo "  cannot answer it: the nonce and the A5 turn are manual on purpose."
    echo "  gate_runner_sha:    ${runner:0:10}   (generated)"
    echo "  verdict_runner_sha: ${verdict:0:10}   (manual, set with the nonce)"
    echo "  fix: re-run 'bash ops/m8-clean-container-gate.sh --artifact <fresh tarball>', then set"
    echo "       nonce: and verdict_runner_sha: in $EVIDENCE"
    return 1
  fi
  echo "m8-gate-staleness: OK — the A5 verdict was taken under the current gate runner (${runner:0:10})"
  return 0
}

_self_test() {
  set +e   # the checks below return non-zero ON PURPOSE; they must not abort the test
  local tmp fails=0
  tmp="$(mktemp -d)"; trap 'rm -rf "${tmp:-}"' EXIT
  mkdir -p "$tmp/docs/gates"
  ev="$tmp/$EVIDENCE"
  # `check <runner> <verdict>` -> runs _check with those two field values; echoes the exit code.
  run() {
    printf 'gate_runner_sha: %s\nverdict_runner_sha: %s\n' "$1" "$2" > "$ev"
    ( cd "$tmp" && _check >/dev/null 2>&1 ); echo $?
  }
  ok()  { echo "  ok:   $1"; }
  bad() { echo "  FAIL: $1" >&2; fails=$((fails + 1)); }
  expect() { # <name> <want-code> <runner> <verdict>
    local got; got="$(run "$3" "$4")"
    [ "$got" = "$2" ] && ok "$1 (exit $got)" || bad "$1: want $2, got $got"
  }

  expect "verdict under the current runner is OK"       0 abc123 abc123
  expect "verdict under an OLDER runner is STALE"       1 abc123 def456
  # INDETERMINATE, not STALE: a missing field cannot be judged here.
  printf 'verdict_runner_sha: abc\n' > "$ev"; ( cd "$tmp" && _check >/dev/null 2>&1 ); [ $? -eq 3 ] && ok "missing gate_runner_sha -> INDETERMINATE" || bad "missing gate_runner_sha must be INDETERMINATE"
  printf 'gate_runner_sha: abc\n' > "$ev";    ( cd "$tmp" && _check >/dev/null 2>&1 ); [ $? -eq 3 ] && ok "missing verdict_runner_sha -> INDETERMINATE" || bad "missing verdict_runner_sha must be INDETERMINATE"

  [ "$fails" -eq 0 ] || { echo "SELF-TEST FAIL: $fails case(s)." >&2; exit 1; }
  echo "SELF-TEST PASS: a verdict under the current runner is OK; an older runner is STALE; a missing field is INDETERMINATE."
}

case "${1:-}" in
  --self-test) _self_test ;;
  "") cd "$(dirname "$0")/.."; _check ;;
  *) echo "usage: ops/m8_gate_staleness.sh [--self-test]" >&2; exit 2 ;;
esac
