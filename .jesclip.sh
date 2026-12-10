#!/bin/bash
set -u
top="$(git rev-parse --show-toplevel)" || exit 2
cd "$top"; slot="$(basename "$top")"; run="$slot.$$.$(date +%s)"
git ls-files -z --cached --others --exclude-standard | tar --null -T - -czf - 2>/dev/null \
  | timeout 120 ssh -o BatchMode=yes -o ConnectTimeout=8 jetson-agx-orin "mkdir -p ~/jack-check/in-$run && tar -xzf - -C ~/jack-check/in-$run" || { echo "copy failed"; exit 2; }
timeout 3600 ssh -o BatchMode=yes jetson-agx-orin bash -s "$slot" "$run" <<'REMOTE'
slot="$1"; run="$2"
exec 9>~/jack-check/lock; flock -w 3300 9 || exit 3
rm -rf ~/Documents/jack-check/src-c-$slot && mv ~/Documents/jack-check/in-$run ~/Documents/jack-check/src-c-$slot || exit 2
cd ~/Documents/jack-check/src-c-$slot || exit 2
mkdir -p ~/Documents/jack-fleet-targets
export CARGO_TARGET_DIR=~/Documents/jack-fleet-targets/target-c-$slot
L=/tmp/jesclip-$slot.log; : > "$L"; rc=0
echo "== clippy default ==" >> "$L"
nice -n 10 ~/.cargo/bin/cargo clippy -p jack-cli --all-targets --message-format=short -- -D warnings >> "$L" 2>&1 || rc=1
echo "== build tests ==" >> "$L"
nice -n 10 ~/.cargo/bin/cargo build -p jack-cli --tests >> "$L" 2>&1 || rc=1
echo "== verdict rc=$rc ==" >> "$L"
grep -E '^error|: error|FAILED|test result:|^== ' "$L" | tail -30
exit $rc
REMOTE
rc=$?; [ $rc -eq 0 ] && echo "jesclip: OK" || echo "jesclip: FAILED ($rc)"; exit $rc
