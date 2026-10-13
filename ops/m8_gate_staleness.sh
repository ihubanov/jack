#!/usr/bin/env bash
# Fail when the #97 clean-container gate's PASS evidence is STALE (#121, #123).
#
# The gate proves M8 §7 ("a clean machine installs and runs Jack from one artifact") against a
# RELEASE ARTIFACT, and a PASS is scoped to the sha that artifact was built from. A verdict goes
# stale on TWO axes, and BOTH matter:
#   1. the SUBJECT moved — the release surface changed past the evidence sha, so the artifact is no
#      longer what would ship. (found by hand: #97 note 3452; #121's four-file drift from e10e8d9.)
#   2. the TEST moved — the GATE RUNNER changed after the evidence sha, so a verdict issued under
#      the OLD assertion is only PROVISIONAL. (Hardening a gate silently downgrades prior verdicts:
#      #122 changed A5 after #97/#121's evidence.)
#
# THREE outcomes, and they must be told apart (a wrong answer in the format of a right one is the
# family we keep clearing):
#   OK             — evidence sha covers BOTH the newest surface change and the newest runner change.
#   STALE          — one or both axes is genuinely behind. Names which, with a sha.
#   INDETERMINATE  — the question cannot be answered HERE: the evidence sha does not resolve in this
#                    checkout (a shallow CI clone, or a sha this tree does not contain). This is NOT
#                    "stale" — reporting it as stale is a confident wrong answer. Exit 3.
#
# LIMIT OF --self-test: it constructs its OWN throwaway repos, so it proves the LOGIC, never fit with
# the environment the check RUNS in (clone depth, branch ancestry). It therefore cannot catch the
# INDETERMINATE-by-environment class on its own; the shallow-clone case below exists precisely
# because the real job's clone depth is a variable the other cases control away.
#
#   bash ops/m8_gate_staleness.sh             # OK(0) / STALE(1) / INDETERMINATE(3); run from the repo root
#   bash ops/m8_gate_staleness.sh --self-test # prove all five branches on throwaway repos
set -euo pipefail

SUBJECT=(install.sh bootstrap.sh ops/release.sh Cargo.toml licensing)                 # axis 1
TEST=(ops/m8_clean_container_gate.py ops/m8-clean-container-gate.sh)                   # axis 2
EVIDENCE=docs/gates/m8-clean-container-gate.evidence

_resolvable() { git cat-file -e "$1^{commit}" 2>/dev/null; }  # is $1 a commit THIS checkout can see?

