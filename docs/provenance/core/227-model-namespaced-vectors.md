# Provenance — core — #227: a vector records its producing model, and a query searches only that namespace

Observation-backed provenance for the #227 prerequisite. Evidence rev is **`2e78eb79`**, the code
commit on this branch that carries the wildcard rule (base: `origin/main` **`6714d325`**). Every cite
below is written as `path:LINE @ 2e78eb79` and resolves at that rev. The merge sha is **pending**
(the MR is not merged); a row is citable as landed behaviour only once that sha is on `main`.

The mechanism is Jack's own design, from issue #227's requirement plus the architect's stated
migration rule, not a reproduced reference behaviour; no reference execution produced any row here.
The evidence is the code seam plus the store-level acceptance run that drives it.

The claim: two embedders' vectors are not comparable — cosine between, say, an fp16 model's output
and a smaller/quantized model's output is noise — so one store holding both corrupts recall
*silently*, and the symptom reads "recall got worse" rather than "these vectors are incomparable".
The store therefore records the producing model **with each vector**, and a query draws vectors only
from its own model's namespace.

**Stated migration rule (architect, 2026-10-28), not an emergent behaviour.** A row written before
the namespace field existed has a NULL/empty namespace. A query scoped to model M returns rows where
`namespace == M` **or** `namespace IS NULL`; NULL rows are **wildcards**, never invisible, and are
**never backfilled** to the configured model (relabelling an unattributable vector reintroduces the
corruption). Their count is reported so their presence is observed, not inferred.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-28 | **A vector is recorded with the model that produced it; a dense query names its own model; a NULL namespace is a wildcard whose vector is never scored.** `Chunk::model` (`crates/jack-dynmem/src/vector.rs:52 @ 2e78eb79`) is serialized with the vector (absent on old lines, which still load fail-open). `add_chunk` normalizes a blank model to NULL and refuses a non-empty vector with no model (`crates/jack-dynmem/src/vector.rs:129 @ 2e78eb79`). `search`/`search_scoped` take a `QueryVector` (`crates/jack-dynmem/src/vector.rs:64 @ 2e78eb79`) carrying the query embedding **and** its model, so a dense query cannot be posed without naming its namespace. The namespace gate is `in_namespace` (`crates/jack-dynmem/src/vector.rs:273 @ 2e78eb79`): a row attributed to a **different** model is excluded from the candidate pool outright; a NULL namespace (`namespace_of`, `crates/jack-dynmem/src/vector.rs:250 @ 2e78eb79`) is a wildcard, eligible under every model. A wildcard's vector is never cosine-scored — `dense_comparable` (`crates/jack-dynmem/src/vector.rs:291 @ 2e78eb79`) admits only `namespace == query model`, and every other candidate receives `NEG_INFINITY` on the dense signal, so it ranks on its text alone. `unnamespaced_rows` (`crates/jack-dynmem/src/vector.rs:258 @ 2e78eb79`) counts NULL-namespace rows, and opening a store that holds any emits `[store] unnamespaced_rows=N` to the #225 file sink (`crates/jack-dynmem/src/vector.rs:110 @ 2e78eb79`; line shape documented at `crates/jack-dynmem/src/debug.rs:36 @ 2e78eb79`) — a no-op unless the operator enabled the debug file. Corpus statistics stay store-wide (the #220 rule): the namespace narrows candidates, never the BM25 index. | Two stub embedders served from `crates/jack-dynmem/tests/fixtures/model-namespace.json @ 2e78eb79`, whose shared text deliberately maps to the **identical** vector under both models, so a store that does not honour the namespace returns a cross-hit. **Arm 1/2:** `a_query_never_hits_another_models_vector` (`crates/jack-dynmem/tests/model_namespace.rs:78 @ 2e78eb79`) asserts the premise, then that a query in one model returns only that model's row in both directions (`crates/jack-dynmem/tests/model_namespace.rs:120 @ 2e78eb79`); `both_chunks_of_one_namespace_rank_together` (`:149`) is the control that exclusion is the namespace, not `k`. **Arm 3 (migration):** `a_legacy_null_namespace_store_still_answers_a_scoped_query` (`crates/jack-dynmem/tests/model_namespace.rs:333 @ 2e78eb79`) loads a store written with NO namespace field and proves a scoped query still returns its rows (never empty, never an error) under both models (`:364`). `a_legacy_rows_vector_is_never_dense_scored` (`crates/jack-dynmem/tests/model_namespace.rs:376 @ 2e78eb79`) is the dense discriminator: the legacy row carries the query's own vector and is written first, so scoring it would put it ahead; the assertion requires the text-strong namespaced row first (`:409`). `a_vector_without_a_model_is_refused` (`:241`) proves the write gate, including a blank model. `the_namespace_is_persisted_with_the_vector` proves the model is on disk and still scopes after a reopen. | — (no reference behaviour reproduced; Jack design) | `crates/jack-dynmem/tests/fixtures/model-namespace.json` |

**Declared limits (not claims).** (1) The dense tier has no production caller in this tree today —
`StoreRecall::embed_one` returns `None` (`crates/jack-core/src/dynmem.rs:246 @ 2e78eb79`), so the
production store writes text-only (NULL-namespace) rows, which are wildcards. This slice is the
store **contract** the first dense writer must satisfy: it is the prerequisite that must land before
a second embedder exists, not the wiring of one. (2) The SAGE node's own server-side vector store is
the pinned upstream binary (`sage-version.lock`), not source in this tree; this row covers the
in-repo transcript store (`crates/jack-dynmem`), the store Jack owns. (3) #227's GPU half — which of
the two sound shapes (offline-resilience namespace vs full re-embed) to adopt, and the migration
cost — is **AWAITING OPERATOR**; nothing here chooses it or migrates an existing store. (4) The
NULL-namespace count is reported on the #225 debug-file channel, which is opt-in; with no debug file
configured the count is available programmatically via `unnamespaced_rows` but is not printed.
