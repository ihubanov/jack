#!/usr/bin/env bash
# #793: regenerate crates/jack-cli/src/generated/self-map.json from THIS tree.
# The new JACK_TAKEOVER_AGENTIC literal drifts the committed map (the pre-push guard and CI's
# conformance gate both check it). The map must come from a `--workspace --all-features` build:
# the tool registry is feature-gated, so a default-features binary emits a different `tools`
# section. Nothing compiles on the laptop (#412), so the build runs on the Jetson.
set -uo pipefail
SLOT=l4-793
SRC=/media/data/fun-noSync/tools/jack-wt/jack-793
DST=/home/sniffski/Documents/tmp/jack793
TGT=/home/sniffski/Documents/jack-fleet-targets/target-$SLOT
SSH="ssh -o BatchMode=yes -o ConnectTimeout=10 jetson-agx-orin"

echo "== sync worktree -> jetson =="
rsync -a --delete \
  --exclude 'target/' --exclude '.git' --exclude '.tmp-jack-trial/' \
  "$SRC"/ "jetson-agx-orin:$DST"/ || { echo "regen: rsync FAILED"; exit 9; }

echo "== build --workspace --all-features =="
$SSH "cd $DST && nice -n 15 ionice -c3 env CARGO_TARGET_DIR=$TGT nice -n 15 ionice -c3 ~/.cargo/bin/cargo build --workspace --all-features" 2>&1 | tail -6
brc=${PIPESTATUS[0]}
echo "regen: build rc=$brc"
[ "$brc" = 0 ] || { echo "regen: BUILD FAILED"; exit "$brc"; }

echo "== generate the map remotely =="
$SSH "cd $DST && JACK_BIN=$TGT/debug/jack bash ops/self-map-regen.sh --write" 2>&1 | tail -6
grc=${PIPESTATUS[0]}
echo "regen: generate rc=$grc"
[ "$grc" = 0 ] || { echo "regen: GENERATE FAILED"; exit "$grc"; }

echo "== pull the artifact back =="
rsync -a "jetson-agx-orin:$DST/crates/jack-cli/src/generated/self-map.json" \
  "$SRC/crates/jack-cli/src/generated/self-map.json" || { echo "regen: pull FAILED"; exit 9; }
echo "regen: DONE, pulled self-map.json"
