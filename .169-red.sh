#!/bin/bash
# #169 RED PROOF: revert ONLY the source fix, keep the new test, and show it FAILS on main.
# Same transport as .169-jetson.sh; runs on the Jetson.
set -u
top="$(git rev-parse --show-toplevel)" || exit 2
cd "$top" || exit 2
slot="red169"
run="$slot.$$.$(date +%s)"
echo "=== copy tree (HEAD $(git rev-parse --short HEAD))"
git ls-files -z --cached --others --exclude-standard \
  | tar --null -T - -czf /tmp/t169r-$run.tgz --exclude='.jack' --exclude='.worktrees' --exclude='.tmp-*' 2>/dev/null
timeout 1800 ssh -o BatchMode=yes -o ConnectTimeout=8 jetson-agx-orin \
  "mkdir -p ~/jack-check/in-$run && tar -xzf - -C ~/jack-check/in-$run" < /tmp/t169r-$run.tgz \
  || { echo "copy failed"; exit 2; }
rm -f /tmp/t169r-$run.tgz

timeout 9000 ssh -o BatchMode=yes jetson-agx-orin bash -s "$slot" "$run" <<'REMOTE'
set -u
slot="$1"; run="$2"
mkdir -p ~/jack-check
exec 9>~/jack-check/lock-$slot
flock -w 8400 9 || { echo "lock timeout"; exit 3; }
src=~/jack-check/src-$slot
rm -rf "$src" && mv ~/jack-check/in-$run "$src" || exit 2
cd "$src" || exit 2
export CARGO_HOME="$HOME/.cargo"
export CARGO_TARGET_DIR=~/Documents/jack-fleet-targets/target-$slot
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0
mkdir -p "$CARGO_TARGET_DIR"
cargo=~/.cargo/bin/cargo
low() { nice -n 10 ionice -c3 "$@"; }

echo "########## revert ONLY crates/jack-core/src/agent.rs to main (keep lib.rs + the test)"
git checkout origin/main -- crates/jack-core/src/agent.rs
# lib.rs exports EMPTY_ESCAPE_ROUNDS, which main's agent.rs does not define — re-export may fail.
# Keep the export only if it is absent from main's agent.rs, else revert lib.rs too.
if ! grep -q 'EMPTY_ESCAPE_ROUNDS' crates/jack-core/src/agent.rs; then
  echo "main lacks EMPTY_ESCAPE_ROUNDS — reverting lib.rs too (the test then cannot size itself from it)"
  git checkout origin/main -- crates/jack-core/src/lib.rs
fi
echo "FIX PRESENT? $(grep -c 'action=escape-empty' crates/jack-core/src/agent.rs) escape-empty line(s)"

echo "########## the row that must FAIL without the fix"
low "$cargo" test -p jack-core --test empty_reply_686 -- \
  an_unattended_run_backs_off_and_re_fires_instead_of_ending --test-threads=1 \
  >/tmp/t169red.log 2>&1
rc=$?
echo "RED PROOF rc=$rc (expect NON-ZERO)"
grep -E "^test result|^failures:|panicked|^    [a-z_]+$" -A6 /tmp/t169red.log | head -30
REMOTE
echo "remote rc=$?"
