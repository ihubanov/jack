#!/usr/bin/env bash
# Meta-check (#205): the jack-cli pty gate suite is NAMED by a CI job, and its gate count is
# pinned — so a gate added to the suite cannot pass silently, and the suite cannot stop running
# because msrv-floor's rule narrowed.
#
# Why this exists: the pty gates (gate1..gate16 — the #78/#132/#145/#186/#189/#200 evidence family)
# live in crates/jack-cli/tests/tui_pty.rs, a DIFFERENT package from `-p jack-tui`. They execute
# only as a side effect of ONE line inside `msrv-floor` (`cargo test -p jack-cli --features tui`);
# `feature-tui` runs `-p jack-tui` and `test` runs `cargo test --workspace` with no `--features tui`,
# so neither runs them. If msrv-floor's rule ever narrows to Cargo.toml/Cargo.lock, every pty gate
# stops executing while staying green in the file. This check is table-driven off the ci file.
#
# Usage: tui-pty-coverage.sh [ci-file]   (default .gitlab-ci.yml)
set -u

CI="${1:-.gitlab-ci.yml}"
SUITE="crates/jack-cli/tests/tui_pty.rs"
# Bump this when a gate is added — and wire a job that NAMES the suite in the same change.
EXPECTED_GATES=27

fail=0

# (1) A CI job must NAME the suite. `--features tui` as a side effect does not count.
jobs="$(grep -nE 'tui_pty' "$CI" || true)"
if [ -z "$jobs" ]; then
  echo "RED: no CI job names '$SUITE'. The pty suite runs only as a side effect inside msrv-floor."
  fail=1
else
  echo "OK: a CI job names the pty suite:"
  echo "$jobs"
fi

# (2) The gate count must be pinned, so gate17 cannot be added to a file nothing runs.
if [ ! -f "$SUITE" ]; then
  echo "RED: suite '$SUITE' not found"
  fail=1
else
  n="$(grep -cE '^[[:space:]]*fn gate[0-9]+_' "$SUITE")"
  if [ "$n" != "$EXPECTED_GATES" ]; then
    echo "RED: '$SUITE' defines $n gate fn(s), pinned EXPECTED_GATES=$EXPECTED_GATES."
    echo "     Adding a gate means bumping EXPECTED_GATES AND wiring a job that names the suite."
    fail=1
  else
    echo "OK: $n gate fn(s), matching EXPECTED_GATES."
  fi
fi

# (3) No fixed TICK COUNT may return (#209): every wait goes through the shared, documented
#     deadline (`wait_until`). A per-gate integer measures the MACHINE's speed, not Jack's
#     behaviour — that is what flaked gate16 and gate18 on a contended runner. A grep-level guard so
#     the pattern cannot come back one gate at a time.
if grep -qE 'wait_for\([0-9]' "$SUITE"; then
  echo "RED: '$SUITE' still has a fixed-tick 'wait_for(<int>)' call site (#209) — use the shared deadline."
  grep -nE 'wait_for\([0-9]' "$SUITE"
  fail=1
else
  echo "OK: no fixed-tick wait_for call sites — all waits use the shared deadline."
fi

if [ "$fail" = 0 ]; then
  echo "PASS"
else
  echo "RED"
  exit 1
fi
