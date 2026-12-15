# Provenance — cli-tests — the `stop-evidence-armed` vitals row (#318)

#318's rule is only worth anything if the stop-evidence store is actually armed at runtime: a rule
that reads back zeroes refuses nothing and reports everything as fine. The row exists to name that
half-wired state, and it is one of the four arms that fire on a **clippy-unreachable** copy-paste —
the first `Self::StopEvidenceArmed` arm matched every later one, so three description strings and two
fix strings were dead code, and `clippy -D warnings` reds on it.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-15 | The row's own body takes `path` by value rather than `&path` into `read_to_string`, which is the same file it just built. | `cargo clippy -p jack-cli --features live-transport,tui --all-targets -- -D warnings` on the Jetson: `error: the borrowed expression implements the required traits` at `crates/jack-cli/src/vitals.rs:3749`, `needless_borrows_for_generic_args`. | — | — |
| 2026-12-15 | The row core is gated `#[cfg(any(feature = "live-transport", test))]`, not `#[cfg(test)]`. Both halves are load-bearing: `check_stop_evidence` exists only with `live-transport`, so a plain bin build without it reaches the fn from nothing and `-D warnings` calls it dead code, while a bare `#[cfg(test)]` would remove it from the shipped binary the gated caller needs. | The public `pr-gate` clippy job on #326 red at `crates/jack-cli/src/vitals.rs:3741`: `fn stop_evidence_row_at` is never used — the bin built without test targets, which is the shape `--all-targets` alone does not reproduce. | — | — |
