#!/usr/bin/env bash
# Fail when the behavioural parity harness's LIVE PASS evidence is STALE (#192).
#
# The harness (ops/parity/run.sh) runs the SAME ten tasks through Jack and the reference and scores
# what each ACHIEVED. It makes real model turns on BOTH CLIs — the same cost shape as the M7 and M8
# live gates — so it is MANUAL and its PASS is scoped to the sha it ran on. A verdict goes stale on
# TWO axes, and both matter (the M8 lesson, #121/#123):
#   1. the SUBJECT moved — Jack's CAPABILITY changed (crates/**, Cargo.toml) past the evidence sha,
#      so the last run does not speak for this tree.
#   2. the TEST moved — the HARNESS changed (ops/parity/**): the tasks, the sandbox, or a SCORER.
#      A scorer edit silently changes what a past verdict meant, so the verdict is only PROVISIONAL.
#
# THREE outcomes, told apart (a wrong answer in the format of a right one is the family we clear):
#   OK             — evidence sha covers BOTH the newest capability change and the newest harness change.
#   STALE          — one or both axes is genuinely behind. Names which, with a sha.
#   INDETERMINATE  — not answerable HERE: no gate_sha recorded yet (never run), or the sha does not
#                    resolve in this checkout (a shallow CI clone). NOT "stale". Exit 3.
#
# WHY THIS MECHANISM (chosen; see the #192 MR): the live run cannot be CI-wired — it needs live model
# turns on both CLIs — so it needs the SAME shape the M8 clean-container gate uses: an evidence file
# read by a staleness job. Reusing that proven shape (rather than inventing one) means the fleet
# already knows how to read OK/STALE/INDETERMINATE, and it has a --self-test that proves it can go RED.
#
# LIMIT OF --self-test: it builds its OWN throwaway repos, so it proves the LOGIC, never fit with the
# environment the check RUNS in (clone depth). The shallow-clone case exists for that variable.
#
#   bash ops/parity/staleness.sh             # OK(0) / STALE(1) / INDETERMINATE(3); from the repo root
#   bash ops/parity/staleness.sh --self-test # prove every branch on throwaway repos
set -euo pipefail

SUBJECT=(crates Cargo.toml)                                                    # axis 1: capability
TEST=(ops/parity)                                                             # axis 2: the harness
EVIDENCE=docs/gates/parity-live.evidence

_resolvable() { git cat-file -e "$1^{commit}" 2>/dev/null; }

# Operates on $PWD (a git repo). No `cd` here, so --self-test can run it in a throwaway repo.
_check() {
  local evidence_sha subj_sha test_sha bad=0
  evidence_sha="$(sed -n 's/^gate_sha:[[:space:]]*//p' "$EVIDENCE" 2>/dev/null | head -1)"
  if [ -z "$evidence_sha" ]; then
    echo "INDETERMINATE: no 'gate_sha:' recorded in $EVIDENCE — the live parity harness has not been run yet."
    echo "  fix: run 'bash ops/parity/run.sh --jack <bin> --ref <cmd> --out <dir>' and set gate_sha: in $EVIDENCE"
    return 3
  fi
  if ! _resolvable "$evidence_sha"; then
    echo "INDETERMINATE: evidence gate_sha ${evidence_sha:0:10} does not resolve in this checkout."
    echo "  (a shallow CI clone, or a sha this tree does not contain — NOT evidence of staleness.)"
    return 3
  fi
  if ! git merge-base --is-ancestor "$evidence_sha" HEAD 2>/dev/null; then
    echo "INDETERMINATE: evidence gate_sha ${evidence_sha:0:10} is not an ancestor of HEAD."
    return 3
  fi
  # AXIS 1, MR context (#181 family): on an MR, the capability axis is measured against the MR's
  # TARGET tip, not the branch head — every MR touching crates/ moves its own head, so a head-vs-
  # evidence comparison would be a WALL, not a gate. On main/release refs it is HEAD, blocking.
  local subj_ref="HEAD"
  if [ -n "${CI_MERGE_REQUEST_IID:-}" ]; then
    local target="${CI_MERGE_REQUEST_TARGET_BRANCH_SHA:-origin/main}"
    _resolvable "$target" && subj_ref="$target"
  fi
  subj_sha="$(git log -1 --format=%H "$subj_ref" -- "${SUBJECT[@]}")"
  test_sha="$(git log -1 --format=%H -- "${TEST[@]}")"
  if [ -n "$subj_sha" ] && ! git merge-base --is-ancestor "$subj_sha" "$evidence_sha" 2>/dev/null; then
    echo "STALE (axis 1 — Jack's CAPABILITY moved): crates/** or Cargo.toml changed after the last live run."
    echo "  newest capability change:  ${subj_sha:0:10}  ($(git log -1 --format='%ci %s' "$subj_sha"))"
    bad=1
  fi
  if [ -n "$test_sha" ] && ! git merge-base --is-ancestor "$test_sha" "$evidence_sha" 2>/dev/null; then
    echo "STALE (axis 2 — the HARNESS moved): the tasks/sandbox/scorers changed after the evidence, so a verdict under the OLD scorer is only PROVISIONAL."
    echo "  newest harness change:     ${test_sha:0:10}  ($(git log -1 --format='%ci %s' "$test_sha"))"
    bad=1
  fi
  if [ "$bad" -eq 0 ]; then
    echo "parity-staleness: OK — evidence ${evidence_sha:0:10} covers the capability surface (${subj_sha:0:10}) and the harness (${test_sha:0:10})"
    return 0
  fi
  echo "  evidence sha:              ${evidence_sha:0:10}"
  echo "  fix: re-run 'bash ops/parity/run.sh --jack <bin> --ref <cmd> --out <dir>', then set gate_sha: in $EVIDENCE"
  return 1
}

