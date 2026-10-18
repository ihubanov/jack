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

