# Provenance — dynmem — `migrated_by` records the build stamp, not the manifest literal (#268)

**Jack's own design, established by reading Jack's own tree and by unit tests.** Nothing is ported
or observed from the reference CLI.

## The defect

`current_version()` was `env!("CARGO_PKG_VERSION")` and the workspace pins `version = "0.2.0"` for
every build, so a marker always recorded `0.2.0`. `should_remove_jsonl` requires
`migrated_by != current_version()` — both sides were always `0.2.0`, so **no later build could ever
retire `chunks.jsonl`**. #252's requirement 4 broke in the opposite direction to the one feared: the
365 MB flat store, and the dual-write into it that keeps it current, stayed forever.

The unit test hid it by hand-setting `"0.0.0-other"`, a value no real build ever writes.

## The change

The recorded identity is now the same one `jack --version` prints: `build.rs` derives
`MAJOR.MINOR.PATCH` from `git describe --tags --match 'v*.*.0' --long` (then the `VERSION` file,
then a `JACK_BUILD_VERSION` already in the environment) and bakes it in, exactly as
`crates/jack-tui/build.rs` does for #700. The parser is `include!`d from
`crates/jack-tui/src/version_from_tag.rs` rather than copied, so three carriers now share one
implementation.

## The two rules the plain inequality needed

Spelled out because "different build" is literally true but useless on its own:

* a marker from the **unstamped** era (`0.2.0`) is older than ANY stamped build — it retires as soon
  as a stamped binary starts. Without this, everyone migrating today would still never retire, which
  is the reported bug;
* an **unstamped** build retires nothing, including its own era's markers, because it cannot tell
  its markers from a later build's — both read `0.2.0`. That keeps "the migrating version never
  deletes" true for a plain checkout's `cargo build`, which cannot refuse to build but must not eat
  a live store's rollback window.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-14 | **`migrated_by` records the build stamp's version, falling back to the manifest literal only when the build could not derive one.** `current_version` reads the `JACK_BUILD_VERSION` `build.rs` bakes in, behind the same `is_derived` gate the forwarding applies, so a malformed value cannot reach a marker dressed as a build. New `crates/jack-dynmem/build.rs` derives the version from `git describe`/`VERSION`/env with `rerun-if-changed` on the tag refs (a tag fetched later changes the version without changing a tracked file) and forwards nothing rather than a stale `0.2.0`, saying so in a `cargo:warning` | `migration.rs` `current_version`; `crates/jack-dynmem/build.rs` | `#268`; `#700`, `#687`, `#138` (the stamp and its fallback chain) | `crates/jack-dynmem/src/migration.rs`, `crates/jack-dynmem/build.rs` |
| 2026-12-14 | **The unstamped fallback is the manifest literal, NOT the `LEGACY_MIGRATED_BY` constant.** The two are the same string today, so returning the constant would look identical — and would quietly freeze every unstamped build at `0.2.0` forever, so that after the workspace next bumps, a plain `cargo build` writes `0.2.0` again and never retires. Returning `env!("CARGO_PKG_VERSION")` keeps the marker moving with the manifest, while the constant stays purely the thing that recognises markers already on disk | `migration.rs` `current_version` fallback arm, commented with the reason; the `LEGACY_MIGRATED_BY == env!("CARGO_PKG_VERSION")` assertion in `the_recorded_version_is_the_build_stamp_and_is_well_formed` | `#268` | `crates/jack-dynmem/src/migration.rs` |
| 2026-12-14 | **Retirement compares through `may_retire`: the unstamped `0.2.0` marker is older than any stamped build, and an unstamped build retires nothing.** Written as one predicate so `should_remove_jsonl` stays a single expression and the two exceptions live in one readable place. Both-sides-unstamped holds, a build always holds its own marker | `migration.rs` `may_retire`, called from `should_remove_jsonl`; test `a_legacy_marker_retires_only_under_a_stamped_build` states the rule both ways so it pins the same thing whatever kind of build runs the suite | `#268` req "existing `0.2.0` markers count as older than any stamped build" | `crates/jack-dynmem/src/migration.rs` |
| 2026-12-14 | **The hand-set `"0.0.0-other"` fixture is gone; the test compares against the real version source.** `deletion_needs_a_verified_marker_from_another_version` now stamps its own marker with `current_version()` and builds the "later build" as `format!("{}.0", current_version())`, asserting it differs — so a test that compared a build with itself, which is precisely how the old fixture passed while the behaviour was broken, fails rather than passes. A second test pins that `State::running` records `current_version()` and that the value is version-shaped (`is_derived`), with `LEGACY_MIGRATED_BY == env!("CARGO_PKG_VERSION")` asserted so the fallback cannot drift from the value it is recognising | `migration.rs` tests `deletion_needs_a_verified_marker_from_another_version`, `the_recorded_version_is_the_build_stamp_and_is_well_formed` | `#268` | `crates/jack-dynmem/src/migration.rs` |
