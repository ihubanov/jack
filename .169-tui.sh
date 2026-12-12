#!/bin/bash
# #169: full tui_pty re-run at the pushed HEAD. The first run lost one render row
# (T-18); three isolated re-runs of that row passed, so this records a full green line.
set -u
: "${JACK_CHECK_HOST:?set JACK_CHECK_HOST to the build host}"
top="$(git rev-parse --show-toplevel)" || exit 2
cd "$top" || exit 2
timeout 5400 ssh -o BatchMode=yes "${JACK_CHECK_HOST:?}" bash -s <<'REMOTE'
set -u
cd ~/jack-check/src-cli169 || exit 2
export CARGO_HOME="$HOME/.cargo"
export CARGO_TARGET_DIR=~/Documents/jack-fleet-targets/target-cli169
~/Documents/tmp/one-at-a-time ~/.cargo/bin/cargo test -p jack-cli \
  --features live-transport,tui --test tui_pty -- --test-threads=1 >/tmp/tui169b.log 2>&1
echo "FULL tui_pty rc=$?"
grep -E "^test result|^failures:" /tmp/tui169b.log | head -5
REMOTE
