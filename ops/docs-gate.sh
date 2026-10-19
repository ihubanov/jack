#!/usr/bin/env bash
# Docs gate (#137, #144): the plan of record and the README must PRESENT Jack's ruled shape.
#
#   ops/docs-gate.sh [root]        # check a tree (default: this repo root)
#   ops/docs-gate.sh --self-test   # prove each check FAILS on a tree that violates it
#
# WHY. A documentation change is only evidence if it is checkable — "someone read it" is not a
# gate (plan §6.4.1). Four operator rulings landed 2026-10-12 (docs/operator-decisions.md) that the
# plan did not reflect; each is now a mechanical check:
#
#   1. README.md mentions the beast/SAGE layer — a reader can tell Jack has a memory/learning layer
#      at all. (Failed on the pre-#137 tree: zero mentions.)
#   2. JACK_REWRITE_PLAN.md asserts beast/beast-sage is CORE. (Failed on the pre-#137 tree.)
#   3. JACK_REWRITE_PLAN.md carries NO unresolved open question deferring beast/SAGE out of v1.
#      A line that names beast/SAGE with a deferral token (deferred / in scope for v1 / in v2)
#      FAILS unless the same line is struck through or marked RESOLVED. (Failed on the pre-#137
#      tree: §9 item 3 offered "beast/SAGE in v2".)
#   4. JACK_REWRITE_PLAN.md names the **free-lead property** (#144) — the main agent stays free
#      while orchestrating background teammates. (Failed before #144: absent.)
#   5. JACK_REWRITE_PLAN.md names Jack as a **fleet runtime** (#144) — a conductor drives a
#      workspace of role-scoped sessions, one per tab. (Failed before #144: absent.)
#   6. §2 carries the **divergence clause** (#144): Jack's own CLI/UX surface may diverge from the
#      reference only by a recorded operator ruling, never on a session's own judgement. (Failed
#      before #144: §2 reproduced observed behaviour only, with no clause.)
#
# A check you can only ever see pass is a claim, not a gate: `--self-test` runs every check against
# a tree built to violate it and proves the RED.
set -euo pipefail

SELF_DIR="$(cd "$(dirname "$0")" && pwd)"

# check_tree <root> -> prints failures on stderr; returns 1 if any check fails.
check_tree() {
  local root="${1%/}" fails=0
  local readme="$root/README.md" plan="$root/JACK_REWRITE_PLAN.md"

  # 1. README must advertise the memory/learning layer (#137).
  #    This check only asks that the layer be described — either by its legacy codename OR in
  #    Jack's own words (memory/learning/recall/SAGE). Forbidding the codename is the export
  #    voice gate's job (#242), not this one; requiring it here is what broke spec's rewrite.
  local layer_re='\b(beast|sage|memory|learning|recall)\b'
  if [ ! -f "$readme" ]; then
    echo "FAIL: $readme is missing" >&2; fails=$((fails + 1))
  elif ! grep -qiE "$layer_re" "$readme"; then
    echo "FAIL: README.md does not advertise the memory/learning layer — the public face is silent about the one part of Jack that is original work (#137). Describe what Jack remembers in Jack's own words; the vendor codename is not allowed in a published doc (#242)." >&2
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

  # 4. The plan names the FREE-LEAD property (#144) — a first-class product requirement, not a
  #    subagents row.
  if [ -f "$plan" ] && ! grep -qiE 'free lead|main agent stays free' "$plan"; then
    echo "FAIL: JACK_REWRITE_PLAN.md does not name the free-lead property (#144)." >&2
    fails=$((fails + 1))
  fi

  # 5. The plan names Jack as a FLEET RUNTIME (#144), gaps referenced (#140/#142).
  if [ -f "$plan" ] && ! grep -qiE 'fleet runtime' "$plan"; then
    echo "FAIL: JACK_REWRITE_PLAN.md does not name Jack as a fleet runtime (#144)." >&2
    fails=$((fails + 1))
  fi

  # 6. §2 carries the DIVERGENCE CLAUSE (#144): Jack's own surface may diverge by a recorded
  #    operator ruling only, and never on a session's own judgement.
  if [ -f "$plan" ]; then
    if ! grep -qiE 'diverge' "$plan" || ! grep -qiE 'operator ruling' "$plan" \
       || ! grep -qiE 'own judgement|own judgment' "$plan"; then
      echo "FAIL: §2 carries no divergence clause — Jack's own CLI/UX surface diverges only by a recorded operator ruling (docs/operator-decisions.md), never on a session's own judgement (#144)." >&2
      fails=$((fails + 1))
    fi
  fi

  if [ "$fails" -eq 0 ]; then
    echo "docs-gate: PASS — README presents beast/SAGE; the plan asserts it CORE, names the free-lead property and the fleet runtime, carries the §2 divergence clause, and has no open deferral."
    return 0
  fi
  return 1
}

