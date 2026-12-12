#!/bin/bash
# #169: compile-check jack-cli (the crate whose wiring this change touches) on the build host.
# Heavy runs go through ~/Documents/tmp/one-at-a-time so they queue against other lanes.
set -u
: "${JACK_CHECK_HOST:?set JACK_CHECK_HOST to the build host}"
top="$(git rev-parse --show-toplevel)" || exit 2
cd "$top" || exit 2
slot="cli169"
run="$slot.$$.$(date +%s)"
echo "=== copy tree (HEAD $(git rev-parse --short HEAD))"
git ls-files -z --cached --others --exclude-standard \
  | tar --null -T - -czf /tmp/t169c-$run.tgz --exclude='.jack' --exclude='.worktrees' --exclude='.tmp-*' 2>/dev/null
timeout 1800 ssh -o BatchMode=yes -o ConnectTimeout=8 "${JACK_CHECK_HOST:?set JACK_CHECK_HOST}" \
  "mkdir -p ~/jack-check/in-$run && tar -xzf - -C ~/jack-check/in-$run" < /tmp/t169c-$run.tgz \
  || { echo "copy failed"; exit 2; }
rm -f /tmp/t169c-$run.tgz

timeout 9000 ssh -o BatchMode=yes "${JACK_CHECK_HOST:?set JACK_CHECK_HOST}" bash -s "$slot" "$run" <<'REMOTE'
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
oat=~/Documents/tmp/one-at-a-time

echo "########## clippy on jack-cli with the feature set its tests need (brief: live-transport)"
"$oat" "$cargo" clippy -p jack-cli --all-targets --features live-transport,tui --message-format=short \
  -- -D warnings >/tmp/c169-cli.log 2>&1
rc=$?; tail -25 /tmp/c169-cli.log
[ $rc -ne 0 ] && { echo "CLIPPY FAILED"; exit 1; }
echo "CLIPPY OK"

echo "########## the jack-cli binaries that exercise the unattended/asker wiring (#551)"
for t in roster_794 tui_pty; do
  echo "----- $t (with live-transport, else it compiles to 0 tests)"
  "$oat" "$cargo" test -p jack-cli --features live-transport,tui --test "$t" -- --test-threads=1 \
    >/tmp/t169c-$t.log 2>&1
  rc=$?
  echo "TEST $t rc=$rc"
  grep -E "^test result|^failures:|^    [a-z_:]+$" -A10 /tmp/t169c-$t.log | head -20
done
REMOTE
echo "remote rc=$?"
