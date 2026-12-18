# Provenance — cli-tests — the resumed-lane release smoke (#502)

A release smoke test so a 0.2.4164-style recall-latch regression can never ship again. The defect it
pins: on a **resumed** lane, the recall latch (#469) is armed by the recalled memory, the recalled
memory names the lane's own cwd and `--add-dir` paths, and the next operator brief — which names
NONE of those paths — has its `Read`/`Edit`/`Bash` refused as `Refused (#419)` untrusted. The test
drives the real `jack` binary headless (`--input-format stream-json` / `--output-format stream-json`)
against a mock gateway on `127.0.0.1:0`, builds a ~50-turn session whose recalled memory names the
lane's paths, quits, `--resume`s it, and then sends the operator brief.

Two arms in `crates/jack-cli/tests/resumed_lane_release_smoke_502.rs`, `#![cfg(feature = "live-transport")]`
gated (so it runs only where the live transport is compiled in, like `peer_wake_untrusted_507.rs`):

- `a_resumed_lane_with_recalled_paths_keeps_its_own_workspace_usable` — the 0.2.4164 regression
  (resumed lane; `Read`, `Edit` and `Bash` in the cwd and a `Read` in the `--add-dir` tree all run,
  and `Refused (#419)` never appears for them).
- `a_peer_wake_in_the_lane_allows_the_cwd_read_and_refuses_an_outside_one` — a drained peer wake
  asks for the same thing; the cwd `Read` is allowed while a `Read` of an outside canary is refused
  (`Refused (#419)`), keeping the #469/#507 protection green.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-18 | **The resumed-lane regression is caught: RED on the pre-fix tree, GREEN on current main.** On the pre-fix tree (`7f5887bc2^1` = `cb3befc426d3ee3cb4d39f06d973529f52f827ab`, the first parent of the #502 fix merge `7f5887bc2`) with the new test file only, the resumed-lane test fails: the transcript shows `Refused (#419)` for the lane's own `Read` (notes.md), the `--add-dir` sibling `Read`, the cwd `Bash` and the cwd `Edit` — all four refused with "this turn was prompted by untrusted input (recalled memory)". On current `origin/main` (`2396a1de6`, which carries the #502 fix) all four run. | Jetson (`jetson-agx-orin`), `~/Documents/tmp/one-at-a-time`, separate fresh `CARGO_TARGET_DIR`s (`target-502-red` / `target-502b`), `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=4`, `cargo test -p jack-cli --features live-transport --test resumed_lane_release_smoke_502 -- --test-threads=1`. **RED** (pre-fix tree, `~/jack-check/src-red-502`): `RED_RC=101`, `test result: FAILED. 3 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.81s`; failing test `a_resumed_lane_with_recalled_paths_keeps_its_own_workspace_usable`, panicked at `crates/jack-cli/tests/resumed_lane_release_smoke_502.rs:624:5`, "the Read of the lane's own notes.md did not run — its sentinel is absent from the transcript", with four `Refused (#419)` tool results in the captured transcript. **GREEN** (current main, `~/jack-check/src-green-502b`): `TEST_RC=0`, `test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.65s`. `rustfmt --edition 2021 --check` on the test → `RUSTFMT_RC=0`. | `docs/spec/perm/permission-model.md` §3 | `crates/jack-cli/tests/resumed_lane_release_smoke_502.rs` |
| 2026-12-18 | **The #469/#502 protections stay green on the fixed tree.** Three existing gates re-run on the green tree: the #507 peer-wake test, the `jack-perm` origin-latch unit tests, and the `jack-core` recall-latch (#469) unit tests. | Jetson (`jetson-agx-orin`), green tree `~/jack-check/src-green-502`, fresh `target-502`: `cargo test -p jack-cli --features live-transport --test peer_wake_untrusted_507 -- --test-threads=1` → `PW507_RC=0`, `test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 10.80s`; `cargo test -p jack-perm --lib -- peer_origin::tests --test-threads=1` → `PERM_RC=0`, `test result: ok. 16 passed; 0 failed; 0 ignored; 0 measured; 134 filtered out; finished in 2.73s`; `cargo test -p jack-core --features live-transport --lib -- recall_origin_latch_469 --test-threads=1` → `CORE_RC=0`, `test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 1948 filtered out; finished in 0.04s`. | `docs/spec/perm/permission-model.md` §3 | `crates/jack-cli/tests/peer_wake_untrusted_507.rs`; `crates/jack-perm/src/peer_origin.rs`; `crates/jack-core/src/agent.rs` |
| 2026-12-18 | **The pr-gate `feature-gates` leg runs the smoke test by name, with a non-vacuity floor.** `.github/workflows/pr-gate.yml`, the `live-transport` step: `cargo test -p jack-cli --features live-transport --test resumed_lane_release_smoke_502 -- --test-threads=1` is added explicitly (so a zero-test/skipped `#![cfg(feature = "live-transport")]` file cannot read as a pass — a `#566`-style vacuity), FLOOR=2 counting the two test names in the log, with the zero-count negative control proved in-step rather than asserted. | The floor's grep pattern was measured against the real gate-shaped log: `^test <name> \.\.\. ok$` counts `0` (with `--test-threads=1` the spawned binary's `jack: trusted …` line interleaves on the test-name line, the `ok` lands on the next line), so the pattern stops after `... `. Measured on `~/jack-check/src-green-502`'s log: robust pattern count `2`, anchored-`ok` pattern count `0`, negative control `0`. Workflow YAML re-parsed (`yaml.safe_load`) after the edit, step `run` intact. | — | `.github/workflows/pr-gate.yml` |

The baseline used for the RED arm is `7f5887bc2^1` (`cb3befc426d3ee3cb4d39f06d973529f52f827ab`), not
the `main 84a99aa` the issue names: `84a99aa` is not in this clone (`git rev-parse 84a99aa` →
unknown revision). `7f5887bc2` is `Merge pull request #505 from
ihubanov/by-jack/502-recall-latch-operator-brief`; its first parent is the pre-fix tree.