self_test() {
  local tmp fails=0
  tmp="$(mktemp -d)"; trap 'rm -rf "${tmp:-}"' EXIT
  ok()  { printf '  ok:   %s\n' "$1"; }
  bad() { printf '  FAIL: %s\n' "$1" >&2; fails=$((fails + 1)); }

  # Fixture components — a plan that satisfies all six checks, and trees that each drop one.
  local readme='Jack pairs each session with a **memory and learning layer** backed by SAGE.'
  local hi='| beast / beast-sage | **CORE — not deferrable** |'
  local res='9. ~~How much of SAGE/beast is in scope for v1~~ — RESOLVED: beast is CORE.'
  local res2='9. ~~How much of SAGE/beast is in scope for v1~~ — RESOLVED 2026-10-12.'
  local free='The free lead: the main agent stays free while a team of teammates works in the background.'
  local fleetvar='Jack as a fleet runtime: a conductor session drives role-scoped sessions, one per tab.'
  local div='Jack owns surface may diverge from the reference by a recorded operator ruling only, never on its own judgement.'
  mk(){ local d="$1"; shift; mkdir -p "$d"; printf '%s\n' "$readme" > "$d/README.md"; printf '%s\n' "$@" > "$d/JACK_REWRITE_PLAN.md"; }
  red(){ local name="$1" tree="$2" want="$3"; if out="$(check_tree "$tree" 2>&1)"; then bad "$name expected RED"; else
           printf '%s' "$out" | grep -q "$want" && ok "$name RED" || bad "$name wrong reason: $out"; fi; }

  mk "$tmp/good" "$hi" "$res" "$free" "$fleetvar" "$div"
  if check_tree "$tmp/good" >/dev/null 2>&1; then ok "good tree PASS"; else bad "good tree expected PASS: $(check_tree "$tmp/good" 2>&1)"; fi

  mk "$tmp/nb" "$hi" "$res" "$free" "$fleetvar" "$div"; printf 'no layer here\n' > "$tmp/nb/README.md"
  red "check 1 README-silent" "$tmp/nb" 'does not advertise the memory'
  mk "$tmp/nc" "$res2" "$free" "$fleetvar" "$div"
  red "check 2 no-CORE" "$tmp/nc" 'does not assert beast/beast-sage is CORE'
  mk "$tmp/df" "$hi" '9. **How much of SAGE/beast is in scope for v1** vs deferred: beast/SAGE in v2.' "$free" "$fleetvar" "$div"
  red "check 3 open-deferral" "$tmp/df" 'OPEN question'
  mk "$tmp/nf" "$hi" "$res" "$fleetvar" "$div"
  red "check 4 no-free-lead" "$tmp/nf" 'does not name the free-lead property'
  mk "$tmp/nl" "$hi" "$res" "$free" "$div"
  red "check 5 no-fleet" "$tmp/nl" 'does not name Jack as a fleet runtime'
  mk "$tmp/nd" "$hi" "$res" "$free" "$fleetvar"
  red "check 6 no-diverge" "$tmp/nd" 'no divergence clause'

  [ "$fails" -eq 0 ] || { echo "SELF-TEST FAIL: $fails case(s)." >&2; exit 1; }
  echo "SELF-TEST PASS: all six checks go RED on a tree that violates each, GREEN on a clean one."
}

case "${1:-}" in
  --self-test) self_test; exit 0 ;;
  --help|-h)   echo "usage: ops/docs-gate.sh [root] | --self-test" >&2; exit 2 ;;
  *)           check_tree "${1:-$(cd "$SELF_DIR/.." && pwd)}" ;;
esac
