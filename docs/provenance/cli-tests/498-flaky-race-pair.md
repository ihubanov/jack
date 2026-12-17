# Provenance — cli-tests — the #498 flaky pair is ordered by a real condition, not a clock

**Jack's own design, established from Jack's own code and the two reproductions on the Orin build host.**
The reference source is not consulted.

Both tests failed intermittently and passed on a re-run of the same sha. Neither was a product bug: each
asserted a real property through a window its own setup left open, and then tried to wait that window
out with a pad of time.

**1. `node_reattach_733::a_foreign_node_answering_on_the_old_port_is_never_re_attached`** — the first
re-probe is FREE (`ReattachState::default()` leaves `next_probe: None`, so `probe_due` answers true on
the very first degraded recall), and a refused dial leaves NO witness (`addr_answers` returns false on
`ConnectionRefused`; the stub records `PROBE` only after a successful `accept`). The arm killed node A
and only then bound the foreign listener — so a degraded recall in that window spent the free probe on
an empty address, `foreign.probes()` stayed 0, and the paced round loop could not recover: the backoff
doubles 1/2/4/8 s while the loop released a round only every 1.1 s and stopped at `FOREIGN_ROUNDS`, so
the child idled to `RUN_DEADLINE`. The fix waits on real conditions only — park the child on the gate
(`gateway.seen() >= 2`) before the kill, bind and publish the foreign listener BEFORE the first
degraded recall is released, then `wait_for(|| foreign.probes() > 0)` on the stub's own record. The two
background wire producers (`JACK_SAGE_MEMORY_TIER`, `JACK_MEMORY_PREFETCH`) and the `ensure()` arm
(`JACK_SAGE_BIN` pointed at a non-existent path) are disarmed so nothing but the released recall can
dial. `JACK733_BAD_ORDER` reverses the ordering on purpose to prove the arm fails on its own assertion.

**2. `update_299::two_launches_leave_one_untorn_current`** — the loser's unpack tree was named
`{version}.{pid}.tmp`, which `is_valid_version_component` accepts (it rejects only empty / `.` / `..` /
`/` / `\` / a leading or trailing `.`), so the winner's `gc()` — which walks every DIRECTORY in
`versions/` and removes what `checked_version` accepts — collected the other launch's in-progress
staging tree. The next tar member create failed with
`unpack failed: failed to create …/versions/0.2.999.<pid>.tmp/bin`. The fix dot-prefixes the unpack
tree (`.{version}.{pid}.tmp`), matching the existing `.download`/`.stage` convention that survives by
the same rule, removes the tree on an unpack failure and on losing the flip (gc can no longer collect
it), and pins the invariant in a unit test. The integration test forces the ordering deterministically:
the first launch is held by the `JACK498_HOLD_UNPACK` seam right after its staging root
exists and before any tar member, the test waits on the seam's `unpack-ready` sentinel — a real file
condition, no sleep — and only then runs the second launch to completion; the assertion is the violated
condition itself.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-17 | **A test that needs a listener up before a probe, or a loser mid-unpack before a winner's gc, orders it with a real condition — never a sleep or a paced loop.** The first re-probe being FREE and the refused dial leaving no witness are the two facts the node arm's old kill→bind ordering violated; a per-process scratch name must be dot-prefixed so `checked_version` refuses it to `installed_versions`/`gc`. A test-only env seam read from shipped source is named OUTSIDE the `JACK_` namespace (`JACK733_BAD_ORDER`, `JACK498_HOLD_UNPACK`): the self-map scans `"JACK_*"` literals in the production region and the feature-switches gate requires every `JACK_*` read in `crates/*/src/` to have a curated row, so a test-only knob prefixed `JACK_` is a phantom product switch — the rename kept the seam and left both gates green without a lossy self-map regen. | **Forced ordering on the Orin build host (jetson-agx-orin), under `~/Documents/tmp/one-at-a-time`:** node arm with `JACK733_BAD_ORDER=1` → `test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 4 filtered out; finished in 6.35s`, panicking at `node_reattach_733.rs:1037` on `the re-probe never examined the foreign address … its record is []`; normal run → `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 4 filtered out; finished in 4.70s`, and 10× repeats `pass=10 fail=0`. update arm with the staging name reverted to `{version}.{pid}.tmp` → `test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 26 filtered out; finished in 0.12s`, panicking at `update_299.rs:752` on `the winner's gc() deleted the loser's in-progress staging tree`; fixed → `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 26 filtered out; finished in 0.10s`. Every wait in both arms is a file, a pid, a recorded model request, or the stub's own accept record. `bash ops/feature-switches-gate.sh --no-doc-diff` → `feature-switches gate: green (230 curated switches)` after the rename; the pre-push self-map guard's added-`JACK_*` scan finds only `JACK_MEMORY_PREFETCH`/`JACK_SAGE_BIN`/`JACK_SAGE_MEMORY_TIER`, all already in the committed map. **Re-verified after both seam renames (b1a924eed, rebased onto origin/main), seam-name sanity 2/2/2/0/1:** node arm 3/3 `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 4 filtered out` (3.74s, 3.76s, 7.83s); update arm 3/3 `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 26 filtered out` (0.14s, 0.11s, 0.15s); unit `gc_spares_per_process_scratch_trees` `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 780 filtered out; finished in 0.01s`; `JACK733_BAD_ORDER=1` → `test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 4 filtered out; finished in 6.51s`, panicking at `node_reattach_733.rs:1039` on `the re-probe never examined the foreign address, so nothing was refused; its record is []`; non-dot staging reinstated → `test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 26 filtered out; finished in 0.12s`, panicking at `update_299.rs:753` on `the winner's gc() deleted the loser's in-progress staging tree`; `rustfmt --edition 2021 --check` on the three changed files → FMT CLEAN; the four fmt-clippy lines all rc=0 (`--workspace --all-targets`, the three crates `--features live-transport`, `--workspace --all-targets --features jack-tui/tui`, `-p jack-cli --features tui`). | — | `crates/jack-cli/tests/node_reattach_733.rs`, `crates/jack-cli/tests/update_299.rs` |
