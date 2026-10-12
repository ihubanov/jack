#!/usr/bin/env bash
# Docs gate (#137): the plan of record and the README must PRESENT beast/beast-sage as CORE.
#
#   ops/docs-gate.sh [root]        # check a tree (default: this repo root)
#   ops/docs-gate.sh --self-test   # prove each check FAILS on a tree that violates it
#
# WHY. A documentation change is only evidence if it is checkable — "someone read it" is not a
# gate (plan §6.4.1). Operator ruling 2026-10-12: beast / beast-sage is CORE of Jack, not
# deferrable, and ships (docs/operator-decisions.md). Before this gate the plan still carried the
# scope question as OPEN at §9 and the README did not mention the layer at all. This makes both
# properties mechanical:
#
#   1. README.md mentions the beast/SAGE layer — a reader can tell Jack has a memory/learning layer
#      at all. (Failed on the pre-#137 tree: zero mentions.)
#   2. JACK_REWRITE_PLAN.md asserts beast/beast-sage is CORE. (Failed on the pre-#137 tree.)
#   3. JACK_REWRITE_PLAN.md carries NO unresolved open question deferring beast/SAGE out of v1.
#      A line that names beast/SAGE with a deferral token (deferred / in scope for v1 / in v2)
#      FAILS unless the same line is struck through or marked RESOLVED. (Failed on the pre-#137
#      tree: §9 item 3 offered "beast/SAGE in v2".)
#
# A check you can only ever see pass is a claim, not a gate: `--self-test` runs every check against
# a tree built to violate it and proves the RED.
set -euo pipefail

SELF_DIR="$(cd "$(dirname "$0")" && pwd)"

# check_tree <root> -> prints failures on stderr; returns 1 if any check fails.
check_tree() {
  local root="${1%/}" fails=0
  local readme="$root/README.md" plan="$root/JACK_REWRITE_PLAN.md"

  # 1. README must mention the beast/SAGE layer.
  if [ ! -f "$readme" ]; then
    echo "FAIL: $readme is missing" >&2; fails=$((fails + 1))
  elif ! grep -qiE '\bbeast\b' "$readme"; then
    echo "FAIL: README.md does not mention the beast/SAGE layer — the public face is silent about the one part of Jack that is original work (#137)." >&2
    fails=$((fails + 1))
  fi

  # 2. The plan must assert beast/beast-sage is CORE.
  if [ ! -f "$plan" ]; then
    echo "FAIL: $plan is missing" >&2; fails=$((fails + 1))
  elif ! grep -qE '(beast|beast-sage|SAGE).{0,40}CORE|CORE.{0,40}(beast|beast-sage|SAGE)' "$plan"; then
    echo "FAIL: JACK_REWRITE_PLAN.md does not assert beast/beast-sage is CORE (#137 ruling)." >&2
    fails=$((fails + 1))
  fi

  # 3. No unresolved open question deferring beast/SAGE out of v1.
  local bad
  bad="$(grep -nE '(beast|SAGE)' "$plan" 2>/dev/null \
           | grep -iE 'deferred|in scope for v1|in v2' \
           | grep -vE 'RESOLVED|~~' || true)"
  if [ -n "$bad" ]; then
    echo "FAIL: JACK_REWRITE_PLAN.md still presents beast/SAGE scope as an OPEN question (#137 ruling closes it):" >&2
    printf '%s\n' "$bad" >&2
    fails=$((fails + 1))
  fi

  if [ "$fails" -eq 0 ]; then
    echo "docs-gate: PASS — README presents beast/SAGE; the plan asserts it CORE; no open deferral."
    return 0
  fi
  return 1
}

self_test() {
  local tmp fails=0
  tmp="$(mktemp -d)"; trap 'rm -rf "${tmp:-}"' EXIT
  ok()  { printf '  ok:   %s\n' "$1"; }
  bad() { printf '  FAIL: %s\n' "$1" >&2; fails=$((fails + 1)); }

  # good tree: passes all three.
  mkdir -p "$tmp/good"
  printf 'Jack is a CLI. What makes it more than a reimplementation is beast / beast-sage.\n' > "$tmp/good/README.md"
  { printf '| beast / beast-sage | **CORE — not deferrable** |\n'
    printf '3. ~~How much of SAGE/beast is in scope for v1~~ — RESOLVED: beast is CORE.\n'; } > "$tmp/good/JACK_REWRITE_PLAN.md"
  if check_tree "$tmp/good" >/dev/null 2>&1; then ok "good tree PASS"; else bad "good tree expected PASS"; fi

  # check 1 RED: README silent on beast.
  mkdir -p "$tmp/noreadme"; cp "$tmp/good/JACK_REWRITE_PLAN.md" "$tmp/noreadme/"
  printf 'Jack is a CLI with no mention of the layer.\n' > "$tmp/noreadme/README.md"
  if out="$(check_tree "$tmp/noreadme" 2>&1)"; then bad "check 1 expected RED"; else
    printf '%s' "$out" | grep -q 'does not mention the beast' && ok "README-silent RED — $(printf '%s' "$out" | grep -m1 FAIL)" || bad "check 1 wrong reason: $out"
  fi

  # check 2 RED: plan does not assert CORE.
  mkdir -p "$tmp/nocore"; cp "$tmp/good/README.md" "$tmp/nocore/"
  printf '| beast / beast-sage | Crown jewel |\n' > "$tmp/nocore/JACK_REWRITE_PLAN.md"
  if out="$(check_tree "$tmp/nocore" 2>&1)"; then bad "check 2 expected RED"; else
    printf '%s' "$out" | grep -q 'does not assert beast/beast-sage is CORE' && ok "no-CORE RED — $(printf '%s' "$out" | grep -m1 FAIL)" || bad "check 2 wrong reason: $out"
  fi

  # check 3 RED: an unresolved deferral line.
  mkdir -p "$tmp/defer"; cp "$tmp/good/README.md" "$tmp/defer/"
  { printf '| beast / beast-sage | **CORE** |\n'
    printf '3. **How much of SAGE/beast is in scope for v1** vs deferred: ... beast/SAGE in v2.\n'; } > "$tmp/defer/JACK_REWRITE_PLAN.md"
  if out="$(check_tree "$tmp/defer" 2>&1)"; then bad "check 3 expected RED"; else
    printf '%s' "$out" | grep -q 'OPEN question' && ok "open-deferral RED — $(printf '%s' "$out" | grep -m1 FAIL)" || bad "check 3 wrong reason: $out"
  fi

  [ "$fails" -eq 0 ] || { echo "SELF-TEST FAIL: $fails case(s)." >&2; exit 1; }
  echo "SELF-TEST PASS: each of the three checks goes RED on a tree that violates it, GREEN on a clean one."
}

case "${1:-}" in
  --self-test) self_test; exit 0 ;;
  --help|-h)   echo "usage: ops/docs-gate.sh [root] | --self-test" >&2; exit 2 ;;
  *)           check_tree "${1:-$(cd "$SELF_DIR/.." && pwd)}" ;;
esac
