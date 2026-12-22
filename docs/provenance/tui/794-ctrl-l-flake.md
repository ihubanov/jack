# Provenance — tui — #794 Ctrl-L repaint test flake

Observation-backed provenance for issue #794. Append-only, one row per behavior.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-22 | The flake is the process-global `FORCE_FULL_REPAINT`, not a frame-tick or debounce: `draw` takes the request with a `swap` (`crates/jack-tui/src/tui.rs:8341`) and `cargo test` runs each test as a parallel thread of ONE process, so a sibling test's frame consumes the request and the asking renderer never erases. Raised at tui.rs:15603 and asserted at tui.rs:15605 | made it deterministic rather than sampling it: on main's `tui.rs` with only the interleaving lines, the assertion fails on demand — `test result: FAILED. 0 passed; 1 failed; 598 filtered out` on the Jetson, versus 0 failures in 60 plain repetitions that had not caught it | `docs/spec/tui/interactive.md` (#72, TBD) | — |
| 2026-12-22 | A per-renderer test-only `isolated_repaints: AtomicBool` ORed into the erase decision at the take site, set by `request_full_repaint_for`, satisfies the assertion under that same forced interleaving; the flag only ever ADDS a reason to erase, and is `#[cfg(test)]` so production keeps the single global truth | the same single test, same tree, GREEN: `test result: ok. 1 passed; 0 failed; 598 filtered out` | `docs/spec/tui/interactive.md` (#72, TBD) | — |
