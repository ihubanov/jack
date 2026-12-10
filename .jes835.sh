#!/bin/bash
set -u
top="$(git rev-parse --show-toplevel)" || exit 2
cd "$top"; slot="$(basename "$top")"; run="$slot.$$.$(date +%s)"
git ls-files -z --cached --others --exclude-standard | tar --null -T - -czf - 2>/dev/null \
  | timeout 120 ssh -o BatchMode=yes -o ConnectTimeout=8 jetson-agx-orin "mkdir -p ~/jack-check/in-$run && tar -xzf - -C ~/jack-check/in-$run" || { echo "copy failed"; exit 2; }
timeout 5400 ssh -o BatchMode=yes jetson-agx-orin bash -s "$slot" "$run" <<'REMOTE'
slot="$1"; run="$2"
exec 9>~/jack-check/lock; flock -w 3300 9 || exit 3
rm -rf ~/Documents/jack-check/src-8-$slot && mv ~/Documents/jack-check/in-$run ~/Documents/jack-check/src-8-$slot || exit 2
cd ~/Documents/jack-check/src-8-$slot || exit 2
mkdir -p ~/Documents/jack-fleet-targets
export CARGO_TARGET_DIR=~/Documents/jack-fleet-targets/target-8-$slot
L=/tmp/jes835-$slot.log; : > "$L"; rc=0
echo "== fmt ==" >> "$L"
nice -n 10 ~/.cargo/bin/cargo fmt --all -- --check >> "$L" 2>&1 || rc=1
echo "== clippy default ==" >> "$L"
nice -n 10 ~/.cargo/bin/cargo clippy -p jack-tui -p jack-cli --all-targets --features tui --message-format=short -- -D warnings >> "$L" 2>&1 || rc=1
echo "== clippy all-features ==" >> "$L"
nice -n 10 ~/.cargo/bin/cargo clippy -p jack-tui -p jack-cli --all-targets --all-features --message-format=short -- -D warnings >> "$L" 2>&1 || rc=1
echo "== tests ==" >> "$L"
for name in tui::tests::an_over_long_notice_scrolls_to_its_tail_and_back \
            tui::tests::a_fitting_notice_never_moves \
            tui::tests::the_leading_context_stays_fixed_while_the_notice_scrolls \
            tui::tests::typing_pauses_the_marquee_at_80_and_160_columns; do
  nice -n 10 ~/.cargo/bin/cargo test -p jack-tui --lib --features tui -- "$name" --exact >> "$L" 2>&1 || rc=1
done
echo "== verdict rc=$rc ==" >> "$L"
grep -E '^error|: error|FAILED|panicked|test result:|^== ' "$L" | tail -30
exit $rc
REMOTE
rc=$?; [ $rc -eq 0 ] && echo "jes835: OK" || echo "jes835: FAILED ($rc)"; exit $rc
