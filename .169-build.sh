#!/bin/bash
# #169: fmt + the tests this change touches, on the build host (`JACK_CHECK_HOST`). No local cargo (#412).
set -u
: "${JACK_CHECK_HOST:?set JACK_CHECK_HOST to the build host}"
top="$(git rev-parse --show-toplevel)" || exit 2
cd "$top" || exit 2
slot="$(basename "$top")"
run="$slot.$$.$(date +%s)"
echo "=== copy tree ($slot, HEAD $(git rev-parse --short HEAD), dirty $(git status --porcelain | wc -l | tr -d ' ') files)"
git ls-files -z --cached --others --exclude-standard \
  | tar --null -T - -czf /tmp/t169-$run.tgz --exclude='.jack' --exclude='.worktrees' --exclude='.tmp-*' 2>/dev/null
ls -lh /tmp/t169-$run.tgz
timeout 1800 ssh -o BatchMode=yes -o ConnectTimeout=8 "${JACK_CHECK_HOST:?set JACK_CHECK_HOST}" \
  "mkdir -p ~/jack-check/in-$run && tar -xzf - -C ~/jack-check/in-$run" < /tmp/t169-$run.tgz \
  || { echo "copy failed"; exit 2; }
rm -f /tmp/t169-$run.tgz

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
mkdir -p ~/Documents/tmp "$CARGO_TARGET_DIR"
cargo=~/.cargo/bin/cargo
low() { nice -n 10 ionice -c3 "$@"; }
oat=~/Documents/tmp/one-at-a-time  # shared heavy-run lock across lanes

echo "########## rustfmt on the touched files (writes, so later legs see the formatted tree)"
low ~/.cargo/bin/rustfmt --edition 2021 \
  crates/jack-core/src/agent.rs crates/jack-core/src/lib.rs \
  crates/jack-cli/src/interactive.rs crates/jack-core/tests/empty_reply_686.rs \
  crates/jack-cli/tests/empty_stream_725.rs
fmt_rc=$?
echo "FMT_RC=$fmt_rc"
[ "$fmt_rc" -eq 0 ] && echo "FMT OK" || echo "FMT FAILED"

echo "########## the #686 empty-reply binary (the new #169 rows live here)"
"$oat" "$cargo" test -p jack-core --test empty_reply_686 -- --test-threads=1 >/tmp/t169-686.log 2>&1
rc=$?
echo "TEST empty_reply_686 rc=$rc"
grep -E "^test result|^failures:|^    [a-z_]+$|^error(\[|:)" -A20 /tmp/t169-686.log | head -40

echo "########## the #725 empty-stream sibling"
"$oat" "$cargo" test -p jack-core --test empty_stream_retry_725 -- --test-threads=1 >/tmp/t169-725.log 2>&1
rc=$?
echo "TEST empty_stream_retry_725 rc=$rc"
grep -E "^test result|^failures:|^    [a-z_]+$|^error(\[|:)" -A20 /tmp/t169-725.log | head -30

echo "########## the #725 empty-stream CLI ladder (7 calls: TRIES + ESCAPES + 1)"
"$oat" "$cargo" test -p jack-cli --features live-transport \
  --test empty_stream_725 -- --test-threads=1 >/tmp/t169-725cli.log 2>&1
rc=$?
echo "TEST empty_stream_725 rc=$rc"
grep -E "^test result|^failures:|^    [a-z_]+$|^error(\[|:)" -A20 /tmp/t169-725cli.log | head -30

echo "########## jack-core lib tests (AgentConfig gained a field; Default is asserted here)"
"$oat" "$cargo" test -p jack-core --lib -- --test-threads=1 >/tmp/t169-lib.log 2>&1
rc=$?
echo "LIB rc=$rc"
grep -E "^test result|^failures:" -A20 /tmp/t169-lib.log | head -30
REMOTE
echo "remote rc=$?"
