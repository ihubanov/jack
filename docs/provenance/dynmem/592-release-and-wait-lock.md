# Provenance — dynmem / the release_and_wait helper waited on the marker, not the lock (#592)

**Observed in this tree and on the Jetson, not ported.** The finding was read off
`crates/jack-dynmem/src/vector.rs` and `migration.rs` on this branch; the flake was reasoned from
the source and confirmed by the CI panic text the supervisor relayed (`vector.rs:4871:51`, `the test
takes the rebuild lock`). **No reference source was read. Compiled and tested only on
`jetson-agx-orin` — this host never compiles.**

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-18 | **A flaky CI test was a lock-lifetime race, not a test-logic race.** `run_migration` takes the migrator `flock` at `vector.rs:892` (`let Some(_lock) = migration::try_lock(&dir)`), writes the terminal, verified marker at `vector.rs:1000` (`crate::migration::write(&dir, &done).ok()`), and drops `_lock` only when it returns at `vector.rs:1014` — so the marker is visible BEFORE the lock is released. The test helper `release_and_wait` (`vector.rs:3855`) polled only `migration::read(dir).is_some_and(|s| !s.is_running())` and returned the moment it saw the terminal marker; `a_drifted_open_that_loses_the_rebuild_lock_leaves_the_marker_alone` (`vector.rs:4856`) then took the same lock immediately at `vector.rs:4871`, which can return `None` while the seed migrator is preempted between the rename and the drop | reading `crates/jack-dynmem/src/vector.rs` `run_migration`/`run_rebuild`/`release_and_wait` and `crates/jack-dynmem/src/migration.rs` `Lock::try_acquire` (`flock(LOCK_EX\|LOCK_NB)` on a fresh fd, 214-232) at HEAD `9751a220b`; the supervisor relayed the CI panic `vector.rs:4871:51, 'the test takes the rebuild lock'` | — | `crates/jack-dynmem/src/vector.rs` |
| 2026-12-18 | **200× serial loop did NOT reproduce it.** The test was run 200 times alone (`--exact --test-threads=1`, one process per iteration) on the Jetson at HEAD `9751a220b`: `passes=200 fails=0`. A lone process never lands in the microsecond-scale window; the CI failure happened once in a 530-test parallel run on a loaded runner | log `t592r-1159422.1797665992.log` (Jetson, `~/Documents/tmp/one-at-a-time`, `CARGO_TARGET_DIR` `target-592`) — `prior passes=180 fails=0` then `RESUME RESULT: total passes=200 fails=0 of 200` | — | `crates/jack-dynmem/src/vector.rs` |
| 2026-12-18 | **Fix: wait for the lock release too.** `release_and_wait` now returns only when a terminal marker is on disk AND `migration::try_lock(dir).is_some()` (the probe acquires and immediately drops). The production ordering (terminal marker written inside the critical section) is correct and unchanged — the fix is in the test helper | the diff in `crates/jack-dynmem/src/vector.rs`; GREEN on the Jetson | — | `crates/jack-dynmem/src/vector.rs` |
| 2026-12-18 | **Deterministic RED test pins it.** `release_and_wait_waits_for_the_rebuild_lock_not_only_the_marker` (`vector.rs`, tests module) spawns a holder thread that takes the rebuild lock, signals readiness, keeps the lock ~100 ms, then drops it; the main thread writes a terminal marker and calls `release_and_wait`, then asserts `try_lock(&d).is_some()`. The holder takes the lock inside its own thread because `Lock` is only `Send` on Unix | RED on the old helper, GREEN with the fix, from the Jetson run recorded in the PR | — | `crates/jack-dynmem/src/vector.rs` |

**Observed vs unobserved (#592).** *Observed*: the marker-before-lock-release ordering and the
`release_and_wait` poll condition (read at `vector.rs:892/1000/1014/3855`); the 200× serial loop
with 0 failures; the CI panic line the supervisor relayed. *Unobserved*: the failing CI log read
directly (the #419 gate refused `gh run list` against the repo named by recalled memory); a
reproduction under parallel load in this turn; `cargo clippy` and the full `jack-dynmem --lib`
suite in this turn.

**Clean-room note.** No reference source was consulted: every claim is traced to this tree
(`crates/jack-dynmem/src/vector.rs`, `migration.rs`) and the Jetson test output.
