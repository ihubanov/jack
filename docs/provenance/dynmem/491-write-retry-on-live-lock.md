# #491 — a contended write waits out a live lock holder instead of failing on a 5 s budget

| Date | Change | Evidence | Spec | Files |
|---|---|---|---|---|
| 2026-12-17 | **A write that meets another process holding the SQLite write lock longer than `busy_timeout` now retries with backoff until the holder releases.** `connect()` sets a 5 s `busy_timeout`, so a rebuild, a reindex or a migration that holds the write lock past 5 s made every other session's write fail `SQLITE_BUSY` / `database is locked` — turning a budget into a stopped job. A new `with_write_retry` loop wraps the row-write paths (`insert`, `delete`, `replace`, `set_vector`, `ensure_indexed`) **and the schema writes in `prepare()`** (`execute_batch(SCHEMA)`, the `user_version` pragma update) — so `open()` waits out a holder instead of answering `Open::FellBack` — plus the two remaining write doors `prune_stale_vec_tables()` and `create_vec_table()`. **Only `SQLITE_BUSY` (`DatabaseBusy`) is retried**; `SQLITE_LOCKED` (`DatabaseLocked`, code 6) is the same-connection / shared-cache table lock — the busy handler is not invoked for it and another process exiting does not clear it, so it is returned at once (security review on #503). On a busy answer it sleeps an exponentially-ramped 25 ms→250 ms and tries again. The wait is bounded by the holder being alive and nothing else: SQLite's write lock is an OS advisory lock the kernel drops the instant the holder exits, so an observed lock is always one a live process holds — there is deliberately **no** max-attempts or max-elapsed ceiling that returns an error (a budget never stops the job), only the loop while the holder lives. So a long wait is not silent: every 30 s (`WRITE_WAIT_LOG_INTERVAL`) `with_write_retry` emits `[store] waiting on the dynmem write lock (Ns, holder=unknown)` to the dynmem debug sink via `crate::debug::emit` (`emit` adds the trailing `seq=<n>`). The holder pid is unknown and not invented — SQLite does not expose the write-lock holder's pid and jack-dynmem keeps no holder record. A non-contention error is returned at once, and `std::io::Error` stays the public error type (the `rusqlite::Error` is carried as the `io::Error` source so the retry can classify it without parsing a message). `reindex_from_jsonl` is left as an ordinary busy wait: it is operator-invoked, not on a session's path. | Reproduced on unmodified main (HEAD `9b117000f`): a raw connection holding `BEGIN IMMEDIATE` for 6 s made `Database::insert` on a second connection fail at 5.007 s with `database is locked`; separately (verifier finding) a foreign holder of 7 s made `open()` return `Open::FellBack("…is unusable (database is locked)…")` after 5.0076 s. With the retry in place both tests pass: `sqlite::tests::a_write_survives_a_lock_held_past_the_busy_timeout` and `sqlite::tests::open_survives_a_lock_held_past_the_busy_timeout`, the writes landing after the holder committed at ~6 s. The two security-review fixes are pinned by `sqlite::tests::a_locked_error_is_returned_at_once_and_never_retried` (closure called once, so the code-6 `DatabaseLocked` error is not retried), `sqlite::tests::a_busy_error_is_retried_until_the_write_lands` (closure called >1, then `Ok`), `sqlite::tests::a_long_wait_emits_a_debug_line_once_per_interval` (a millisecond interval through the private helper writes the `[store] waiting on the dynmem write lock (…s, holder=unknown)` line to a sink file) and `sqlite::tests::the_wait_line_shape_and_interval_are_pinned` (interval is 30 s, line shape exact). Full `jack-dynmem` lib suite, `cargo fmt --check` and `clippy -p jack-dynmem --all-targets -- -D warnings` green on the Jetson. | — (defect fix) | `crates/jack-dynmem/src/sqlite.rs` |

## What the caller does with the error

The store's write error was not surfaced to the model, but it was not harmless either:

- `crates/jack-core/src/dynmem.rs:1134` — `record` calls `let _ = add_chunk(&mut store, chunk);`,
  so the row is **dropped silently** on failure: the write is lost, and nothing tells the operator or
  the model that the turn's chunk never landed.
- `crates/jack-dynmem/src/vector.rs:1624` — the dual-write path logs a failed index copy as
  `[store] dual_write_failed id=… err=…` over the debug sink, but only for the best-effort index copy;
  the JSONL copy is already durable there. On the sqlite-only path (`reads_from_index`) the `?` on
  `db.insert_chunk` propagates the failure up to `record`, which is where it is dropped.

So contention cost a memory row with no feedback. The retry removes the window, and a wait that
outlives 30 s is reported on the debug sink so a wedged holder is visible rather than silent.

## Security review on #503 — what was tightened

1. **Retry `SQLITE_BUSY` only, never `SQLITE_LOCKED`.** `is_busy` originally matched both
   `DatabaseBusy` and `DatabaseLocked`. `SQLITE_LOCKED` (code 6) is the same-connection /
   shared-cache table lock: SQLite does not invoke the busy handler for it and another process
   exiting does not release it, so the "the kernel drops the lock when the holder exits" argument
   does not apply — it could spin with nothing to wait out. `is_busy` now matches only
   `rusqlite::ErrorCode::DatabaseBusy`, and `DatabaseLocked` is returned at once. Observed on the
   shipped `is_busy` and pinned by `sqlite::tests::a_locked_error_is_returned_at_once_and_never_retried`
   (a `DatabaseLocked` error, code 6, yields exactly one closure invocation) and
   `sqlite::tests::a_busy_error_is_retried_until_the_write_lands` (`DatabaseBusy` is retried and
   then lands).
2. **No ceiling that fails the write; a 30 s waiting diagnostic instead.** Per the operator rule
   that a budget never stops the job, `with_write_retry` keeps no max-attempts or max-elapsed cap
   and returns no error while the holder is alive. Instead, every 30 s (`WRITE_WAIT_LOG_INTERVAL`)
   it emits `[store] waiting on the dynmem write lock (Ns, holder=unknown)` through
   `crate::debug::emit` (the single stamping point, which adds the trailing `seq=<n>`). The holder
   pid is not invented: SQLite exposes no write-lock holder pid and jack-dynmem keeps no holder
   record. Pinned by `sqlite::tests::a_long_wait_emits_a_debug_line_once_per_interval` (a
   millisecond interval through the private `with_write_retry_every` helper writes the line to a
   sink file) and `sqlite::tests::the_wait_line_shape_and_interval_are_pinned` (interval 30 s,
   exact line shape). The public wrapper stays at 30 s.

## Log-grep findings

Grep of `~/.jack/debug` (180 runtime debug logs) for `SQLITE_BUSY` / `database is locked`: the only
matches were echoes of this investigation's own `Bash` commands into the log — zero genuine runtime
occurrences. The failure mode is therefore a latent one: it has not bitten the operator's logs yet,
but the reproduction proves it is one lock-longer-than-5 s away.

## Why the retry is not just a bigger timeout

Raising `busy_timeout` moves the cliff but keeps it: a long rebuild will still overrun any fixed
number. Retrying until the holder lets go has no cliff while the holder is alive, and is provably
safe to wait on because the lock dies with the process. The 5 s `busy_timeout` is left in place: it
short-circuits an individual attempt, and the retry layer covers what it cannot (a holder that holds
past that first 5 s).
