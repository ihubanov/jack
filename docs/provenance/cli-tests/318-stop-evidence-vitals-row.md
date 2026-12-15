# Provenance — cli-tests — the `stop-evidence-armed` vitals row (#318)

#318's rule is only worth anything if the stop-evidence store is actually armed at runtime: a rule
that reads back zeroes refuses nothing and reports everything as fine. The row exists to name that
half-wired state, and it is one of the four arms that fire on a **clippy-unreachable** copy-paste —
the first `Self::StopEvidenceArmed` arm matched every later one, so three description strings and two
fix strings were dead code, and `clippy -D warnings` reds on it.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-15 | The row's own body takes `path` by value rather than `&path` into `read_to_string`, which is the same file it just built. | `cargo clippy -p jack-cli --features live-transport,tui --all-targets -- -D warnings` on the Jetson: `error: the borrowed expression implements the required traits` at `crates/jack-cli/src/vitals.rs:3749`, `needless_borrows_for_generic_args`. | — | — |
