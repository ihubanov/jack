# Provenance — core — #227: a vector records its producing model, and a query searches only that namespace

Observation-backed provenance for the #227 prerequisite. Evidence rev is **`aa530dc0`**, the code
commit on this branch (base: `origin/main` **`6714d325`**). Every cite below is written as
`path:LINE @ aa530dc0` and resolves at that rev. The merge sha is **pending** (the MR is not
merged); a row is citable as landed behaviour only once that sha is on `main`.

The mechanism is Jack's own design, taken from issue #227's requirement, not a reproduced reference
behaviour; no reference execution produced any row here. The evidence is the code seam plus the
store-level acceptance run that drives it.

The claim: two embedders' vectors are not comparable — cosine between, say, an fp16 model's output
and a smaller/quantized model's output is noise — so one store holding both corrupts recall
*silently*, and the symptom reads "recall got worse" rather than "these vectors are incomparable".
The store therefore records the producing model **with each vector**, and a query draws vectors only
from its own model's namespace.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-28 | **A vector is recorded with the model that produced it, and a dense query names its own model.** `Chunk::model` (`crates/jack-dynmem/src/vector.rs:46 @ aa530dc0`) is serialized with the vector (absent on old lines, which still load fail-open as `None`); `add_chunk` refuses a non-empty vector with no model (`crates/jack-dynmem/src/vector.rs:112 @ aa530dc0`); and `search`/`search_scoped` take a `QueryVector` (`crates/jack-dynmem/src/vector.rs:58 @ aa530dc0`) that carries the query embedding **and** its model, so a dense query cannot be posed without naming its namespace. The namespace gate is `in_namespace` (`crates/jack-dynmem/src/vector.rs:223 @ aa530dc0`): a chunk produced by a different model is excluded from the candidate pool outright — it cannot score and cannot surface through the RRF fusion — while a chunk with **no** vector was produced by no model and stays eligible in every namespace, so the sparse (token-overlap) tier keeps working across all of them. Corpus statistics stay store-wide (the #220 rule): the namespace narrows candidates, never the BM25 index. | Two stub embedders served from `crates/jack-dynmem/tests/fixtures/model-namespace.json @ aa530dc0`, whose shared text deliberately maps to the **identical** vector under both models (`crates/jack-dynmem/tests/fixtures/model-namespace.json:7` and `:14 @ aa530dc0`), so a store that does not honour the namespace returns a cross-hit. `a_query_never_hits_another_models_vector` (`crates/jack-dynmem/tests/model_namespace.rs:69 @ aa530dc0`) asserts the premise and then that a query in one model returns only that model's chunk, both directions (`crates/jack-dynmem/tests/model_namespace.rs:111 @ aa530dc0`). `both_chunks_of_one_namespace_rank_together` is the control: exclusion is the namespace, not `k`. `the_namespace_is_persisted_with_the_vector` (`crates/jack-dynmem/tests/model_namespace.rs:180 @ aa530dc0`) proves the model is on disk with the vector and still scopes after a reopen. `a_vector_without_a_model_is_refused` (`crates/jack-dynmem/tests/model_namespace.rs:232 @ aa530dc0`) proves the write gate. `a_legacy_vector_with_no_model_is_never_dense_scored` pins the fail-safe for a pre-#227 line: it loads, is never dense-scored against a named model, and stays recallable on the degraded path. | — (no reference behaviour reproduced; Jack design) | `crates/jack-dynmem/tests/fixtures/model-namespace.json` |

**Declared limits (not claims).** (1) The dense tier has no production caller in this tree today —
`StoreRecall::embed_one` returns `None` (`crates/jack-core/src/dynmem.rs:246 @ aa530dc0`), so the
production store writes text-only chunks. This slice is the store **contract** the first dense
writer must satisfy: it is the prerequisite that must land before a second embedder exists, not the
wiring of one. (2) The SAGE node's own server-side vector store is the pinned upstream binary
(`sage-version.lock`), not source in this tree; this row covers the in-repo transcript store
(`crates/jack-dynmem`), which is the store Jack owns. (3) #227's GPU half — which of the two sound
shapes (offline-resilience namespace vs full re-embed) to adopt, and the migration cost — is
**AWAITING OPERATOR**; nothing here chooses it or migrates an existing store.
