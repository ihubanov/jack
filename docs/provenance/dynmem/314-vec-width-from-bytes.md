# #314 — the `vec0` table is named by the vector's WIDTH, never its byte length

| Date | Change | Evidence | Spec | Files |
|---|---|---|---|---|
| 2026-12-14 | **The dense side picks its `vec0` table from the float count, and a stale width table is pruned.** `Database::replace` took `row.vec` as the encoded BLOB and used `row.vec.len()` — BYTES — both to `ensure_vec_table` and to name the INSERT target. 1536 floats are 6144 bytes, so every writer that went through `replace` built a `chunks_vec_6144` table (four times too wide) and then had every real 1536-dim vector refused with `Dimension mismatch for inserted vector for the "embedding" column. Expected 6144 dimensions but received 1536`. `set_vector` was already correct because it holds `&[f32]`, which is exactly what made the bug survive: only the byte-holding path was wrong, and the two were easy to confuse. A named `vec_width(&[u8])` now states the conversion once. `prune_stale_vec_tables` drops — and logs over `jack_provider::diag` — every width table no row in the index can be placed in, measured from `vec_dim`/BLOB length per row and never trusted from the table name; its shadow tables go with it. The migration calls it before the import, best-effort (a failed prune emits a notice and the import carries on). A retention test asserts the width from the dim of the vectors actually being written. | The live lane run (2026-12-14 19:51Z, `JACK_DYNMEM_STORE=sqlite`) died at 13786/15245 with the marker `state=failed reason='Dimension mismatch … Expected 6144 dimensions but received 1536'`, while `chunks.jsonl` was 18,387 rows all `vec` length 1536 and the schema held BOTH `chunks_vec_1536` and an empty `chunks_vec_6144`. In tree: `sqlite.rs::replace` read `row.vec.len()`; `set_vector` read `vec.len()`. Graded by `vector::tests::a_stale_wider_vec_table_does_not_stop_the_migration` (all-1536 store + empty `chunks_vec_6144` ⇒ verified marker, index count == store count, stale table gone, 1536 table present) and the `vec_width` assertion there that 1536 floats are 6144 bytes. | — (defect fix) | `crates/jack-dynmem/src/sqlite.rs`; `crates/jack-dynmem/src/vector.rs`; `crates/jack-cli/src/vitals.rs` |

## The observation

The three facts that together name the cause, all read off the live store (read-only) and the code:

- `migration.json` — `state=failed imported=13786 total=15245`, reason
  `Dimension mismatch for inserted vector for the "embedding" column. Expected 6144 dimensions but
  received 1536.`
- `chunks.jsonl` — 18,387 rows, every `vec` length **1536**. No 6144-dim vector exists in the store,
  so the 6144 table cannot be describing any row: it is stale.
- `index.sqlite` — `chunks_vec_1536 USING vec0(embedding float[1536])` beside an empty
  `chunks_vec_6144 USING vec0(embedding float[6144])`. 6144 = 1536 × 4, which points at a
  bytes-vs-floats confusion.

The code confirmed it rather than leaving it as an inference: `replace` names the table from
`row.vec.len()` where `row.vec: Vec<u8>`, and its sibling `set_vector` names it from `vec.len()`
where `vec: &[f32]`. Only the BLOB-holding writer was wrong.

## Why the prune is in the migration and not only the rebuild

A rebuild already drops every `vec0` table it finds, so `jack dynmem reindex` would have cleared this
by hand — which is why the issue's fourth ask is about the operator not being sent there. The
migration path dropped nothing, so a failed run retried into the same stale table forever. The prune
also covers a genuine embedder swap, where the old width's table is correctly empty-and-stale.

## Two things the Jetson run corrected, both mine

Neither was knowable from reading; both came back as `test result: FAILED` on the arm.

- **`vec_width` returns the float count (1536); 6144 is the stale TABLE'S NAME.** The test asserted
  `vec_width(encode_vec(&[0.0; 1536])) == 6144`, which is wrong — `encode_vec` produces 6144 bytes,
  `vec_width` divides by four and gives back 1536. The comment said "the bug's own arithmetic" where
  the code did the bug's own conversion, and 6144 belongs to the name. `left: 1536, right: 6144`.
- **Dropping the shadow tables BEFORE the `vec0` parent is a `SQL logic error`.** The first prune
  walked `shadow_tables` and dropped each, then the parent; the parent's own `xDestroy` then went
  looking for shadows already gone. Nothing was dropped, `diag` reported
  `jack: dynmem could not prune stale vector tables: …index.sqlite: SQL logic error`, and the marker
  failed. Now the shadow names are read first (they cannot be found once the parent is gone), the
  parent is dropped, and only the shadows that SURVIVED it are swept with `IF EXISTS`.

Both were caught by the same arm, on a second run, after the first run's filtered invocation was a
false green of its own: `--exact` against a bare test name matched nothing, so the run printed
`0 passed; 0 failed; 490 filtered out` and read as success. The rerun uses a substring filter.

## Deliberately not done

`vitals` still offers `jack dynmem reindex` on a `failed` marker, but no longer as the first answer:
the row now leads with the automatic retry and offers the command only for a cause that survives a
retry on the same build. The row stays a WARN, because the store is intact and serving the flat store
is the fail-open direction, not an outage.
