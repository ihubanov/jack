#!/usr/bin/env bash
# Pre-push formatting precheck for a lane branch.
#
# Why this exists (measured 2026-10-25): both S4 lane tips were unformatted, and `fmt-clippy` is a
# stage-`lint` job with no `needs:`, so an af=False red there SKIPS the whole `test` stage — the
# acceptance arms never run, the pipeline is superseded, and the lane loses a cycle to a one-line
# formatting diff. CI still owns the verdict; this only stops the push that cannot pass it.
#
# LOCAL-ONLY: this is deliberately NOT a CI job and is not wired into `.gitlab-ci.yml`. It runs in a
# lane worktree before a push; the CI verdict remains `fmt-clippy`. Caller: run it as the last step
# before `git push` on a lane branch, after the provenance/licence self-tests.
#
#   ops/prepush-fmt.sh              # self-test, then diff against origin/main (the usual lane base)
#   ops/prepush-fmt.sh <base-ref>   # self-test, then diff against any ref
#   ops/prepush-fmt.sh --self-test  # only prove the check is load-bearing (flags dirty, passes clean)
#
# The self-test runs as part of the ordinary invocation: a checker that has never been seen to fail
# proves nothing, and a separate opt-in flag is a step nobody remembers to run.
#
# Calibration: the toolchain here is not necessarily CI's, and `rustfmt` output is
# version-sensitive. The same changed files are therefore checked **at the base ref** first. If the
# base tree already fails under this rustfmt, the local verdict about the tip is meaningless (a
# different formatting generation) and the script says so instead of blaming your diff. Base clean
# ⇒ the tip verdict is trustworthy for the files this branch touched.
set -euo pipefail
cd "$(dirname "$0")/.."

# No rustfmt is a SKIP, not a failure: this precheck exists to save a cycle, and a machine without
# the tool is not a formatting verdict. Say plainly that nothing was verified — never a silent 0.
if ! command -v rustfmt >/dev/null 2>&1; then
  echo "prepush-fmt: SKIP — rustfmt is not on PATH, nothing verified (CI fmt-clippy will still judge)."
  exit 0
fi

# check_one <file> -> 0 clean, 1 dirty (rustfmt --check prints the diff).
# skip_children keeps rustfmt from following `mod` declarations: a blob written
# from git into a temp dir has no sibling module files, and an unresolved `mod`
# exits non-zero without being a formatting verdict (measured: base lib.rs).
check_one() {
  rustfmt --edition 2021 --check --config skip_children=true "$1" >/dev/null 2>&1
}

self_test() {
  local tmp bad good
  tmp="$(mktemp -d)"
  bad="$tmp/bad.rs"
  good="$tmp/good.rs"
  printf 'fn  main(){let x=1;println!("{x}");}\n' >"$bad"
  printf 'fn main() {\n    let x = 1;\n    println!("{x}");\n}\n' >"$good"
  if check_one "$bad"; then
    echo "SELF-TEST FAIL: an unformatted file was reported clean."
    exit 1
  fi
  echo "  ok   RED: an unformatted file is flagged"
  if ! check_one "$good"; then
    echo "SELF-TEST FAIL: a formatted file was reported dirty (wrong rustfmt generation?)."
    exit 1
  fi
  echo "  ok   GREEN: a formatted file passes"
  echo "SELF-TEST PASS: the formatting check is load-bearing (RED on a dirty file, GREEN on a clean one)."
  rm -rf "$tmp"
}

case "${1:-}" in
  --self-test)
    self_test
    exit 0
    ;;
esac

# Ordinary invocation: prove the check can fail, then check the branch.
self_test

base="${1:-origin/main}"
if ! git rev-parse --verify --quiet "$base^{commit}" >/dev/null; then
  echo "prepush-fmt: base ref '$base' does not resolve — fetch it first (CI is the verdict, this is a guard)." >&2
  exit 2
fi

# Only files that exist in the working tree and differ from the base, so a deleted file is skipped.
changed=()
while IFS= read -r f; do
  [ -n "$f" ] || continue
  [ -f "$f" ] || continue
  changed+=("$f")
done < <(git diff --name-only "$base"...HEAD -- '*.rs')
if [ "${#changed[@]}" -eq 0 ]; then
  echo "prepush-fmt: no .rs changes against $base — nothing to check."
  exit 0
fi

echo "prepush-fmt: $(rustfmt --version) | base $base | ${#changed[@]} .rs file(s)"

# Calibration at the base: if this rustfmt disagrees with the base tree, stop rather than blame the diff.
calibration_dirty=0
tmpbase="$(mktemp -d)"
trap 'rm -rf "$tmpbase"' EXIT
for f in "${changed[@]}"; do
  if ! git cat-file -e "$base:$f" 2>/dev/null; then
    continue # new file: nothing to calibrate against
  fi
  git show "$base:$f" >"$tmpbase/base.rs"
  if ! check_one "$tmpbase/base.rs"; then
    calibration_dirty=1
    echo "  base-dirty: $f is already unformatted at $base under this rustfmt"
  fi
done
if [ "$calibration_dirty" -ne 0 ]; then
  echo "prepush-fmt: BASE NOT CLEAN under this rustfmt — the local toolchain is a different" >&2
  echo "             formatting generation than the base tree. Fix the toolchain or trust CI; do" >&2
  echo "             not read this run as a verdict on the branch." >&2
  exit 3
fi
echo "  ok   base clean under this rustfmt — tip verdicts are valid"

dirty=0
for f in "${changed[@]}"; do
  if ! check_one "$f"; then
    dirty=$((dirty + 1))
    echo "  DIRTY: $f"
    rustfmt --edition 2021 --check --config skip_children=true "$f" 2>&1 | sed -n '1,12p'
  fi
done
if [ "$dirty" -ne 0 ]; then
  echo "prepush-fmt: $dirty file(s) need formatting — run 'rustfmt --edition 2021 <file>' and re-stage." >&2
  echo "             A push in this state reds fmt-clippy, which SKIPS the whole test stage." >&2
  exit 1
fi
echo "prepush-fmt: all changed .rs files are formatted."
