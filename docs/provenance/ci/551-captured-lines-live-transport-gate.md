# Provenance — ci — #551 a dead test helper is gated with its only caller

**Provenance class: `own design` (no reference source).** The finding is about this tree's own
feature gating: `deferred::tests::captured_lines` (`crates/jack-cli/src/deferred.rs`) is called
only from `adopt_probe`'s tests, and `mod adopt_probe` is gated `#[cfg(feature = "live-transport")]`
(`crates/jack-cli/src/main.rs:233`). CI's first clippy line is
`cargo clippy --workspace --all-targets -- -D warnings` — default features — so on PR #551 the bin
test target compiled the helper without its caller and `-D warnings` rejected it as dead code.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-18 | **A test helper gated differently from its only caller is dead code under CI's default-features clippy line.** `captured_lines` (`crates/jack-cli/src/deferred.rs:638`) lived in `deferred::tests` (always `cfg(test)`), but its only callers are `adopt_probe`'s tests (`crates/jack-cli/src/adopt_probe.rs:114,118`), and `mod adopt_probe` is `#[cfg(feature = "live-transport")]` (`crates/jack-cli/src/main.rs:233`). `cargo clippy --workspace --all-targets -- -D warnings` (pr-gate.yml `clippy, default features`) compiles the bin test target without `live-transport`, so the helper compiled and nothing called it: `error: function \`captured_lines\` is never used`, exit 101. **Fix:** gave the helper the same gate as its caller — `#[cfg(feature = "live-transport")]` above `pub(crate) fn captured_lines` — rather than moving the call or adding an allow. | Jetson (`jetson-agx-orin`), tree `~/jack-check/src-471clippy`, target `~/Documents/jack-fleet-targets/target-471clippy`, driver `~/.local/state/jack-fleet/471-clippy.sh`, log `~/.local/state/jack-fleet/471-clippy-run.log`. **Negative control** (gate removed from the copied tree, same CI line): `A_CLIPPY_EXIT=101`, `134:error: function \`captured_lines\` is never used` at `137:639`. **Fixed tree** (same CI line): `B_CLIPPY_EXIT=0`, `Finished \`dev\` profile [unoptimized] target(s) in 27.32s`. `rustfmt --edition 2021 --check crates/jack-cli/src/deferred.rs` → `RUSTFMT_CHECK_RC=0`. Script verdict `negative_control_shows_dead_code=OK (A exit 101)`, `fixed_tree_clippy_clean=OK (B exit 0)`, `FINAL rc=0`. **Not established:** only clippy line 1 was run here; the feature-gated lines (live-transport, tui) were not re-run on this tree, and public CI on the branch has not reported. | `docs/spec` — the PR gate's clippy job (`.github/workflows/pr-gate.yml`, `clippy, default features`) | — (in-tree gate; no reference fixture is owed) |

**Stated as a limit.** This is a gate fix, not a product change: no behaviour of the `jack` binary
changed. The observation that matters is that clippy line 1 does not compile feature-gated code, so
a helper whose caller sits behind a feature must carry the same feature gate or read as dead code.

**Observed vs unobserved.** *Observed*: the merge tree shipped to the Jetson with the gate present
(tree discriminator `OK: gate present`); `A_CLIPPY_EXIT=101` naming `captured_lines` on the ungated
tree; `B_CLIPPY_EXIT=0` on the gated tree; `RUSTFMT_CHECK_RC=0`; the fragment and diff in the
working tree. *Unobserved*: the live-transport and tui clippy lines on this tree; the test suite;
and public CI on the branch.

**Clean-room note.** No reference source was consulted: every claim is traced to this tree
(`crates/jack-cli/src/deferred.rs`, `crates/jack-cli/src/adopt_probe.rs`,
`crates/jack-cli/src/main.rs`, `.github/workflows/pr-gate.yml`) and the Jetson run above.
