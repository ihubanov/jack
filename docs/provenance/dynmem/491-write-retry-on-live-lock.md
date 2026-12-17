# #491 — a contended write waits out a live lock holder instead of failing on a 5 s budget

| Date | Change | Evidence | Spec | Files |
|---|---|---|---|---|
| 2026-12-17 | **A write that meets another process holding the SQLite write lock longer than `busy_timeout` now retries with backoff until the holder releases.** `connect()` sets a 5 s `busy_timeout`, so a rebuild, a reindex or a migration that holds the write lock past 5 s made every other session's write fail `SQLITE_BUSY` / `database is locked` — turning a budget into a stopped job. A new `with_write_retry` loop wraps the row-write paths (`insert`, `delete`, `replace`, `set_vector`, `ensure_indexed`) **and the schema writes in `prepare()`** (`execute_batch(SCHEMA)`, the `user_version` pragma update) — so `open()` waits out a holder instead of answering `Open::FellBack` — plus the two remaining write doors `prune_stale_vec_tables()` and `create_vec_table()`. On a `DatabaseBusy`/`DatabaseLocked` answer only, it sleeps an exponentially-ramped 25 ms→250 ms and tries again. The wait is bounded by the holder being alive and nothing else: SQLite's write lock is an OS advisory lock the kernel drops the instant the holder exits, so an observed lock is always one a live process holds — there is deliberately no fixed total budget. A non-contention error is still returned at once, and `std::io::Error` stays the public error type (the `rusqlite::Error` is carried as the `io::Error` source so the retry can classify it without parsing a message). `reindex_from_jsonl` is left as an ordinary busy wait: it is operator-invoked, not on a session's path. | Reproduced on unmodified main (HEAD `9b117000f`): a raw connection holding `BEGIN IMMEDIATE` for 6 s made `Database::insert` on a second connection fail at 5.007 s with `database is locked`; separately (verifier finding) a foreign holder of 7 s made `open()` return `Open::FellBack("…is unusable (database is locked)…")` after 5.0076 s. With the retry in place both tests pass: `sqlite::tests::a_write_survives_a_lock_held_past_the_busy_timeout` and `sqlite::tests::open_survives_a_lock_held_past_the_busy_timeout`, the writes landing after the holder committed at ~6 s. Full `jack-dynmem` lib suite, `cargo fmt --check` and `clippy -p jack-dynmem --all-targets -- -D warnings` green on the Jetson. | — (defect fix) | `crates/jack-dynmem/src/sqlite.rs` |

## What the caller does with the error

The store's write error was not surfaced to the model, but it was not harmless either:

- `crates/jack-core/src/dynmem.rs:1134` — `record` calls `let _ = add_chunk(&mut store, chunk);`,
  so the row is **dropped silently** on failure: the write is lost, and nothing tells the operator or
  the model that the turn's chunk never landed.
- `crates/jack-dynmem/src/vector.rs:1624` — the dual-write path logs a failed index copy as
  `[store] dual_write_failed id=… err=…` over the debug sink, but only for the best-effort index copy;
  the JSONL copy is already durable there. On the sqlite-only path (`reads_from_index`) the `?` on
  `db.insert_chunk` propagates the failure up to `record`, which is where it is dropped.

So contention cost a memory row with no feedback. The retry removes the window rather than reporting
it, which is what the issue asks for.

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