# Operates on $PWD (a git repo). No `cd` here so the self-test can run it in a throwaway repo.
_check() {
  local evidence_sha subj_sha test_sha bad=0
  evidence_sha="$(sed -n 's/^gate_sha:[[:space:]]*//p' "$EVIDENCE" 2>/dev/null | head -1)"
  [ -n "$evidence_sha" ] || { echo "INDETERMINATE: no 'gate_sha:' line in $EVIDENCE"; return 3; }
  # INDETERMINATE, not STALE: if we cannot SEE the evidence commit, we cannot judge staleness.
  if ! _resolvable "$evidence_sha"; then
    echo "INDETERMINATE: evidence gate_sha ${evidence_sha:0:10} does not resolve in this checkout."
    echo "  (a shallow CI clone, or a sha this tree does not contain — NOT evidence of staleness.)"
    echo "  fix: set the job GIT_DEPTH: 0, and set gate_sha to a commit this tree CONTAINS."
    return 3
  fi
  if ! git merge-base --is-ancestor "$evidence_sha" HEAD 2>/dev/null; then
    echo "INDETERMINATE: evidence gate_sha ${evidence_sha:0:10} is not an ancestor of HEAD — it names a commit this tree does not contain."
    echo "  fix: set gate_sha to a commit this branch has (e.g. the runner's own commit)."
    return 3
  fi
  # AXIS 1, MR context (#181). On an MR pipeline the question is whether MAIN's release surface
  # has outrun the last verified container run — NOT whether this branch differs from main, which is
  # tautological: every MR that touches the release surface moves its OWN head, so a head-vs-evidence
  # comparison can never be green on such an MR. That is a WALL, not a gate (measured: !260/!261/!263
  # each red on their own tip). So in an MR pipeline axis 1 is computed against the MR's TARGET tip.
  # On main / release refs (`CI_MERGE_REQUEST_IID` unset) axis 1 is EXACTLY as before, and blocking —
  # that is where staleness must stop a ship. Axis 2 is untouched in both contexts.
  local subj_ref="HEAD"
  if [ -n "${CI_MERGE_REQUEST_IID:-}" ]; then
    local target="${CI_MERGE_REQUEST_TARGET_BRANCH_SHA:-origin/main}"
    _resolvable "$target" && subj_ref="$target"
  fi
  # subj/test shas are produced by `git log` on THIS tree, so they resolve by construction.
  subj_sha="$(git log -1 --format=%H "$subj_ref" -- "${SUBJECT[@]}")"
  test_sha="$(git log -1 --format=%H -- "${TEST[@]}")"
  if [ -n "$subj_sha" ] && ! git merge-base --is-ancestor "$subj_sha" "$evidence_sha" 2>/dev/null; then
    echo "STALE (axis 1 — the SUBJECT moved): the release surface changed after the gate last passed."
    echo "  newest surface change:   ${subj_sha:0:10}  ($(git log -1 --format='%ci %s' "$subj_sha"))"
    bad=1
  fi
  if [ -n "$test_sha" ] && ! git merge-base --is-ancestor "$test_sha" "$evidence_sha" 2>/dev/null; then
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
  local tmp out shallow
  tmp="$(mktemp -d)"
  out="$(
    set +e
    cd "$tmp" || exit 1
    git init -q; git config user.email t@t; git config user.name t
    mkdir -p docs/gates ops
    printf 'install v1\n' > install.sh
    printf 'runner v1\n' > ops/m8_clean_container_gate.py
    git add -A; git commit -qm 'surface v1'
    ev="$(git rev-parse HEAD)"
    printf 'gate_sha: %s\n' "$ev" > docs/gates/m8-clean-container-gate.evidence
    git add -A; git commit -qm 'evidence = v1'
    _check >/dev/null 2>&1; [ $? -eq 0 ] && printf '1 ' || printf '0 '   # OK
    printf 'runner v2\n' > ops/m8_clean_container_gate.py; git add -A; git commit -qm 'runner v2'
    _check >/dev/null 2>&1; [ $? -eq 1 ] && printf '1 ' || printf '0 '   # axis-2 STALE (runner only)
    printf 'install v2\n' > install.sh; git add -A; git commit -qm 'installer v2'
    _check >/dev/null 2>&1; [ $? -eq 1 ] && printf '1 ' || printf '0 '   # axis-1 STALE
    printf 'gate_sha: %s\n' 0000000000000000000000000000000000000000 > docs/gates/m8-clean-container-gate.evidence
    git add -A; git commit -qm 'evidence = unresolvable sha'
    _check >/dev/null 2>&1; [ $? -eq 3 ] && printf '1 ' || printf '0 '   # INDETERMINATE (bogus sha)
    # valid evidence sha, committed at the tip, but an ANCESTOR beyond a depth-1 clone's reach
    printf 'gate_sha: %s\n' "$ev" > docs/gates/m8-clean-container-gate.evidence
    git add -A; git commit -qm 'evidence = valid older sha'
  )"
  # MR-context discriminator (#181): the wall this gate was, negative-controlled.
  mr="$(
    set +e
    mkdir -p "$tmp-mr"
    cd "$tmp-mr" || exit 1
    git init -q; git config user.email t@t; git config user.name t
    mkdir -p docs/gates ops
    printf 'install v1\n' > install.sh
    printf 'runner v1\n' > ops/m8_clean_container_gate.py
    git add -A; git commit -qm 'surface v1'
    git branch -M main
    ev="$(git rev-parse HEAD)"
    printf 'gate_sha: %s\n' "$ev" > docs/gates/m8-clean-container-gate.evidence
    git add -A; git commit -qm 'evidence = v1'
    base="$(git rev-parse main)"
    # An MR branch whose OWN tip moves the release surface (every such MR, by construction).
    git checkout -q -b mr
    printf 'install v2\n' > install.sh; git add -A; git commit -qm 'mr: surface moved on the branch'
    # (1) MR context, axis 1 vs the TARGET: head moved, target did not -> OK. This is the case that
    #     was a WALL: the same tree with axis 1 on HEAD is STALE (2).
    CI_MERGE_REQUEST_IID=1 CI_MERGE_REQUEST_TARGET_BRANCH_SHA="$base" _check >/dev/null 2>&1
    [ $? -eq 0 ] && printf '1 ' || printf '0 '
    # (2) re-point axis 1 at the MR HEAD (no MR context) -> must go RED.
    _check >/dev/null 2>&1; [ $? -eq 1 ] && printf '1 ' || printf '0 '
    # (3) the TARGET moves past the evidence too -> MR context must be STALE (main-side blocking).
    git checkout -q main
    printf 'install v3\n' > install.sh; git add -A; git commit -qm 'main: surface moved past evidence'
    git checkout -q mr
    CI_MERGE_REQUEST_IID=1 CI_MERGE_REQUEST_TARGET_BRANCH_SHA="$(git rev-parse main)" _check >/dev/null 2>&1
    [ $? -eq 1 ] && printf '1 ' || printf '0 '
  )"
  out="${out}${mr}"
  # shallow-clone case: the evidence sha IS real and IS an ancestor, but the clone cannot see it.
  shallow="$(
    set +e
    git clone -q --depth 1 "file://$tmp" "$tmp-shallow" 2>/dev/null
    cd "$tmp-shallow" 2>/dev/null || exit 1
    _check >/dev/null 2>&1; [ $? -eq 3 ] && printf '1' || printf '0'
  )"
  out="${out}${shallow}"
  rm -rf "$tmp" "$tmp-mr" "$tmp-shallow"
  if [ "${out// /}" = "11111111" ]; then
    echo "m8-gate-staleness --self-test: PASS (OK; axis-2 STALE; axis-1 STALE; unresolvable -> INDETERMINATE; MR-ctx target-clean -> OK; MR-ctx HEAD -> STALE; MR-ctx target-moved -> STALE; shallow clone -> INDETERMINATE)"
    return 0
  fi
  echo "m8-gate-staleness --self-test: FAIL (got '$out', want '11111111')"
  return 1
}

case "${1:-}" in
  --self-test) _self_test ;;
  "") cd "$(dirname "$0")/.."; _check ;;
  *) echo "usage: ops/m8_gate_staleness.sh [--self-test]" >&2; exit 2 ;;
esac
