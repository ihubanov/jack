#!/bin/bash
# #169 RED PROOF: disable ONLY the escape gate (so the tree behaves as main does) and show the
# new row FAILS. The copied tree has no .git, so the gate is patched rather than reverted.
set -u
: "${JACK_CHECK_HOST:?set JACK_CHECK_HOST to the build host}"
top="$(git rev-parse --show-toplevel)" || exit 2
cd "$top" || exit 2
slot="red169"
run="$slot.$$.$(date +%s)"
echo "=== copy tree (HEAD $(git rev-parse --short HEAD))"
git ls-files -z --cached --others --exclude-standard \
  | tar --null -T - -czf /tmp/t169r-$run.tgz --exclude='.jack' --exclude='.worktrees' --exclude='.tmp-*' 2>/dev/null
timeout 1800 ssh -o BatchMode=yes -o ConnectTimeout=8 "${JACK_CHECK_HOST:?set JACK_CHECK_HOST}" \
  "mkdir -p ~/jack-check/in-$run && tar -xzf - -C ~/jack-check/in-$run" < /tmp/t169r-$run.tgz \
  || { echo "copy failed"; exit 2; }
rm -f /tmp/t169r-$run.tgz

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
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0
mkdir -p "$CARGO_TARGET_DIR"
cargo=~/.cargo/bin/cargo
low() { nice -n 10 ionice -c3 "$@"; }
oat=~/Documents/tmp/one-at-a-time  # shared heavy-run lock across lanes

echo "########## disable the escape gate — the tree now behaves as main does"
python3 - <<'PY'
import re
p = 'crates/jack-core/src/agent.rs'
s = open(p).read()
old = "&& would_end\n                    && empty_escapes < EMPTY_ESCAPE_ROUNDS"
assert old in s, "escape gate anchor moved"
s = s.replace(old, "&& would_end\n                    && false // RED PROOF: escape disabled\n                    && empty_escapes < EMPTY_ESCAPE_ROUNDS", 1)
open(p, 'w').write(s)
print("escape gate disabled")
PY

echo "########## the row that must FAIL without the fix"
"$oat" "$cargo" test -p jack-core --test empty_reply_686 -- \
  an_unattended_run_backs_off_and_re_fires_instead_of_ending --test-threads=1 \
  >/tmp/t169red.log 2>&1
rc=$?
echo "RED PROOF rc=$rc (expect NON-ZERO)"
grep -E "^test result|^failures:|panicked|^error(\[|:)" -A8 /tmp/t169red.log | head -30
REMOTE
echo "remote rc=$?"
