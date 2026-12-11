#!/bin/bash
# #169: regenerate crates/jack-cli/src/generated/self-map.json on the build host (#412: no laptop build),
# then pull the artifact back. Mirrors ops/self-map-regen.sh --write with JACK_BIN supplied.
set -u
: "${JACK_CHECK_HOST:?set JACK_CHECK_HOST to the build host}"
top="$(git rev-parse --show-toplevel)" || exit 2
cd "$top" || exit 2
slot="sm169"
run="$slot.$$.$(date +%s)"
art=crates/jack-cli/src/generated/self-map.json
echo "=== copy tree (HEAD $(git rev-parse --short HEAD))"
git ls-files -z --cached --others --exclude-standard \
  | tar --null -T - -czf /tmp/t169sm-$run.tgz --exclude='.jack' --exclude='.worktrees' --exclude='.tmp-*' 2>/dev/null
timeout 1800 ssh -o BatchMode=yes -o ConnectTimeout=8 "${JACK_CHECK_HOST:?set JACK_CHECK_HOST}" \
  "mkdir -p ~/jack-check/in-$run && tar -xzf - -C ~/jack-check/in-$run" < /tmp/t169sm-$run.tgz \
  || { echo "copy failed"; exit 2; }
rm -f /tmp/t169sm-$run.tgz

timeout 9000 ssh -o BatchMode=yes "${JACK_CHECK_HOST:?set JACK_CHECK_HOST}" bash -s "$slot" "$run" <<'REMOTE'
set -u
: "${JACK_CHECK_HOST:?set JACK_CHECK_HOST to the build host}"
slot="$1"; run="$2"
mkdir -p ~/jack-check
exec 9>~/jack-check/lock-$slot
flock -w 8400 9 || { echo "lock timeout"; exit 3; }
src=~/jack-check/src-$slot
rm -rf "$src" && mv ~/jack-check/in-$run "$src" || exit 2
cd "$src" || exit 2
export CARGO_HOME="$HOME/.cargo"
export CARGO_TARGET_DIR=~/Documents/jack-fleet-targets/target-$slot
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0
mkdir -p "$CARGO_TARGET_DIR"
cargo=~/.cargo/bin/cargo
low() { nice -n 10 ionice -c3 "$@"; }
oat=~/Documents/tmp/one-at-a-time  # shared heavy-run lock across lanes

echo "########## all-features build (the feature set is part of the map's contract)"
"$oat" "$cargo" build --workspace --all-features >/tmp/sm169-build.log 2>&1
rc=$?; tail -15 /tmp/sm169-build.log
[ $rc -ne 0 ] && { echo "BUILD FAILED"; exit 1; }
echo "BUILD OK"

echo "########## regenerate the artifact from the built binary"
JACK_BIN="$CARGO_TARGET_DIR/debug/jack" bash ops/self-map-regen.sh --write || exit 1
grep -c "JACK_EMPTY_ESCAPE_BASE_MS" crates/jack-cli/src/generated/self-map.json \
  && echo "NEW LITERAL PRESENT" || { echo "literal missing from the map"; exit 1; }
REMOTE
rc=$?
echo "remote rc=$rc"
[ $rc -ne 0 ] && exit $rc

echo "########## pull the artifact back"
ssh -o BatchMode=yes "${JACK_CHECK_HOST:?set JACK_CHECK_HOST}" "cat ~/jack-check/src-$slot/$art" > "$art" || { echo "pull failed"; exit 2; }
git diff --stat -- "$art"
