# Provenance — dynmem / a tie reorder is not a parity misrank (#531)

**Observed in this tree and on the Jetson, not ported.** The finding was read off
`crates/jack-dynmem/src/vector.rs` and `sqlite.rs` on this branch; the behaviour was reproduced and
then fixed in the same files. **No reference source was read. Compiled and tested only on
`jetson-agx-orin` — this host never compiles.**

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-18 | **A rescued-store drift rebuild failed its own parity gate on a tied ranking.** The gate compared the two stores' top-`k` as id sequences, so a swap among hits the ranker scored EXACTLY EQUAL read as a `parity misrank`. After a #534 rescue the index-only row is APPENDED to `chunks.jsonl` (flat order `a, z, b`) while #535 keeps its rowid in the index (index order `a, b, z`); `order_desc` is stable on ties, so the two stores broke an exact BM25 tie by their different chunk orders and the gate failed the rebuild, leaving the marker `failed` | the failed fixture's own `migration.json`: `"state": "failed"`, `"reason": "the flat store drifted from the index: the rebuild did not verify: parity misrank for \"text of a\": index [\"a\", \"b\", \"z\"], store [\"a\", \"z\", \"b\"]"`, `"imported": 3, "total": 2, "count": 0`, with `chunks.jsonl` holding `a, z, b`; read off the RED test run on the Jetson | — | `~/Documents/tmp/jack-dynmem-drift-same-count-2732003/migration.json` |
| 2026-12-18 | **RED on the existing expectation.** `vector::tests::a_drifted_id_set_with_the_same_count_is_caught_by_the_sha` panicked at `crates/jack-dynmem/src/vector.rs:4464` with `the rebuild re-verifies` — `test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 511 filtered out; finished in 30.15s`, `RC=101`. The test's expectation is correct: a rescued-store rebuild must still re-verify after a same-count id drift | `cargo +1.86.0 test -p jack-dynmem --lib -- a_drifted_id_set_with_the_same_count_is_caught_by_the_sha` on `jetson-agx-orin`, tree `~/jack-check/src-534` | — | `crates/jack-dynmem/src/vector.rs:4464` |
| 2026-12-18 | **Fix: compare the top-`k` as ID → SCORE maps, not id sequences.** `verify_parity_once` now re-derives each hit's sparse score (`parity_hit_score`, a new private helper over `Bm25Query::new` and `stats.len`, the same `doc_len` both ranker arms pass) and passes the query when the id SET matches and every shared id carries a bit-identical score. A swap among equal scores is a reorder; a swap of unequal scores is still the #314 misrank the gate exists to catch. The `missing` check and the retry-classified error prefixes are unchanged, and only the top `PARITY_K` is compared, exactly where the id compare looked | the diff in `crates/jack-dynmem/src/vector.rs`; GREEN on the Jetson | — | `crates/jack-dynmem/src/vector.rs` |
| 2026-12-18 | **GREEN, five tests in one run.** The previously RED test plus `a_drift_rebuild_keeps_an_index_only_row`, `a_drifted_open_that_loses_the_rebuild_lock_leaves_the_marker_alone`, `the_parity_probe_scores_both_sides_with_one_bm25` and `both_parity_mismatch_shapes_retry_and_read_failures_do_not` all `ok` — `test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 507 filtered out; finished in 0.56s`, `RC=0`, re-run by the supervisor against the pushed sha `a99f2883b` | `cargo +1.86.0 test -p jack-dynmem --lib -- a_drifted_id_set_with_the_same_count_is_caught_by_the_sha a_drift_rebuild_keeps_an_index_only_row a_drifted_open_that_loses_the_rebuild_lock_leaves_the_marker_alone the_parity_probe_scores_both_sides_with_one_bm25 both_parity_mismatch_shapes_retry_and_read_failures_do_not` on `jetson-agx-orin`, tree `~/jack-check/src-531verify` | — | `crates/jack-dynmem/src/vector.rs` |

**Observed vs unobserved (#531).** *Observed*: the failed fixture's `migration.json` reason and the
`a, z, b` store order; the RED panic at `vector.rs:4464`; the fix diff; the five-test GREEN run
above; `cargo +1.86.0 clippy -p jack-dynmem --all-targets -- -D warnings` and
`cargo +1.86.0 fmt -- --check` both `RC=0`. *Unobserved*: public CI on the new sha `a99f2883b`; the
full `jack-dynmem --lib` suite was run by the teammate (`512 passed; 0 failed`) but not by the
supervisor; the alternative fix (a deterministic tie-break by chunk id in both ranker arms) was
considered and rejected on the gate-vs-ranker altitude argument, but was not empirically contrasted
against the gate fix; and no run was made against the operator's own `~/.jack/dynmem`.

**Clean-room note.** No reference source was consulted: every claim is traced to this tree
(`crates/jack-dynmem/src/vector.rs`, `hybrid.rs`, `sqlite.rs`, `migration.rs`), the failed fixture's
own `migration.json`, and the Jetson test output.
