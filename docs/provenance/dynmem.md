# Provenance — dynmem — the fold's live wiring (slice 2)

**Ported from the operator's own code, not from the running reference.** The live-wiring policy is
the operator-authored `dynmem/virtualizeWiring.ts` (`<tools root>/jack-port-staging/beast-sage-ts/`),
operator-authored and not vendor-forked, so the clean-room discipline is not engaged. Slice 1 (the
pure policy in `crates/jack-dynmem/src/virtualize.rs`) is recorded in `220-virtualize-policy.md`.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-18 | **The request history is shaped, the transcript is not.** `Agent::stream_turn` sends `request_messages(&messages)`; the live `messages` vector is never mutated by the fold, so the cue (the user's own prompt) and the durable transcript survive every fold. | Ported from `virtualizeWiring.ts::maybeVirtualize` (which virtualizes the request array in place); graded by `agent::tests::the_fold_bounds_the_sent_request_as_the_transcript_grows` (asserts the returned transcript is full: `1 + 2*turns`). | — (operator-authored port) | — (loop fixtures) |
| 2026-10-18 | **The sent request is bounded, not monotone.** Once the live transcript exceeds `DEFAULT_BUDGET`, the request is `[stable_prefix, ...bounded tail]`; as the transcript keeps growing the sent request stays under the budget. | Ported from the operator's measured dynmemON series (issue #220 body: sent mean 54,760 vs 179,992 OFF, ceiling bounded); graded by `agent::tests::the_fold_bounds_the_sent_request_as_the_transcript_grows` — measured on the actual `Request.messages` the loop hands the provider each turn. | — | — (loop fixtures) |
| 2026-10-18 | **The stable prefix is reused verbatim between folds.** The first fold builds the recalled-memory attachment and stores it in the per-thread `FoldCache`; later folds prepend the *same* attachment, keeping the request prefix cache-hot. | Ported from `virtualizeWiring.ts::maybeVirtualize` (the cached `relevant_memories`); graded by `agent::tests::the_fold_bounds_the_sent_request_as_the_transcript_grows` (one identical attachment across every folded request). | — | — (loop fixtures) |
| 2026-10-18 | **The cue is fed from the live transcript at end-of-iteration.** `Agent::run_with` calls `record_cue` after appending the assistant turn and the tool-result turn, so the per-thread cue cache holds the last text-bearing user turn (never the text-less tool-result turns). | Ported from `virtualizeWiring.ts`'s `lastUserText`/`resolveCue` cue refresh; graded by the cue surviving in `agent::tests::the_fold_bounds_the_sent_request_as_the_transcript_grows` (the fold never fails open). | — | — (loop fixtures) |
| 2026-10-18 | **A non-main thread never folds.** `AgentConfig` carries a `session_id` **and** an `agent_id`; `Agent::main_thread` only folds when `ThreadKey::is_main` (agent id absent). The CLI `ChildFactory` mints each sub-agent its own agent id, so a sub-agent sharing the lead's session id is refused by construction. | Issue #220 contract invariant (operator, claude-local !187); graded by `agent::tests::a_subagent_thread_never_folds_even_with_recall_armed` (a past-budget sub-agent history is sent unfolded). | — | — (loop fixtures) |
| 2026-10-18 | **The token trigger is measured with the `jack-context` ruler.** `history_tokens` sums `jack_context::estimate_tokens` over the message content; jack-core wires the estimator rather than re-implementing counting. | Jack's own design (spec §15.6; `jack-context` is "the ruler, not the thing that cuts"); exercised by the bound test above. | §15.6 | — (estimator unit fixtures in `jack-context`) |

**Scope of this slice.** The two agent-loop seams (`stream_turn` request assembly and the
end-of-iteration cue refresh), the thread guard, the estimator call, and the `provider-msg` feature
are now **wired**. The recall source is armed in the CLI (`jack_core::dynmem::store_recall`), the
transcript-tier sparse ranking path; it is **fail-open** — an empty store leaves the request
byte-identical to today (invariant 3).

**Non-coverage / slice 3:** the end-to-end **binary** gate (drive the built binary through enough
turns to fold twice against a live gateway) needs a **populated** store: the write seam that fills it
is a later slice (#221 thread tier / #225 file sink), and the dense (async `/v1/embeddings`) tier is
not carried by the synchronous `RecallDeps` seam. Until then the shipped binary's fold stays off by
invariant 3, and the behavioural bound is evidenced at the loop level over the real `Agent` +
`jack-context` estimator with an injected recall.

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

# Provenance — dynmem — the request-virtualization (fold) policy

**Ported from the operator's own code, not from the running reference.** The source is the staged
operator-authored `dynmem/requestVirtualize.ts` ( `<tools root>/jack-port-staging/beast-sage-ts/`,
`MANIFEST.md` first). It is operator-authored throughout and **not vendor-forked**, so Jack's
clean-room discipline is not engaged; there is no reference observation to pin.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-17 | **Virtualize only above the budget, so short sessions are byte-identical.** `should_virtualize(history, budget)` is `false` until `history > budget`; a non-positive budget disables the fold. Shipped budget `DEFAULT_BUDGET = 16_000` (the operator's `BEAST_SAGE_SHARPSHOOTER_BUDGET`, 2x the tail cap). | Ported from `requestVirtualize.ts::shouldVirtualize`; graded by `virtualize::tests::short_sessions_are_byte_identical`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-17 | **Bounded verbatim tail.** `split_tail(messages, keep_tail)` keeps the last `keep_tail` items verbatim (count clamped to `[0, len]`); `older` is what the fold may replace. Shipped tail `DEFAULT_TAIL = 16`. | Ported from `requestVirtualize.ts::splitTail`; graded by `virtualize::tests::split_tail_keeps_the_last_n_verbatim_and_clamps`. | — | — (unit fixtures) |
| 2026-10-17 | **Decisions outrank transcript; dedupe by id; cap the merge.** `combine_recall(decisions, transcript, cap)` concatenates decisions first, then transcript, drops an id already seen (so a promoted decision is not also its transcript chunk), and stops at `cap` (`DEFAULT_CAP = 8`; `transcript_k = 6`, `decisions_k = 4`). | Ported from `requestVirtualize.ts::combineRecall`; graded by `virtualize::tests::combine_puts_decisions_first_and_dedupes_by_id` and `combine_caps_the_merged_list`. | — | — (unit fixtures) |
| 2026-10-17 | **Recall is fail-open and network-free at the policy layer.** `recall_for_request(cues, deps, opts)` takes a `RecallDeps` trait (embed / search / decisions); a blank cue returns empty, an unavailable embedding still returns the decisions tier, and an empty result obliges the caller to **keep the full history** (invariant 3), never send a crippled request. | Ported from `requestVirtualize.ts::recallForRequest` (the `VirtualizeDeps` injection); graded by `virtualize::tests::recall_for_request_is_empty_on_a_blank_cue` and `..._still_returns_decisions_when_embedding_is_unavailable`. | — | — (unit fixtures with a stub `RecallDeps`) |
| 2026-10-18 | **Tool-pair-safe split with final-user-turn retention.** `split_tail_safe(messages, keep_tail)` moves the naive count cut **left** until no `tool_result` in the tail is orphaned from its matching `tool_use` (matched by id), and until the final user-role item stays in the tail; `older` is what the fold may replace. The generic `split_tail<T>` is kept for the existing tests. | Ported from `virtualizeWiring.ts::maybeVirtualize` + `requestVirtualize.ts::splitTail`, hardened per issue #220; graded by `virtualize::tests::split_tail_safe_moves_a_cut_landing_between_tool_use_and_result` and `..._retains_the_final_user_turn`. | — | — (unit fixtures) |
| 2026-10-18 | **Cue survives the fold.** `resolve_cue` (`last_user_text` first, else the per-thread cue cache) is the fix that stops the fold destroying its own cue: after `[attachment, ...tail]` the tail is pure tool traffic with no text-bearing user message, so without the fallback the next turn fails open (FOLD, FOLD, then 10x FAILOPEN no-cue). | Ported from `virtualizeWiring.ts::lastUserText` + the `resolveCue` fallback (claude-local !187); graded by `virtualize::tests::resolve_cue_prefers_fresh_user_text_then_the_cache` and `fold_twice_keeps_the_cue_alive_zero_failopen`. | — | — (unit fixtures) |
| 2026-10-18 | **Stable prefix reused verbatim.** `fold_history` composes `[stable_prefix, ...tail]`; `FoldCache` holds the one attachment built at the last fold (keyed by thread) and reuses it **verbatim** between folds, ignoring a freshly built `prefix`. Below the budget, with no cue, or with nothing to replace `older` (invariant 3) it returns the history unchanged. | Ported from `virtualizeWiring.ts::maybeVirtualize` (the `relevant_memories` attachment shape); graded by `virtualize::tests::fold_twice_keeps_the_cue_alive_zero_failopen`, `fold_is_byte_identical_below_budget`, and `fold_keeps_full_history_when_recall_is_empty_invariant_3`. | — | — (unit fixtures) |
| 2026-10-18 | **Thread attribution by construction.** `ThreadKey` carries the session id **and** the agent id; `fold_history` refuses a non-main thread (`FoldRefusal::NonMainThread`) and every `FoldCache` accessor/mutator refuses a non-main thread, so an Agent-tool sub-agent or agent-type hook sharing the session id never folds and never touches the caches. | Issue #220 contract invariant (operator, claude-local !187); graded by `virtualize::tests::fold_refuses_a_non_main_thread_by_construction`, `fold_cache_refuses_a_non_main_thread`, and `thread_key_carries_the_agent_id_and_shares_the_session_id`. | — | — (unit fixtures) |
| 2026-10-18 | **The provider adapter is feature-gated.** `impl HistoryItem for jack_provider::Message` lives behind the default-off `provider-msg` feature, so the fold core stays independent of the concrete message type by default; a consumer enables it. | Jack's own design (issue #220: the trait must live in `jack-dynmem`, the impl on the real `Message`); graded by `virtualize::tests::provider_msg::real_message_adapts_to_history_item` and `jack-core/tests/dynmem_fold_message.rs`. | — | — (unit + integration fixtures) |

**Fold core (2026-10-18, first slice of the incremental fold):** the thread-attribution types
(`ThreadKey`), the tool-pair-safe split (`split_tail_safe`), the per-thread caches (`FoldCache`), the
cue resolver (`resolve_cue`) and the composition (`fold_history`, `FoldOutcome`) now exist in
`crates/jack-dynmem/src/virtualize.rs`, with the `HistoryItem` trait abstracting the message type and
a default-off `provider-msg` adapter for the real `jack_provider::Message`. This slice is **pure and
unwired** — nothing calls it from the live path.

**Non-coverage:** the **live wiring** is still the next increment — the two seams in
`crates/jack-core/src/agent.rs` (`maybeVirtualize` at the `Request` build; `recordTurnsToStore` at
end-of-iteration), the token estimator call into `fold_history`, the store/pin write guards, and the
behavioural gate (drive the built binary through enough turns to fold twice, sent-token series
bounded instead of monotone) are **slice 2**. The decisions tier also needs a signed SAGE
memory-write route Jack does not yet have. Virtualization remains **default-off**.

# Provenance — dynmem — the embedding client + transcript vector store

**Ported from the operator's own code, not from the running reference.** The source is the staged
operator-authored `dynMem/` ( `<tools root>/jack-port-staging/beast-sage-ts/`,
`MANIFEST.md` first). It is operator-authored throughout and **not vendor-forked**, so Jack's
clean-room discipline is not engaged; there is no reference observation to pin. The knobs and the
degradation behaviour follow the operator's **2026-10-14 ruling** (see below), which supersedes the
older #108 "fail loudly" wording for the embedding tier.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-14 | **The embedding client reads Jack's OWN knobs** `JACK_EMBED_URL` / `JACK_EMBED_MODEL` through `jack_config::env_first_set` — never a vendor-shared or tool-shared name (#153 class 2; #207 is the defect that rule prevents). There is **no baked-in endpoint**; an unset knob means "no embedding tier". Request: OpenAI-compatible `POST /v1/embeddings` `{model, input:[...]}` → `data[].embedding` (a 1536-dim `gte-Qwen2-1.5B-instruct` in the operator's deployment). | Operator ruling 2026-10-14; knobs added to `jack_config` alongside `BASE_URL_KEYS` etc. Graded by `embed::tests::*` (`config_requires_both_knobs_and_reads_jack_names` asserts the `JACK_EMBED_*` names and that a missing knob ⇒ absent; `decode_reads_data_embeddings_and_rejects_bad_shapes`). | `docs/spec/beast/sage-client.md` §2.4 (embedding dependency) | — (unit fixtures in the test module) |
| 2026-10-14 | **Fail-open, deliberately.** Absent config, unreachable endpoint, a non-2xx, a timeout, an empty response, or a count mismatch all return `None`; the tier **degrades to token-overlap scoring**, it never fails the turn. `vector::search` takes `query_vec: Option<&[f32]>` and, when `None`, ranks by the sparse BM25 signal alone — the degradation is asserted, not assumed. | Operator ruling 2026-10-14 ("absent or unreachable ⇒ fail open to token-overlap scoring, never a failed turn"). Graded by `vector::tests::search_with_no_embedding_degrades_to_token_overlap` and `embed::tests::without_live_transport_embedding_is_absent_and_fail_open`. | `docs/spec/beast/sage-client.md` §2.4 | — (unit fixtures) |
| 2026-10-14 | **The transcript vector store is embedding-agnostic.** Chunks persist as JSONL (`{id,text,vec,meta}`), load into memory, dedupe by id, and a **corrupt line is skipped, never thrown**. Search fuses the dense (cosine) ranking with the sparse (BM25) ranking by RRF; params `k0=60`, BM25 `k1=1.5`/`b=0.75`. | Ported from `vectorStore.ts` + `hybridRecall.ts`; graded against **fixture vectors** (`vector::tests::*` — open/create/dedupe, corrupt-line skip, fused search, and the BM25-only degrade). No network. | — (operator-authored port) | — (unit fixtures with fake vectors) |

**Non-coverage:** does not wire the store into the loop, does not port the vectorization driver
(`requestVirtualize`), the decisions tier, or the judge. Virtualization ships **default-off**; this
crate is the transcript tier's storage-and-ranking half and its fail-open floor.

