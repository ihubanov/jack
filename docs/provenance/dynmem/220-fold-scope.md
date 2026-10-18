# Provenance — dynmem — the recall SCOPE (slice 4, #220 ledger #228 row 21)

**Ported from the operator's own code, not from the running reference.** The read-scoping is the
session-filter half of the operator-authored `dynmem/` tier in claude-local (operator-authored, not
vendor-forked), so the clean-room discipline is not engaged. Slice 3 (the store-write seam) is
recorded in `220-fold-write.md`; slice 2 (the read/recall wiring) in `220-fold-wire.md`; slice 1
(the pure policy) in `220-virtualize-policy.md`.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-18 | **Recall candidates are filtered to this session's chunks, plus live ids.** `StoreRecall` ranks through `search_scoped` with `RecallScope::session(sid)` as the candidate predicate: a chunk is eligible only when its `sessionId` tag equals the reader's session, or its id is a pinned "live id". Two sessions sharing one cwd and one store never recall each other (ledger #228 row 21, the read half). | Ported from the operator's session-scoped recall; graded by `agent::tests::two_sessions_in_one_cwd_never_recall_each_others_chunks` — the acceptance artifact, driven through the REAL `StoreRecall` filter (session B's chunk is in the store yet absent from A's folded attachment). | — (operator-authored port) | — (loop + unit fixtures) |
| 2026-10-18 | **BM25 statistics stay store-wide.** `search_scoped` builds the BM25 index over the WHOLE store (`df`, `n`, `avgdl`) and narrows only the *candidate* set before ranking, so a session-filtered corpus never computes degenerate IDF. `search` is `search_scoped` with an always-true predicate, so the store-wide default and the scoped path share one implementation. | Jack's own design (issue #220: "filter the candidate set for ranking, keep corpus stats global"); graded by `vector::tests::scoped_search_keeps_bm25_stats_store_wide` — out-of-scope chunks flip the two eligible chunks' ranking via the global `avgdl`, which a subset-local index could not. | — | — (unit fixtures) |
| 2026-10-18 | **Project-scope opt-out.** `ScopeMode` is `Session` (default) or `Project`; the deployment switch `JACK_DYNMEM_SCOPE=project` recalls the whole store, and the CLI sets it from the env at both arming sites. Jack's own env name (#153 class 2; the operator's `BEAST_SAGE_RECALL_SCOPE=project` renamed on the port, as `SAGE_API_URL`→`JACK_SAGE_URL`, #207). | Ported from the operator's `BEAST_SAGE_RECALL_SCOPE=project` opt-out; graded by `dynmem::tests::scope_mode_defaults_to_session_and_parses_project`, `dynmem::tests::project_scope_admits_every_chunk`, and the project control inside the acceptance test. | — | — (unit fixtures) |
| 2026-10-18 | **Scoping is main-thread-only by construction.** The recall scope is applied inside `Agent::request_messages`, which returns the history unchanged for a non-main thread, so a sub-agent sharing the session id can never drive a session-scoped (or project-scoped) recall — invariant 1. | Issue #220 contract invariant (operator, claude-local !187); graded by `agent::tests::a_subagent_thread_never_folds_even_with_recall_armed` (unchanged: the guard precedes recall). | — | — (loop fixtures) |

**Scope of this slice.** The read half of ledger #228 row 21 is now wired: the CLI arms a
session-scoped `StoreRecall` (unless `JACK_DYNMEM_SCOPE=project`), and recall draws candidates only
from the current session's tagged chunks plus live ids, with BM25 corpus statistics kept store-wide.
A shared-cwd deployment no longer recalls another session's turns.

**Non-coverage / next slice:** the dense (async `/v1/embeddings`) tier is still not carried by the
synchronous `RecallDeps` seam, and live ids are a mechanism the caller may pin but the CLI does not
yet populate per turn (the write seam's session tag already makes every live chunk eligible). The
end-to-end **binary** gate (fold twice against a live gateway over a populated store) remains.
