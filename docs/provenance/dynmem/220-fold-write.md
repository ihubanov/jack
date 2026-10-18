# Provenance — dynmem — the store-WRITE seam (slice 3, #235)

**Ported from the operator's own code, not from the running reference.** The write behaviour is the
store-recording half of the operator-authored `dynmem/` tier in claude-local (operator-authored, not
vendor-forked), so the clean-room discipline is not engaged. Slice 2 (the read/recall wiring) is
recorded in `220-fold-wire.md`; slice 1 (the pure policy) in `220-virtualize-policy.md`.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-18 | **The request seam writes the transcript into the store.** `Agent::stream_turn` calls `record_transcript(&messages)` **before** the fold reads the store, so every request persists the turns it is about to send. Without this the store stayed empty and slice 2's recall was empty end-to-end (#235). | Ported from the operator's store-recording on the main thread (claude-local session-scoped-recall work, ledger #228 row 21); graded by `agent::tests::the_request_seam_writes_the_transcript_tagged_with_the_session` (a run populates the store) and, for durability, the same test re-opens the store directory and sees the chunk. | — (operator-authored port) | — (loop fixtures) |
| 2026-10-18 | **Each chunk is tagged with its session id.** A written chunk carries `meta = {"sessionId": <sid>}` (ledger #228 row 21), so a later recall scope can select this session's chunks. | Ported from the operator's `sessionId` chunk tag (claude-local `5cda577`); graded by `agent::tests::the_request_seam_writes_the_transcript_tagged_with_the_session` (asserts `"sessionId":"sess-write-220"` in the persisted JSONL). | — | — (loop fixtures) |
| 2026-10-18 | **A non-main thread never writes the store.** `record_transcript` returns early unless `Agent::main_thread` resolves (no `agent_id`), so an Agent-tool sub-agent or hook sharing the session id writes **nothing** — the write-seam counterpart of invariant 1. | Issue #220 contract invariant (operator, claude-local !187); graded by `agent::tests::a_subagent_thread_never_writes_the_store` (a sub-agent run leaves the store empty and creates no file). | — | — (loop fixtures) |
| 2026-10-18 | **One store, shared between the reader and the writer.** `DynmemStore` holds one `Arc<Mutex<VectorStore>>`; `Agent::with_dynmem_store` arms both the recall source and the sink from it, so a session recalls what it just wrote — a reader that saw the file only at startup (the slice-2 shape) would recall nothing and the fold could never engage. | Jack's own design (the module doc's "one store, shared"); graded by the two tests above sharing a clone of the same handle. | — | — (loop fixtures) |
| 2026-10-18 | **The write is fail-open and min-chunk guarded.** Only text clearing `jack_dynmem::MIN_CHUNK_CHARS` is recorded (`chunk_candidate`); dedupe is the store's own (by chunk id); a write error is swallowed, never failing the turn. | Ported from the operator's min-chunk guard + fail-open store contract (claude-local `5cda577`); graded by the store's own `add_chunk`/`chunk_candidate` unit tests. | — | — (unit fixtures) |

**Scope of this slice.** The **write** half of the transcript tier is now wired: the CLI arms one
`DynmemStore` per session (`jack_core::dynmem::DynmemStore::open`), and the request seam records
each text-bearing user turn into it, tagged with the session id. Recall now has non-empty data to
read, so slice 2's fold can engage end-to-end (#235).

**Non-coverage / next slice:** the ledger row 21 fix has a **second** half — **filtering** recall
candidates to this session's chunks (live ids + this session's tagged chunks) while BM25 stats stay
store-wide, with `BEAST_SAGE_RECALL_SCOPE=project` restoring store-wide recall. This slice writes and
tags; it does **not yet** scope the read, so a shared-cwd deployment can still recall another
session's turns. The dense (async `/v1/embeddings`) tier is likewise still not carried by the
synchronous `RecallDeps` seam.
