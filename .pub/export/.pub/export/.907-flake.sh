#!/bin/bash
# #907 flake: run the suspect test 20x against a CONTROL tree (origin/main) and a FIX tree, and
# report the failure count of each. A fix without a reproducing control is not a fix.
#
# Both trees are staged by the caller as in-<ctrl> and in-<fix> under ~/Documents/tmp.
set -u
ctrl_run="${1:?control run id}"
fix_run="${2:?fix run id}"
root="$HOME/Documents/tmp"
target="$root/907-t"
test_name='websearch::tests::a_page_that_never_follows_is_refused_by_name'

exec 9>"$root/one-at-a-time"
flock -w 3300 9 || { echo "RUNNER: lock timeout"; exit 3; }

export CARGO_TARGET_DIR="$target"
export CARGO_INCREMENTAL=0

run_tree() {
    local label="$1" run="$2"
    local src="$root/src-$run"
    rm -rf "$src"
    mv "$root/in-$run" "$src" || { echo "RUNNER: no staged tree $src"; return 2; }
    cd "$src" || return 2
    export TMPDIR="$root/tmp-$run"
    mkdir -p "$TMPDIR"

    echo "=== $label: build (once) ==="
    if ! nice -n 10 ~/.cargo/bin/cargo test -p jack-tools --features webfetch --lib \
            --no-run --message-format=short > "$root/$label-build.log" 2>&1; then
        echo "=== $label: BUILD FAILED ==="; tail -25 "$root/$label-build.log"; return 2
    fi

    local pass=0 fail=0
    for i in $(seq 1 20); do
        if nice -n 10 ~/.cargo/bin/cargo test -p jack-tools --features webfetch --lib \
               "$test_name" -- --exact > "$root/$label-$i.log" 2>&1; then
            pass=$((pass+1))
        else
            fail=$((fail+1))
            echo "--- $label run $i: FAIL"
            grep -E 'panicked|UNAVAILABLE|assertion' "$root/$label-$i.log" | head -3
        fi
    done
    echo "=== $label: $pass pass / $fail FAIL of 20 ==="
    cd "$root" || true
    rm -rf "$src" "$TMPDIR"
    return 0
}

run_tree control "$ctrl_run"
ctrl_rc=$?
run_tree fix "$fix_run"
fix_rc=$?

echo "=== SUMMARY ==="
if [ $ctrl_rc -ne 0 ] || [ $fix_rc -ne 0 ]; then
    echo "RUNNER: a build failed (control rc=$ctrl_rc fix rc=$fix_rc)"
    exit 1
fi
echo "RUNNER: DONE"
echo "=== survivors ==="
pgrep -af 'sleep 600|while :; do sleep' | head -5
exit 0
