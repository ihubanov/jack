#!/usr/bin/env bash
# CI freshness guard (#257). An MR pipeline runs the .gitlab-ci.yml from the PIPELINE REF — the MR
# ref, i.e. this branch's own file. A branch cut before a gate was wired still carries the old file,
# so that job is never created: the change merges without the gate ever running, and the gate's
# first run is the post-merge `main` pipeline.
#
# Measured (2026-10-20): !506's branch point a2cd70d5 predates `publish-surface` entirely
# (`git show a2cd70d5:.gitlab-ci.yml | grep -c publish-surface` = 0; main = 2), so pipeline 5103 was
# a 9-job pipeline with no publish gate and merged at 4f1b212f; the gate first ran on main's 5119.
#
# The only honest remedy is to bring the target branch's CI file into the branch — rebase or merge.
# So this gate does not ask whether a job's SCRIPT is correct; it asks whether the jobs the branch
# ran are the jobs the target branch defines.
#
#   ops/ci-freshness.sh --self-test   # real temporary repos: stale REDs, rebased GREENs, CI-edit skips
#   ops/ci-freshness.sh               # MR pipelines: compares the base blob with the target tip's
#
# A check only ever seen to pass is a claim, not a gate (§6.4.1): --self-test drives all three
# branches (RED, GREEN, and the by-design skip) and would fail if any stopped being reachable.
set -euo pipefail

fail() { echo "ERROR: $*" >&2; exit 1; }

# check_mr -> 0 fresh (or by-design skip), 1 stale. Reads GitLab's MR variables.
check_mr() {
  : "${CI_MERGE_REQUEST_DIFF_BASE_SHA:?CI_MERGE_REQUEST_DIFF_BASE_SHA is required}"
  : "${CI_MERGE_REQUEST_TARGET_BRANCH_NAME:?CI_MERGE_REQUEST_TARGET_BRANCH_NAME is required}"
  local base tip target="$CI_MERGE_REQUEST_TARGET_BRANCH_NAME"

  # A branch that merges (not just rebases) the target branch also brings its CI file, so the diff
  # against the branch point touches .gitlab-ci.yml. That is the same fix this gate asks for.
  if ! git diff --quiet "$CI_MERGE_REQUEST_DIFF_BASE_SHA" HEAD -- .gitlab-ci.yml; then
    echo "MR carries a .gitlab-ci.yml change relative to its branch point — freshness check skipped by design (the change is reviewed on its own merits)."
    return 0
  fi

  # No --depth: making the repo shallow here would sabotage any later history operation, and the
  # job's GIT_DEPTH=0 already guarantees the branch-point commit is present.
  git fetch -q origin "$target" \
    || fail "could not fetch target branch '$target' from origin"

  base="$(git rev-parse "$CI_MERGE_REQUEST_DIFF_BASE_SHA:.gitlab-ci.yml")" \
    || fail "no .gitlab-ci.yml at the branch point $CI_MERGE_REQUEST_DIFF_BASE_SHA"
  tip="$(git rev-parse "FETCH_HEAD:.gitlab-ci.yml")" \
    || fail "no .gitlab-ci.yml at the tip of '$target'"

  if [ "$base" != "$tip" ]; then
    echo "ERROR: this branch point predates CI changes on '$target'." >&2
    echo "       The MR pipeline runs this branch's own .gitlab-ci.yml (the pipeline ref), so gates" >&2
    echo "       added since then were never created — this change would merge without running them (#257)." >&2
    echo "       branch-point config: $base" >&2
    echo "       target-tip    config: $tip" >&2
    echo "       Fix: rebase or merge origin/$target, then push. There is no other remedy." >&2
    return 1
  fi

  echo "OK: this branch's .gitlab-ci.yml matches '$target' — the jobs this pipeline ran are the jobs the target defines."
  return 0
}

self_test() {
  local st=0 t c1
  t="$(mktemp -d)"
  export GIT_AUTHOR_NAME=freshness-test GIT_AUTHOR_EMAIL=freshness@test
  export GIT_COMMITTER_NAME=freshness-test GIT_COMMITTER_EMAIL=freshness@test
  git init -q --bare "$t/origin.git"
  git clone -q "file://$t/origin.git" "$t/w" 2>/dev/null
  cd "$t/w" || { echo "SELF-TEST FAIL: cannot enter fixture repo" >&2; rm -rf "$t"; exit 1; }

  printf 'v1\n' > .gitlab-ci.yml
  git add .gitlab-ci.yml && git commit -qm c1
  c1="$(git rev-parse HEAD)"
  printf 'v2\n' > .gitlab-ci.yml
  git add .gitlab-ci.yml && git commit -qm c2
  git branch -M main
  git push -q origin main

  # 1. A feature cut before c2 that does NOT carry the CI change -> RED.
  git checkout -q -B feature "$c1"
  printf 'doc\n' > doc.md && git add doc.md && git commit -qm docs
  if CI_MERGE_REQUEST_DIFF_BASE_SHA="$c1" CI_MERGE_REQUEST_TARGET_BRANCH_NAME=main check_mr; then
    echo "SELF-TEST FAIL: a stale branch point did NOT go RED" >&2
    st=1
  fi

  # 2. The same branch rebased onto the target tip -> GREEN.
  git rebase -q main >/dev/null 2>&1 || git merge -q --no-edit main >/dev/null 2>&1
  if ! CI_MERGE_REQUEST_DIFF_BASE_SHA="$(git rev-parse main)" CI_MERGE_REQUEST_TARGET_BRANCH_NAME=main check_mr; then
    echo "SELF-TEST FAIL: the rebased branch did NOT go GREEN" >&2
    st=1
  fi

  # 3. An MR that edits .gitlab-ci.yml itself -> skipped by design, GREEN even from a stale point.
  git checkout -q -B cifile "$c1"
  printf 'v3\n' > .gitlab-ci.yml && git add .gitlab-ci.yml && git commit -qm ci
  if ! CI_MERGE_REQUEST_DIFF_BASE_SHA="$c1" CI_MERGE_REQUEST_TARGET_BRANCH_NAME=main check_mr; then
    echo "SELF-TEST FAIL: an MR that edits .gitlab-ci.yml was not skipped" >&2
    st=1
  fi

  cd / && rm -rf "$t"
  [ "$st" -eq 0 ] || { echo "SELF-TEST FAIL" >&2; exit 1; }
  echo "SELF-TEST PASS: a stale branch point REDs, the rebased branch GREENs, and a CI-editing MR is skipped by design."
}

case "${1:-}" in
  --self-test) self_test ;;
  "")          check_mr ;;
  *)           fail "unknown argument: $1 (use --self-test or no argument)" ;;
esac
