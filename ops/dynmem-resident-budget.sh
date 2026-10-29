#!/usr/bin/env bash
# #277 witness — does the SHIPPED binary bound its resident tool-result payload across prompts?
#
#   ops/dynmem-resident-budget.sh --binary <path/to/jack> [--turns N] [--budget-kib N]
#   ops/dynmem-resident-budget.sh --binary <path/to/jack> --scenario write [--turns N]
#   ops/dynmem-resident-budget.sh --self-test
#
# Drives N prompts of ONE session through the shipped binary against a loopback stub model, reads
# the `RESIDENT-STATS` line the binary prints on both sides of the per-run release, and prints one
# machine line per turn plus a terminal `BOUND: arm=…` line.
#
# Two arms run by default and the verdict is the worst: `read` alternates a large text Read and a
# large image Read (tool-RESULT payload), `write` asks for a `Write` whose `content` is the payload
# (tool-USE input body — the class #277 R1 found retained, counted zero, never evicted).
#
# Verdict: PASS only with at least one observed drop AND every post-drop sample under the limit.
# No drop with NO growth is INCONCLUSIVE (genuinely vacuous), never a pass; no drop while the
# ledger GREW is FAIL — counted bytes that were never released.
#
# Scope of that FAIL, exactly: growth is read off the binary's net ledger, so it can only see a
# COUNTED class. An UNCOUNTED payload cannot move the ledger — it reads flat and lands in
# INCONCLUSIVE here. That axis is not this harness's: the Rust control arm
# (`write_bodies_are_bounded_and_the_count_is_non_vacuous` with `ResidentLimits::disabled()`)
# requires uncounted growth to exceed the bound, so it cannot pass on the pre-#277 `_ => 0`.
#
# Named WITHOUT "gate" on purpose: this is a measurement harness, not a gate, and the meta-gate's
# gate-wiring check keys on the FNMATCH pattern `ops/*gate*` — a false wiring RED here would be the
# gate inventing a job it cannot judge.
#
# The logic lives in dynmem_resident_budget.py (python3, stdlib only). Exit: 0 PASS · 1 FAIL ·
# 2 INCONCLUSIVE · 3 harness error.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
exec python3 "$HERE/dynmem_resident_budget.py" "$@"
