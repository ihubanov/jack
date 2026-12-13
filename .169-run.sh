#!/bin/bash
# #169 resume: fmt + ONLY the touched tests, on the build host (`JACK_CHECK_HOST`).
# The raw 'test result:' lines land in .169-test.log (this subtask's own write); the tree is
# copied so nothing builds on the laptop (#412), and every temp/target lives under ~/Documents.
set -u
: "${JACK_CHECK_HOST:?set JACK_CHECK_HOST to the build host}"
top="$(git rev-parse --show-toplevel)" || exit 2
cd "$top" || exit 2
out="$top/.169-test.log"
slot="$(basename "$top")"
run="$slot.$$.$(date +%s)"
: > "$out"
echo "HEAD $(git rev-parse --short HEAD) branch $(git rev-parse --abbrev-ref HEAD) dirty $(git status --porcelain | grep -vc '^??') tracked" | tee -a "$out"
git ls-files -z --cached --others --exclude-standard \
  | tar --null -T - -czf /tmp/t169-$run.tgz --exclude='.jack' --exclude='.worktrees' --exclude='.tmp-*' 2>/dev/null
ls -lh /tmp/t169-$run.tgz | awk '{print "tarball", $5}' | tee -a "$out"
timeout 1800 ssh -o BatchMode=yes -o ConnectTimeout=8 "$JACK_CHECK_HOST" \
  "mkdir -p ~/jack-check/in-$run && tar -xzf - -C ~/jack-check/in-$run" < /tmp/t169-$run.tgz \
  || { echo "copy failed" | tee -a "$out"; exit 2; }
rm -f /tmp/t169-$run.tgz

timeout 9000 ssh -o BatchMode=yes "$JACK_CHECK_HOST" bash -s "$slot" "$run" <<'REMOTE' 2>&1 | tee -a "$out"
set -u
slot="$1"; run="$2"
mkdir -p ~/jack-check "$HOME/Documents/tmp"
export TMPDIR="$HOME/Documents/tmp"
exec 9>~/jack-check/lock-$slot
flock -w 8400 9 || { echo "lock timeout"; exit 3; }
src=~/jack-check/src-$slot
rm -rf "$src" && mv ~/jack-check/in-$run "$src" || exit 2
cd "$src" || exit 2
export CARGO_HOME="$HOME/.cargo"
export CARGO_TARGET_DIR="$HOME/Documents/jack-fleet-targets/target-$slot"
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0
mkdir -p "$CARGO_TARGET_DIR"
cargo=~/.cargo/bin/cargo
low() { nice -n 10 ionice -c3 "$@"; }
oat="$HOME/Documents/tmp/one-at-a-time"  # shared heavy-run lock across lanes

echo "########## rustfmt on every touched file"
low ~/.cargo/bin/rustfmt --edition 2021 \
  crates/jack-core/src/agent.rs crates/jack-core/src/lib.rs \
  crates/jack-cli/src/interactive.rs crates/jack-core/tests/empty_reply_686.rs \
  crates/jack-cli/tests/empty_stream_725.rs
fmt_rc=$?
echo "FMT_RC=$fmt_rc"
[ "$fmt_rc" -eq 0 ] && echo "FMT OK" || echo "FMT FAILED"

echo "########## #686 empty-reply binary (the #169 rows live here)"
"$oat" "$cargo" test -p jack-core --test empty_reply_686 -- --test-threads=1 >/tmp/t169-686.log 2>&1
echo "TEST empty_reply_686 rc=$?"
grep -aE "^test result|^failures:|^    [a-z_]+$|^error(\[|:)" -A20 /tmp/t169-686.log | head -40

echo "########## #725 core sibling"
"$oat" "$cargo" test -p jack-core --test empty_stream_retry_725 -- --test-threads=1 >/tmp/t169-725.log 2>&1
echo "TEST empty_stream_retry_725 rc=$?"
grep -aE "^test result|^failures:|^    [a-z_]+$|^error(\[|:)" -A20 /tmp/t169-725.log | head -30

echo "########## #725 CLI ladder (7 calls: TRIES + ESCAPES + 1)"
"$oat" "$cargo" test -p jack-cli --features live-transport \
  --test empty_stream_725 -- --test-threads=1 >/tmp/t169-725cli.log 2>&1
echo "TEST empty_stream_725 rc=$?"
grep -aE "^test result|^failures:|^    [a-z_]+$|^error(\[|:)" -A20 /tmp/t169-725cli.log | head -30

echo "########## #170 resume equivalence (must stay green through the merge)"
"$oat" "$cargo" test -p jack-core --lib request_equivalence_170 -- --test-threads=1 >/tmp/t169-170.log 2>&1
echo "EQ170 rc=$?"
grep -aE "^test result|^failures:|^    [a-z_]+$" /tmp/t169-170.log | head -10

echo "########## clippy on the touched crates"
"$oat" "$cargo" clippy -p jack-core -p jack-cli --all-targets \
  --features live-transport,tui -- -D warnings >/tmp/t169-clippy.log 2>&1
echo "CLIPPY rc=$?"
grep -aE "^(error|warning)" /tmp/t169-clippy.log | head -20

echo "########## jack-core lib (#892 verify-refusal ceiling pinned here)"
"$oat" "$cargo" test -p jack-core --lib -- --test-threads=1 >/tmp/t169-lib.log 2>&1
echo "LIB rc=$?"
grep -aE "^test result|^failures:" -A20 /tmp/t169-lib.log | head -30
REMOTE
echo "remote rc=$?" | tee -a "$out"
