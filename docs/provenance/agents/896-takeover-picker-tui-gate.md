# Provenance — agents — #896 the takeover session picker deletes in place

**Provenance class: `observed` — Jack's own tree, no reference behaviour claimed.** The picker is
Jack-internal: it lists ANOTHER install's tree, where no `jack-user` process of ours holds a
transcript, so it removes by PATH rather than through the store's own `delete`.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-10 | **`takeover::session::delete_files` must carry `#[cfg(feature = "tui")]` — a default-feature build otherwise rejects it as dead code.** The function exists FOR the picker and has exactly one caller, `takeover::session_pick`'s interactive arm (`crates/jack-cli/src/takeover/mod.rs`, the `run_with` closure that resolves the row to its path and calls `session::delete_files`). That arm sits under `#[cfg(feature = "tui")]`, so in a build WITHOUT the feature the definition is compiled and the call is not — and `clippy -D warnings` reds the default lane on `function delete_files is never used`. The gate, not an inline, is the fix: keeping it a free function keeps the transcript-plus-sidecars removal rule separately testable, where folding it into the arm would lose that. | `cargo clippy -p jack-cli --all-targets -- -D warnings`: red at `crates/jack-cli/src/takeover/session.rs:124:8: error: function `delete_files` is never used` with the gate absent, and the same lane green with it. Caller under `#[cfg(feature = "tui")]` at `mod.rs:1041`; the only call site, `mod.rs:1075`. | `docs/spec/cli-surface.md` (§3, `takeover session`) | n/a — the lane is the proof: a default-feature `clippy -D warnings` is the failing build |

**Non-coverage:** the feature pair is not covered by a test that BUILDS both lanes — only the gate
itself is observed. A future caller outside the feature gate would make the gate unnecessary, and
nothing fails when it becomes so.
