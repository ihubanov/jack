#!/bin/bash
# #169: re-run ONLY the T-18 streaming-clip row, twice, to separate a flake from a regression.
set -u
: "${JACK_CHECK_HOST:?set JACK_CHECK_HOST to the build host}"
top="$(git rev-parse --show-toplevel)" || exit 2
cd "$top" || exit 2
timeout 5400 ssh -o BatchMode=yes "${JACK_CHECK_HOST:?}" bash -s <<'REMOTE'
set -u
src=~/jack-check/src-cli169
cd "$src" || exit 2
export CARGO_HOME="$HOME/.cargo"
export CARGO_TARGET_DIR=~/Documents/jack-fleet-targets/target-cli169
cargo=~/.cargo/bin/cargo
oat=~/Documents/tmp/one-at-a-time
echo "HEAD $(git rev-parse --short HEAD 2>/dev/null || echo none)"
for i in 1 2 3; do
  "$oat" "$cargo" test -p jack-cli --features live-transport,tui --test tui_pty -- \
    gate36_streaming_tail_is_clipped_to_its_last_complete_line --test-threads=1 \
    >/tmp/t18-$i.log 2>&1
  echo "RUN $i rc=$?"
  grep -E "^test result" /tmp/t18-$i.log
done
REMOTE
