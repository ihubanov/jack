#!/usr/bin/env bash
# ci-sha-vs-ref-witness.sh — proves the #281 premise, offline, so the config fix is never assumed.
#
# #281. The runner's default `get_sources` fetches a REFSPEC naming the branch
# (`Fetching changes with git depth set to 20...`, then `Checking out <sha> as detached HEAD
# (ref is refs/merge-requests/1498/head)` — job 243994's trace). When an MR merges with
# `force_remove_source_branch`, that ref dies at merge; push-pipeline jobs still sitting in
# `created` then start and fail IN THAT PHASE with
#
#     fatal: couldn't find remote ref refs/heads/<branch>
#
# before one line of any suite runs. A red row with no evidence behind it, so a reader taking
# pipeline status at face value records an untested suite as a failure.
#
# THE FIX is `GIT_STRATEGY: clone` on the affected jobs. `clone` fetches ALL heads
# (`+refs/heads/*`), naming no single branch, then checks out `$CI_COMMIT_SHA` by value — and a
# commit sha is not deleted with its branch, because once merged it is reachable from the default
# branch.
#
# THIS SCRIPT is the witness for that reasoning, not the fix. It re-creates the exact shape in a
# throwaway repo: a branch merged and then deleted. It asserts BOTH halves, because either alone is
# worthless — the negative control (the deleted ref really does fail) is what makes the positive
# (the same commit fetches by sha) mean anything. CI runs it from `lint-gates`, so the premise is
# re-checked on every push instead of being trusted from one afternoon's probe.
#
# Offline by construction: local bare repo in a temp dir. No network, no compile, no Docker.
set -euo pipefail

st() { echo "$*"; }

self_test() {
  local tmp failures=0
  tmp=$(mktemp -d)
  # `${tmp:-}` because this trap runs at EXIT, outside the function scope where `tmp` is a local;
  # under `set -u` a bare `$tmp` there aborts the script AFTER the checks pass, turning a green
  # self-test into exit 1 — the exact "green output, red status" trap this repo names elsewhere.
  trap 'rm -rf "${tmp:-}"' EXIT

  git init -q "$tmp/seed"
  (
    cd "$tmp/seed"
    git config user.email "ci@test.invalid"
    git config user.name "ci test"
    echo one > a.txt && git add a.txt && git commit -q -m first
    echo two > b.txt && git add b.txt && git commit -q -m second
    # The branch that will be merged and DELETED, mirroring force_remove_source_branch.
    git checkout -q -b spec/doomed
    echo doomed > c.txt && git add c.txt && git commit -q -m "doomed work"
  )
  local doomed_sha default_branch
  doomed_sha=$(git -C "$tmp/seed" rev-parse HEAD)

  git clone -q --bare "$tmp/seed" "$tmp/remote.git"

  (
    cd "$tmp/seed"
    git checkout -q main 2>/dev/null || git checkout -q master
    default_branch=$(git rev-parse --abbrev-ref HEAD)
    git merge -q --no-ff -m "merge doomed" spec/doomed
    git push -q "$tmp/remote.git" "HEAD:refs/heads/$default_branch"
    # The bare remote's HEAD still named spec/doomed, and git refuses to delete the branch its HEAD
    # points at ("refusing to delete the current branch"). Repointing it is a property of this
    # harness, not of #281.
    git -C "$tmp/remote.git" symbolic-ref HEAD "refs/heads/$default_branch"
    git push -q "$tmp/remote.git" --delete spec/doomed
  )

  # 1. Control: the ref is really gone.
  if git ls-remote --heads "$tmp/remote.git" | grep -q 'spec/doomed'; then
    echo "FAIL: spec/doomed still exists — the negative control is void" >&2
    return 1
  fi
  st "ok: control — the merged branch spec/doomed is deleted from the remote"

  # 2. NEGATIVE CONTROL: fetching that deleted REF fails. This is #281's red, reproduced.
  local rc=0
  git init -q "$tmp/neg"
  git -C "$tmp/neg" remote add origin "$tmp/remote.git"
  git -C "$tmp/neg" fetch -q --depth 1 origin \
      "+refs/heads/spec/doomed:refs/remotes/origin/spec/doomed" >/dev/null 2>&1 || rc=$?
  if [ "$rc" -ne 0 ]; then
    st "ok: fetching the deleted ref FAILS (this is #281's red, reproduced)"
  else
    echo "FAIL: fetching the deleted ref SUCCEEDED — #281's premise no longer holds" >&2
    failures=$((failures + 1))
  fi

  # 3. THE FIX: the same commit fetched BY SHA succeeds, with a non-empty tree. This is what
  #    `GIT_STRATEGY: clone` + a sha checkout depends on.
  git init -q "$tmp/pos"
  git -C "$tmp/pos" remote add origin "$tmp/remote.git"
  if git -C "$tmp/pos" fetch -q --depth 1 origin "$doomed_sha" 2>/dev/null; then
    git -C "$tmp/pos" checkout -q --detach "$doomed_sha"
    local n
    n=$(git -C "$tmp/pos" ls-tree -r --name-only HEAD | wc -l)
    if [ "$n" -gt 0 ]; then
      st "ok: the same commit fetches by sha with $n tracked files (the fix's premise)"
    else
      echo "FAIL: sha checkout produced an EMPTY tree" >&2
      failures=$((failures + 1))
    fi
  else
    echo "FAIL: sha fetch failed for a commit that is reachable from the default branch" >&2
    failures=$((failures + 1))
  fi

  # 4. A bogus sha must FAIL. Otherwise check 3 proves nothing about sha resolution.
  rc=0
  git -C "$tmp/pos" fetch -q --depth 1 origin \
      "0123456789012345678901234567890123456789" >/dev/null 2>&1 || rc=$?
  if [ "$rc" -ne 0 ]; then
    st "ok: a bogus sha is refused (sha resolution is real, not permissive)"
  else
    echo "FAIL: a bogus sha was accepted" >&2
    failures=$((failures + 1))
  fi

  if [ "$failures" -ne 0 ]; then
    echo "FAILED: $failures check(s)" >&2
    return 1
  fi
  st "PASS: 4 checks — 1 control, 1 negative control, 2 on the fix's premise"
}

case "${1:-}" in
  --self-test) self_test ;;
  *)           echo "usage: $0 --self-test" >&2; exit 2 ;;
esac
