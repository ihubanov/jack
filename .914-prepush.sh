#!/bin/bash
# #914 pre-push: fmt, clippy -D warnings, workspace tests (live-transport), tui leg, orphan sweep.
# Runs on the build host ONLY. Serialised through ~/Documents/tmp/one-at-a-time with a BOUNDED wait
# (the old shared ~/jack-check/lock is permanently held by processes in another PID namespace).
set -u
slot=914-reap
# The staged tree is named by the CALLER, so the copy and this script agree on one id.
run="${1:?usage: prepush-914.sh <run-id>}"
root="$HOME/Documents/tmp"
mkdir -p "$root"
exec 9>"$root/one-at-a-time"
if ! flock -w 3300 9; then echo "PREPUSH: lock timeout on one-at-a-time"; exit 3; fi

# TMPDIR and the target dir both live on the NVMe tree, never /tmp.
export TMPDIR="$root/tmp-$run"
export CARGO_TARGET_DIR="$root/914-t"
export CARGO_INCREMENTAL=0
mkdir -p "$TMPDIR"

src="$root/src-$run"
rm -rf "$src"
mv "$root/in-$run" "$src" || { echo "PREPUSH: staged tree missing at $root/in-$run"; exit 2; }
cd "$src" || exit 2

fail=0
step() {
    local name="$1"; shift
    echo "=== $name ==="
    if "$@"; then echo "--- $name: ok"; else echo "--- $name: FAILED"; fail=1; fi
}

# fmt: only the files this branch touches (a whole-tree --check would flag pre-existing drift).
changed=$(git diff --name-only --diff-filter=d origin/main...HEAD -- '*.rs' 2>/dev/null)
if [ -n "$changed" ]; then
    echo "=== fmt ==="
    for f in $changed; do
        if ! ~/.cargo/bin/rustfmt --edition 2021 --check "$f" >/dev/null 2>&1; then
            echo "--- fmt: NOT CLEAN $f"; fail=1; ~/.cargo/bin/rustfmt --edition 2021 --check "$f" 2>&1 | head -20
        fi
    done
    [ "$fail" -eq 0 ] && echo "--- fmt: ok"
fi

step clippy nice -n 10 ~/.cargo/bin/cargo clippy --workspace --all-targets --message-format=short -- -D warnings
step tests-live-transport nice -n 10 ~/.cargo/bin/cargo test --workspace --features live-transport --message-format=short
step tests-tui nice -n 10 ~/.cargo/bin/cargo test -p jack-tui -p jack-cli --features jack-tui/tui,jack-cli/tui --message-format=short

# The point of the exercise: nothing this run started may still be alive.
echo "=== orphan sweep ==="
orphans=$(pgrep -af 'while :; do sleep|sleep 600|sleep 1000' 2>/dev/null | grep -v pgrep)
if [ -n "$orphans" ]; then
    echo "--- orphans SURVIVED this run:"
    printf '%s\n' "$orphans"
    fail=1
else
    echo "--- no orphaned sleep/while loops"
fi

cd "$HOME" || true
rm -rf "$src" "$TMPDIR"
if [ "$fail" -eq 0 ]; then echo "PREPUSH: OK"; exit 0; fi
echo "PREPUSH: FAILED"
exit 1
