# Provenance — the read-only SQLite rollout check (#314)

**A checker that changes what it measures cannot be run to find out what state a store is in.**
That is the whole constraint, and it is what shapes the observation below rather than any property of
a source tree: `jack dynmem migrate --status` is the one command an operator runs on a live store
before switching reads to SQLite, so it must leave the store exactly as it found it.

Observed on this machine, 2026-12-15, against test fixtures under the system temp dir (the live
`~/.jack/dynmem` was not touched by hand).

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-15 | **A status check must not create an index.** Opening the index the ordinary way runs `prepare`, which creates the parent directory, applies the schema and writes `user_version`. A status check over a store with no index would therefore manufacture one and then report it present — the store would never again read "nothing has migrated yet". `sqlite::open_read_only` gates on `path.is_file()` and hands back the path handle without calling `prepare`; the index is then only ever opened with `connect(.., false)`, which is already `SQLITE_OPEN_READ_ONLY`. Asserted by `!index_path(&d).exists()` after a status call on an unindexed store. | `the_status_check_names_each_way_a_store_is_unready` | — | `crates/jack-dynmem/src/vector.rs` |
| 2026-12-15 | **After a verified rollout the flat store is not at `chunks.jsonl`.** The verified path *renames* it to `chunks.jsonl.bak` and removes the `.bak` only on a later start, so comparing the id set against the live name alone reports "no store" for exactly the healthy post-rollout state the command exists to confirm. The check prefers `chunks.jsonl` when present and falls back to `JSONL_BAK`. | `the_status_check_reads_the_retired_flat_store` — migrates, renames to `.bak`, then asserts `store_rows == Some(2)` and health | — | same |
| 2026-12-15 | **The id comparison must use the effective store, not the line count.** `migration::jsonl_ids` already applies last-write-wins over ids, which is the loader's own rule, so the check inherits the #271 fix rather than re-deriving it: a store with rewritten chunks compares as its id set and not its line count. | Reused `jsonl_ids`; covered by the parity tests that established it | — | same |
| 2026-12-15 | **Each way of being unready is reported on its own side, never folded into one verdict.** A row the index invented lands in `extra_in_index`; one it lost lands in `missing_from_index`; either clears `is_healthy()`. Both directions are asserted separately after one `insert_chunk` and one `delete`, because a single "not ready" string would not tell an operator which repair applies (`reindex` for a lost row, nothing for a ghost). | same test | — | same |
| 2026-12-15 | **Parity is probed on real queries taken from the store itself**, newest first by the index's `created_at`, `PARITY_K` deep on both sides — the same real texts a session would recall, so a disagreement is a disagreement rather than a nomination-strategy difference. A store too small to fill `k` from five samples yields one probe per row. | same test asserts `probes.len() == 3` on a 3-row store and that all agree | — | same |

**Observed vs unobserved (#314).** *Observed*: creation-freedom, the `.bak` fallback, effective-id
comparison, per-direction reporting, and probe agreement on identical stores. *Unobserved*: the
probes' behaviour against a store mid-import on a real 365 MB corpus — the fixtures are small, so
`test` passes prove the shape of the check and not its cost.
