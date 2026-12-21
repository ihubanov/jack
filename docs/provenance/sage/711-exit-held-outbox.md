# Provenance — sage — #711 exit hangs on a held submit: spool at once when exiting

**The observation.** A session exiting while the SAGE node answers `held` sat in the held-retry
schedule before spooling: `sage-submit: held, retry 1/3` … and the process needed SIGTERM to end.
The sleeps are `HELD_RETRY_BACKOFF_SECS = [2, 4, 6]` s plus up to `HELD_RETRY_JITTER_MS = 750` ms
per submit (`crates/jack-sage/src/wire.rs`), spent on every exit-path write (the lesson write at
`crates/jack-cli/src/interactive.rs`, the `-p` session-end write, and the held driver) before the
outbox is ever touched.

**What the code did before this change.** `held_schedule()` was a constant schedule regardless of
whether the process was leaving, so an exit against a node that answers `held` slept about
12-14 s per submit before spooling the fact. Nothing told the human what had been queued.

**The fix.**

1. `HttpSageTransport` gains `exiting: Arc<AtomicBool>` (shared by every clone) with
   `pub fn begin_exit()`, and `held_schedule()` returns an **empty** `Vec` once set. An empty
   schedule sends a `Held` answer straight to the outbox at the `retries < schedule.len()` check,
   so the record is spooled for the next session without sleeping.
2. The exit paths call `begin_exit()` before their session-end writes: the `-p` tail and the held
   driver in `crates/jack-cli/src/turn.rs`, and the interactive exit in
   `crates/jack-cli/src/interactive.rs`.
3. After the exit-path writes, one line says what is waiting for the next session:
   `memory: N facts queued for the next session` (from `outbox_pending_on_exit()`, the
   `outbox_pending` count the transport already maintains). It is never printed when the count is
   zero.
4. `crates/jack-cli/src/sage.rs` gains the `begin_exit()` / `outbox_pending_on_exit()`
   passthroughs onto the live transport.

**Tests.** `crates/jack-sage/tests/outbox_retry_no_double_write.rs`:
`an_exiting_transport_spools_a_held_submit_without_the_retry_sleeps` (the RED — a held write at
exit spools at once and sits in the outbox) plus the control
`a_running_transport_still_waits_the_held_retry_schedule` (a non-exiting transport keeps its
first backoff, so the schedule was not just deleted).

**Verified on jean-agx-orin** (staging `~/Documents/tmp/711-src`, target
`~/Documents/jack-fleet-targets/target-711`, `CARGO_BUILD_JOBS=4`):
`FMT_RC=0`; `jack-sage --test outbox_retry_no_double_write` 9 passed, 0 failed (`SAGE_TEST_RC=0`);
`jack-sage --lib` 374 passed, 0 failed (`SAGE_LIB_RC=0`); `jack-cli --features tui --tests` check
clean (`CLI_CHECK_RC=0`).

No reference source tree was consulted; the only inputs are this crate's own tests and the issue
observation.
