# Provenance — dynmem — live SQLite recall ranks with the store's BM25, not FTS5's

**Jack's own design, established from Jack's own code and a failed test.** The reference source is
not consulted. This fragment supersedes the *gate-only* half of
[`314-parity-bm25-scorer.md`](314-parity-bm25-scorer.md): that change fixed the probe, this one
fixes the path the probe was meant to guard.

**The operator's ruling (2026-12-15).** Fixing only the gate was rejected: if live SQLite recall
kept FTS5's scores, switching to SQLite still changed which memories the operator recalls, and the
gate would now hide exactly that. One scorer, on both backends.

**Why the gate-only fix was not enough.** `search_index_bm25` existed only for the probe. It
nominates through FTS and re-scores the window with `Bm25Query`, so the gate compared Jack's scorer
against Jack's scorer and passed. But `search_scoped`'s index arm ran FTS's own order untouched, so
a session reading the SQLite store got FTS5's ranking while a session on `chunks.jsonl` got Jack's.
The two backends *disagreed in production* and the gate had stopped being able to tell.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-15 | **The scorer is built once in `search_scoped`, outside both arms**, so the index and scan arms cannot drift. The scan arm now borrows it instead of constructing its own; the index arm receives it. | the pre-change shape of `search_scoped`: a `Bm25Query::new(…, BM25_K1, BM25_B)` sat inside the scan arm only, next to an index arm with no scorer at all | — | `the_parity_probe_scores_both_sides_with_one_bm25` |
| 2026-12-15 | **FTS nominates, `bm25` orders.** `index_rank` still calls `db.fts` (its blocking is what makes a hit FTS never named read as `missing`, not "ranked low") but re-scores that window and sorts by the result, exactly as the scan arm scores. Unreadable text still scores `0.0` rather than being dropped, so the fusion sees the same pool either way. | `index_rank`'s sparse half before the change: `resolve(db.fts(…))` collected straight into the rank map with no scoring pass | — | the same test |
| 2026-12-15 | **The gate calls the REAL recall path on both sides.** `search_index_bm25` is deleted and the probe calls `search(&indexed, …)` against `search(&flat, …)`, so a fix that lived only in the probe can no longer make parity pass. | the probe's call site, which reached `search_index_bm25` on the index side and `search` on the store side — two entry points, so the asymmetry was structural | — | the same test |
| 2026-12-15 | **The test's old `assert_ne!` went vacuous and was re-anchored.** It asserted two `search()` calls disagree; with one scorer they must now agree, so the disagreement is shown against FTS5's raw `db.fts` order instead, and a second assertion holds live index recall to the store's exact order. | running the test's premise against the fixed code: both sides returned the store order, so the untouched assertion would have compared the same order to itself | — | `the_parity_probe_scores_both_sides_with_one_bm25` — the 10-doc corpus is kept for the reason recorded in the superseded fragment: `the` is deliberately common so FTS5's `1e-6` IDF clamp bites, and 10 docs keep the top-5 a real cut |

`PARITY_SCORE_POOL` was a constant for the deleted function's window and is gone; the nomination
window is `k × INDEX_POOL_FACTOR` (`max INDEX_POOL_MIN`) as it already was for every other caller.
