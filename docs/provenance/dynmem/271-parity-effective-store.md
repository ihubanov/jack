# Provenance — dynmem — the migration's parity gate and progress read the EFFECTIVE store

**Jack's own design, established from a failed run of Jack's own code.** The reference source is not
consulted; every row below is evidenced by a test in this tree or by the operator's own measured
store (#271).

**The failure.** The first real migration against the operator's store ended `state=failed`,
`parity mismatch: the index holds 13545 id(s), the store 29763 — 0 missing, 0 extra`. The id *sets*
matched exactly; the gate also compared the raw **line** count. The flat store is append-only — a
rewrite (a superseded `add_chunk`, a `set_vector` backfill) appends a second line for an id it
already wrote — so the line count can never equal the index's one-row-per-id, and the gate could
never pass on any store that has ever rewritten a chunk. The cost was not cosmetic: reads never
switch to the index, and every start re-imported ~13.5k chunks (~230 MB of SQLite writes) to fail
again.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-14 | **`jsonl_ids` collapses to the effective id set — one entry per id, first-seen order, last line wins.** The loader's rule is last-wins (#706), so the later line is the one it would serve; the id keeps its first-seen position exactly as the loader keeps the row's position and swaps only its contents. A corrupt line is still skipped, as every reader skips it. There are no tombstones to apply: the flat store has no delete, only supersede, so last-wins is the whole rule. | `migration::tests::jsonl_ids_collapse_a_rewritten_id_to_one_entry` — a store writing `a`,`b`,`a` yields exactly `["a","b"]`, two entries not three lines. | — (operator-authored contract in #271) | — (jsonl writer in the test) |
| 2026-12-14 | **Parity compares the effective store to the index, so a rewritten store passes.** The gate's own comparison is unchanged in kind (same id set, same live count, same sampled ranking); what changed is that its store-side input is the effective set. | `vector::tests::a_store_with_rewritten_ids_passes_parity` — three lines over two ids migrates, the index holds 2, and `verify_parity` returns 2 rather than failing. | — | every row repeats the token `chunk`, so the probe's recall half is comparable: the index nominates through FTS, the flat side by full scan, and a store sharing no token makes the two incomparable. |
| 2026-12-14 | **`total` is the live id count, not the line count**, so vitals progress can actually reach 100%. | `vector::tests::a_rewritten_store_migrates_and_verifies` runs the whole run end to end: the marker is `verified`, `total == 2` and `imported == 2` on a three-line/two-id store, and the index holds 2 rows. | — | — |
| 2026-12-14 | **A superseding import replaces the row wholesale, not just its vector.** A later line can change the text, the metadata and the namespace, while `set_vector` moves only the vector — so a migration using it alone would leave a superseded line's `text` behind and parity would then rank the index differently from the store. `Database::replace` updates every column (the `chunks_au` trigger rewrites the FTS entry from `text`, so search follows the supersede for free) and moves the `vec0` entry **only** when the vector or its width actually changed, so a backfill re-sending the same vector does not churn the dense index. | The e2e row above asserts the surviving row's text is `chunk rewritten`, the later line's, not `chunk first`. | — | — |
| 2026-12-14 | **`imported` is written DURING the run, not only at the end.** A 20-minute import that only recorded the figure at the end read as `0` throughout, so vitals could not tell a slow run from a stalled one. Progress is reported on **lines read**, not rows imported, so a resumed run — which imports nothing while it skips what it already has — still ticks; only the counters a watcher needs are rewritten per tick, so the run's identity (`started_at`, `migrated_by`) survives. This also closes #269. | `sqlite::tests::the_migration_reports_its_progress_before_it_ends` (ticks ≥ 3, first tick 1, a mid-run tick strictly between 0 and the total, last tick the total) and `sqlite::tests::a_resumed_migration_still_ticks_while_it_skips` (a fully-skipping run imports 0 and still ticks ≥ 2). | — | — |

**Non-coverage.** The gate's sampled ranking is compared for *agreement*, not proven exhaustive: the
recall half nominates by FTS on the index and by full scan on the flat side, so the fixtures give
every row the same token to keep the two comparable at all. The live store is inspected read-only;
`~/.jack/dynmem` is never written by a test here.
