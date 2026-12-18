# Provenance — dynmem / a drift rebuild wipes index-only rows (#534)

**Observed in this tree and on the Jetson, not ported.** The finding was read off
`crates/jack-dynmem/src/vector.rs` and `sqlite.rs` on this branch; the behaviour was reproduced
and then fixed in the same files. **No reference source was read. Compiled and tested only on
`jetson-agx-orin` — this host never compiles.**

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-18 | **Under a verified marker, `add_chunk` writes ONLY into the index, so the flat store is frozen at what the parity gate saw.** `reads_from_index` selects the index-only arm, which appends no `chunks.jsonl` line; a chunk written since the switch therefore exists in `index.sqlite` alone. `run_rebuild` called `sqlite::reindex_from_jsonl`, whose `DELETE FROM chunks` (`sqlite.rs`) followed by an import of `chunks.jsonl` alone deletes such a row with no copy anywhere — the memory is gone with no error and no backup | reading `crates/jack-dynmem/src/vector.rs` `add_chunk` and `run_rebuild`, and `crates/jack-dynmem/src/sqlite.rs` `reindex_from_jsonl` on this branch | — | `crates/jack-dynmem/src/vector.rs`, `crates/jack-dynmem/src/sqlite.rs` |
| 2026-12-18 | **Fix: merge index-only rows back into the flat store BEFORE the wipe, and back the index up first.** `run_rebuild` (`vector.rs:1055`) now calls `rescue_index_only_rows` (`vector.rs:1033`) before `reindex_from_jsonl`. The rescue asks `sqlite::index_only_rows` (`sqlite.rs:445`) for the index rows whose id is absent from `migration::jsonl_ids`, serializes each with `sqlite::row_to_json` (`sqlite.rs:1739`, the inverse of `row_from_json`, lifting `session_id` back into `meta.sessionId`), and appends the lines in one `write_all` + `sync_all` under the store's append discipline. A store with no index file answers `Ok(0)`; an index that will not open is an `Err`, and the rebuild is then REFUSED with a `DRIFT_REASON_PREFIX` reason rather than wiping over rows it could not read. `sqlite::backup_index` (`sqlite.rs:474`) then copies the index aside with `VACUUM INTO` — not a file copy, because the live `-wal` holds pages a bare copy of the main file misses — to `index.sqlite.drift-<unix>-<pid>` | the diff in `crates/jack-dynmem/src/vector.rs` and `crates/jack-dynmem/src/sqlite.rs`; `cargo +1.86.0 test` GREEN on the Jetson | — | `crates/jack-dynmem/src/vector.rs`, `crates/jack-dynmem/src/sqlite.rs` |
| 2026-12-18 | **RED test pins the loss.** `a_drift_rebuild_keeps_an_index_only_row` (`vector.rs:4473`) seeds a verified two-row index, writes a third chunk `c` through the verified arm so it is index-only, appends a jsonl-only row `d` to force the drift, opens the store with the sqlite backend, and asserts all four rows survive with their text and that a backup file exists. **RED on HEAD's production code with only the test inserted:** `test result: FAILED. 0 passed; 2 failed; 0 ignored; 0 measured; 510 filtered out; finished in 0.36s`, panicking at `vector.rs:4410` — `left: 3, right: 4` — on `#534: the index-only row must survive the rebuild (jsonl-only \`d\` joined it)`. **GREEN with the fix:** `test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 510 filtered out; finished in 0.47s` (`RC=0`) | RED tree `~/jack-check/src-534-red`, GREEN tree `~/jack-check/src-534` on `jetson-agx-orin`, under `~/Documents/tmp/one-at-a-time` with `CARGO_TARGET_DIR` `target-534red` / `target-428drift`; the two test names passed to `cargo +1.86.0 test -p jack-dynmem --lib --` | — | `crates/jack-dynmem/src/vector.rs` |

**Observed vs unobserved (#534).** *Observed*: the index-only write arm; the wipe path in
`reindex_from_jsonl`; the rescue, backup and refusal paths (diff above); the RED failure at
`vector.rs:4410` with its counts (3 vs 4), and the GREEN pass; that `VACUUM INTO`, `row_to_json`
and `index_only_rows` compile and run on the Jetson. *Unobserved*: any run against the operator's
own `~/.jack/dynmem` — this work is proven only against temp-dir fixtures; `cargo clippy` and
`cargo fmt --check` on the touched files were NOT run in this turn; and the full `jack-dynmem
--lib` suite was not re-run (only the two touched tests were).

**Clean-room note.** No reference source was consulted: every claim is traced to this tree
(`crates/jack-dynmem/src/vector.rs`, `sqlite.rs`) and to the Jetson test output.
