#!/bin/bash
# Batch-2 verification on the Jetson. Mirrors the CI jobs: fmt, four clippy legs,
# publish-surface, lint-gates, and the touched crates' tests.
cd "$HOME/Documents/tmp/b2" || exit 1
export PATH="$HOME/.cargo/bin:$PATH"
export TMPDIR="$HOME/Documents/tmp"
export CARGO_TARGET_DIR="$HOME/Documents/tmp/b2target"
export JACK_MEMORY=off
unset JACK_SAGE_URL
export JACK_CI_DIRECT_EGRESS=1
say() { printf '\n########## %s\n' "$*"; }

say "fmt --check"
cargo fmt --all -- --check >/tmp/b2.fmt 2>&1
echo "FMT rc=$?"
tail -20 /tmp/b2.fmt

say "clippy 1/4 default"
cargo clippy --workspace --all-targets -- -D warnings >/tmp/b2.c1 2>&1
echo "CLIPPY default rc=$?"
say "clippy 2/4 live-transport"
cargo clippy -p jack-dynmem -p jack-provider -p jack-core --all-targets --features live-transport -- -D warnings >/tmp/b2.c2 2>&1
echo "CLIPPY live rc=$?"
say "clippy 3/4 jack-tui/tui"
cargo clippy --workspace --all-targets --features jack-tui/tui -- -D warnings >/tmp/b2.c3 2>&1
echo "CLIPPY tui rc=$?"
say "clippy 4/4 jack-cli tui"
cargo clippy -p jack-cli --features tui -- -D warnings >/tmp/b2.c4 2>&1
echo "CLIPPY cli-tui rc=$?"

say "publish-surface"
exp=$(mktemp -d)
bash ops/publish-export.sh "$exp" >/tmp/b2.px 2>&1
echo "export rc=$?"
tail -3 /tmp/b2.px
bash ops/publish-gate.sh "$exp" >/tmp/b2.pg 2>&1
echo "gate rc=$?"
tail -4 /tmp/b2.pg
bash ops/publish-voice-gate.sh "$exp" >/tmp/b2.pv 2>&1
echo "voice rc=$?"
tail -3 /tmp/b2.pv

say "lint-gates"
: >/tmp/b2.lint
while IFS= read -r c; do
  [ -z "$c" ] && continue
  printf '== %s\n' "$c" >>/tmp/b2.lint
  eval "$c" >>/tmp/b2.lint 2>&1
  echo "   rc=$?" >>/tmp/b2.lint
done <<'CMDS'
bash conformance/gates/gate-wiring/check.sh --self-test
bash conformance/gates/gate-wiring/tui-pty-coverage.sh --self-test
bash conformance/gates/gate-wiring/tui-pty-coverage.sh
bash conformance/gates/gate-wiring/gated-test-files.sh --self-test
bash conformance/gates/gate-wiring/gated-test-files.sh
python3 ops/gated-test-coverage.py --self-test
python3 ops/gated-test-coverage.py
bash ops/feature-switches-gate.sh --self-test
bash ops/feature-switches-gate.sh
bash ./run-jack-session.sh --self-test
python3 ops/ci-watch.py --self-test
python3 conformance/gates/ci-needs-coherence/check.py --self-test
python3 conformance/gates/ci-needs-coherence/check.py
python3 conformance/gates/kanban-node/check.py --self-test
bash ops/parity/run.sh --self-test
bash ops/parity/staleness.sh --self-test
python3 ops/twin-pipeline-gate.py --self-test
CMDS
echo "LINT non-zero rc count: $(grep -cE '^   rc=[^0]' /tmp/b2.lint)"
grep -B3 -E '^   rc=[^0]' /tmp/b2.lint | head -40

say "tests jack-core"
cargo test -p jack-core --all-features -- --test-threads=2 >/tmp/b2.t1 2>&1
echo "TEST core rc=$?"
grep -E '^test result:' /tmp/b2.t1
say "tests jack-cli bins"
cargo test -p jack-cli --bins >/tmp/b2.t2 2>&1
echo "TEST cli rc=$?"
grep -E '^test result:' /tmp/b2.t2
say "tests jack-tools"
cargo test -p jack-tools >/tmp/b2.t3 2>&1
echo "TEST tools rc=$?"
grep -E '^test result:' /tmp/b2.t3

say DONE