_self_test() {
  local tmp out shallow
  tmp="$(mktemp -d)"
  out="$(
    set +e
    cd "$tmp" || exit 1
    git init -q; git config user.email t@t; git config user.name t
    mkdir -p docs/gates crates/jack-cli ops/parity
    printf 'v1\n' > crates/jack-cli/x.rs
    printf 'harness v1\n' > ops/parity/run.sh
    git add -A; git commit -qm 'capability v1'
    ev="$(git rev-parse HEAD)"
    printf 'gate_sha: %s\n' "$ev" > docs/gates/parity-live.evidence
    git add -A; git commit -qm 'evidence = v1'
    _check >/dev/null 2>&1; [ $? -eq 0 ] && printf '1 ' || printf '0 '      # OK
    printf 'harness v2\n' > ops/parity/run.sh; git add -A; git commit -qm 'harness v2'
    _check >/dev/null 2>&1; [ $? -eq 1 ] && printf '1 ' || printf '0 '      # axis-2 STALE
    printf 'v2\n' > crates/jack-cli/x.rs; git add -A; git commit -qm 'capability v2'
    _check >/dev/null 2>&1; [ $? -eq 1 ] && printf '1 ' || printf '0 '      # axis-1 STALE
    printf 'gate_sha:\n' > docs/gates/parity-live.evidence
    git add -A; git commit -qm 'evidence = never run'
    _check >/dev/null 2>&1; [ $? -eq 3 ] && printf '1 ' || printf '0 '      # INDETERMINATE (never run)
    printf 'gate_sha: %s\n' 0000000000000000000000000000000000000000 > docs/gates/parity-live.evidence
    git add -A; git commit -qm 'evidence = unresolvable sha'
    _check >/dev/null 2>&1; [ $? -eq 3 ] && printf '1 ' || printf '0 '      # INDETERMINATE (bogus sha)
    printf 'gate_sha: %s\n' "$ev" > docs/gates/parity-live.evidence
    git add -A; git commit -qm 'evidence = valid older sha'
  )"
  mr="$(
    set +e
    mkdir -p "$tmp-mr"; cd "$tmp-mr" || exit 1
    git init -q; git config user.email t@t; git config user.name t
    mkdir -p docs/gates crates/jack-cli ops/parity
    printf 'v1\n' > crates/jack-cli/x.rs; printf 'harness v1\n' > ops/parity/run.sh
    git add -A; git commit -qm 'capability v1'; git branch -M main
    ev="$(git rev-parse HEAD)"
    printf 'gate_sha: %s\n' "$ev" > docs/gates/parity-live.evidence
    git add -A; git commit -qm 'evidence = v1'
    base="$(git rev-parse main)"
    git checkout -q -b mr
    printf 'v2\n' > crates/jack-cli/x.rs; git add -A; git commit -qm 'mr: capability moved on the branch'
    CI_MERGE_REQUEST_IID=1 CI_MERGE_REQUEST_TARGET_BRANCH_SHA="$base" _check >/dev/null 2>&1
    [ $? -eq 0 ] && printf '1 ' || printf '0 '                              # MR: head moved, target clean -> OK
    _check >/dev/null 2>&1; [ $? -eq 1 ] && printf '1 ' || printf '0 '      # no MR ctx -> STALE
    git checkout -q main
    printf 'v3\n' > crates/jack-cli/x.rs; git add -A; git commit -qm 'main: capability moved past evidence'
    git checkout -q mr
    CI_MERGE_REQUEST_IID=1 CI_MERGE_REQUEST_TARGET_BRANCH_SHA="$(git rev-parse main)" _check >/dev/null 2>&1
    [ $? -eq 1 ] && printf '1 ' || printf '0 '                              # MR: target moved -> STALE
  )"
  out="${out}${mr}"
  shallow="$(
    set +e
    git clone -q --depth 1 "file://$tmp" "$tmp-shallow" 2>/dev/null
    cd "$tmp-shallow" 2>/dev/null || exit 1
    _check >/dev/null 2>&1; [ $? -eq 3 ] && printf '1' || printf '0'
  )"
  out="${out}${shallow}"
  rm -rf "$tmp" "$tmp-mr" "$tmp-shallow"
  if [ "${out// /}" = "111111111" ]; then
    echo "parity-staleness --self-test: PASS (OK; axis-2 STALE; axis-1 STALE; never-run -> INDETERMINATE; unresolvable -> INDETERMINATE; MR-ctx target-clean -> OK; MR-ctx HEAD -> STALE; MR-ctx target-moved -> STALE; shallow -> INDETERMINATE)"
    return 0
  fi
  echo "parity-staleness --self-test: FAIL (got '$out', want '111111111')"
  return 1
}

case "${1:-}" in
  --self-test) _self_test ;;
  "") cd "$(dirname "$0")/../.."; _check ;;
  *) echo "usage: ops/parity/staleness.sh [--self-test]" >&2; exit 2 ;;
esac
