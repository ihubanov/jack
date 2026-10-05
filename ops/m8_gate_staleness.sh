#!/usr/bin/env bash
# Fail when the #97 clean-container gate's PASS evidence is STALE (#121, #123).
#
# The gate proves M8 §7 ("a clean machine installs and runs Jack from one artifact") against a
# RELEASE ARTIFACT, and a PASS is scoped to the sha that artifact was built from. That is correct —
# and it is also why a PASS stops being evidence the moment the tree moves under it.
#
# A verdict goes stale on TWO axes, and BOTH matter:
#   1. the SUBJECT moved — the release surface changed past the evidence sha, so the artifact is no
#      longer what would ship. (found by hand: #97 note 3452; #121's four-file drift from e10e8d9.)
#   2. the TEST moved — the GATE RUNNER itself changed after the evidence sha, so a verdict issued
#      under the OLD assertion is no longer licensed by the new one. Hardening a gate silently
#      downgrades every verdict it issued to PROVISIONAL — not wrong, unproven. (#123; #122 changed
#      A5 after #97/#121's evidence, which is exactly this case, and the detector still said OK.)
#
# So an "OK" here asserts BOTH: the artifact matches what ships, AND the current gate would still
# issue the same verdict. Cheap — an ancestry test; no container, no gateway.
#
#   bash ops/m8_gate_staleness.sh             # the check (exit 1 = STALE); run from the repo root
#   bash ops/m8_gate_staleness.sh --self-test # prove all THREE branches on a throwaway repo
set -euo pipefail

# Axis 1 — the SUBJECT: what the artifact is built from and what it ships/executes.
SUBJECT=(install.sh bootstrap.sh ops/release.sh Cargo.toml licensing)
# Axis 2 — the TEST: the gate runner. If it changes after the evidence, the verdict must be re-taken.
TEST=(ops/m8_clean_container_gate.py ops/m8-clean-container-gate.sh)
EVIDENCE=docs/gates/m8-clean-container-gate.evidence

# Operates on $PWD (a git repo). No `cd` here so the self-test can run it in a throwaway repo.
_check() {
  local evidence_sha subj_sha test_sha bad=0
  evidence_sha="$(sed -n 's/^gate_sha:[[:space:]]*//p' "$EVIDENCE" 2>/dev/null | head -1)"
  [ -n "$evidence_sha" ] || { echo "STALE: no 'gate_sha:' line in $EVIDENCE"; return 1; }
  subj_sha="$(git log -1 --format=%H -- "${SUBJECT[@]}")"
  test_sha="$(git log -1 --format=%H -- "${TEST[@]}")"

  if [ -n "$subj_sha" ] && ! git merge-base --is-ancestor "$subj_sha" "$evidence_sha"; then
    echo "STALE (axis 1 — the SUBJECT moved): the release surface changed after the gate last passed."
    echo "  newest surface change:   ${subj_sha:0:10}  ($(git log -1 --format='%ci %s' "$subj_sha"))"
    bad=1
  fi
  if [ -n "$test_sha" ] && ! git merge-base --is-ancestor "$test_sha" "$evidence_sha"; then
    echo "STALE (axis 2 — the TEST moved): the gate runner changed after the evidence, so a verdict taken under the OLD assertion is only PROVISIONAL under the current one."
    echo "  newest gate-runner change: ${test_sha:0:10}  ($(git log -1 --format='%ci %s' "$test_sha"))"
    bad=1
  fi
  if [ "$bad" -eq 0 ]; then
    echo "m8-gate-staleness: OK — evidence ${evidence_sha:0:10} covers both the release surface (${subj_sha:0:10}) and the gate runner (${test_sha:0:10})"
    return 0
  fi
  echo "  gate evidence sha:         ${evidence_sha:0:10}"
  echo "  fix: re-run 'bash ops/m8-clean-container-gate.sh --artifact <fresh tarball>', then set gate_sha: in $EVIDENCE"
  return 1
}

_self_test() {
  # Prove all THREE branches on a throwaway repo, so the check cannot pass vacuously. Runs _check (a
  # function of THIS shell) inside a subshell cd'd into the temp repo — no `git -C`, so the code
  # path the CI job takes is the one exercised here.
  local tmp out
  tmp="$(mktemp -d)"
  out="$( cd "$tmp" \
    && git init -q && git config user.email t@t && git config user.name t \
    && mkdir -p docs/gates ops \
    && printf 'install v1\n' > install.sh \
    && printf 'runner v1\n' > ops/m8_clean_container_gate.py \
    && git add -A && git commit -qm 'surface v1 (installer + gate runner)' \
    && ev="$(git rev-parse HEAD)" \
    && printf 'gate_sha: %s\n' "$ev" > docs/gates/m8-clean-container-gate.evidence \
    && git add -A && git commit -qm 'evidence = v1' \
    && { _check >/dev/null 2>&1 && printf '1 ' || printf '0 '; } \
    && printf 'runner v2\n' > ops/m8_clean_container_gate.py && git add -A && git commit -qm 'gate runner v2 (after evidence)' \
    && { _check >/dev/null 2>&1 && printf '0 ' || printf '1 '; } \
    && printf 'install v2\n' > install.sh && git add -A && git commit -qm 'installer v2 (after evidence)' \
    && { _check >/dev/null 2>&1 && printf '0' || printf '1'; } )"
  rm -rf "$tmp"
  if [ "$out" = "1 1 1" ]; then
    echo "m8-gate-staleness --self-test: PASS (covered -> OK; gate runner moved -> STALE axis 2; surface moved -> STALE axis 1)"
    return 0
  fi
  echo "m8-gate-staleness --self-test: FAIL (got '$out', want '1 1 1' — three booleans: OK-branch, axis-2 STALE, axis-1 STALE)"
  return 1
}

case "${1:-}" in
  --self-test) _self_test ;;
  "") cd "$(dirname "$0")/.."; _check ;;
  *) echo "usage: ops/m8_gate_staleness.sh [--self-test]" >&2; exit 2 ;;
esac
