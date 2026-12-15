# Provenance — dynmem — the parity probe holds the index to the STORE's BM25, not to FTS5's

**Jack's own design, established from a failed run of Jack's own code.** The reference source is not
consulted; the root cause below was isolated by reproducing the gate's two rankings against
the operator's measured store (#314).

**The failure.** On the live store the migration's parity gate reported a **misrank** with all ids
present — `parity misrank for "Supervisor: your last turn stopped…": index […] store […]`, count
15684. Reproduced faithfully (both top-5s identical to the report) on a copy of the store, then
attributed term by term.

**The cause is not the corpus, not the ids, and not the metric.** The probe passed `None` as the
query vector, so both sides answered on the **sparse** signal and the dense metric was never
consulted; identically-normed, identical vectors ruled out the stores disagreeing about data. The
two sides simply used **two different BM25 implementations**:

* the scan uses Jack's `Bm25Query` — `BM25_K1 = 1.5`, `b = 0.75`, and `ln(1 + (n - nt + 0.5)/(nt + 0.5))`,
  positive for every term;
* the index delegates to FTS5's SQL `bm25`, which applies FTS5's built-in **`k1 = 1.2`** (the parity
  SQL passes no `k1`/`b`) and clamps its IDF at **`1e-6`**.

Where a term saturates — `the` had df 13,179 of 15,687, so FTS5 scored it `1e-6` against Jack's
`0.174` — a short keyword-ish chunk outranks a dense one and the top-5 reorders. Measured both ways
on the store copy: FTS5's `k1`/IDF alone reproduced the reported **index** order and Jack's alone
reproduced the **store** order, so neither side is wrong and neither can be the expectation for the
other.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-19 | **The probe scores the index with the store's own BM25** (`search_index_bm25`): the index nominates candidates through FTS (preserving its blocking, so a hit FTS never nominated still reads as `missing`), and the returned window is then re-scored by `Bm25Query` over the store statistics. The probe spans two backends, so it holds one scorer rather than each side's own. | `vector::tests::the_parity_probe_scores_both_sides_with_one_bm25`: on a 10-doc corpus FTS5's own `bm25` and Jack's order differently (asserted with `assert_ne!`, so the test cannot pass vacuously), and the index held to Jack's scorer reproduces the store order exactly. | — (operator-authored gate in #271/#314) | the test's 10 docs; `the` is deliberately common so the IDF clamp bites, and 10 docs make the top-5 a real cut rather than the whole set fitting under `k`. |
| 2026-12-19 | **A hit the index nominated but did not rank on the sparse side scores last there**, mirroring the dense side's `NEG_INFINITY`. So a chunk one side found and the other did not surfaces as a `missing` against the same window, and is never silently dropped by a scorer that nominated nothing. | the `-worst_sparse` fallback in `index_rank`; the re-score keeps the full nominated window before `take(k)` | — | `the_parity_probe_scores_both_sides_with_one_bm25` |
| 2026-12-19 | **Recall against a live index is untouched** — it keeps FTS5's own order, which is what a recall wants; only the gate's comparison changed. | the change is confined to `verify_parity_once`; the recall tests (`a_store_with_rewritten_ids_passes_parity`, the mid-gate test) still pass unchanged | — | — |

**Non-coverage.** `k1`/`b` are not passed to the parity SQL, so the index's nomination ordering
still uses FTS5's built-in values. That can only affect *which* 20 candidates are nominated, not the
order they are finally compared in; on a corpus wide enough that a common term's clamp decides the
nomination cut, a doc could still be nominated by one side and not the other and read as `missing`
rather than `misrank` — a misclassification, not a false failure.
