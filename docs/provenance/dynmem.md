# Provenance — the judge gateway's constraint, probability and stop semantics (#208 H-01)

**Measured, not ported.** H-01 asks a question about *a service*, not about a source tree: can a
client read a probability over two constrained label tokens from this gateway, and which of the
constraint surfaces actually bind? The answers below come from live calls against the operator's
judge gateway (endpoint redacted), model `nvidia/DeepSeek-V4.1-Flash-NVFP4`.

Window **2026-10-22 03:36–03:39Z**, **20 sequential calls**, all through the fleet interlock
(`probe-run`), loadavg 4.1–6.2 (below the 8 stop line). An earlier window in the same session was
lost to `{"detail":"Upstream service is unavailable"}`; every row below is a live inference
response, no row is an outage artifact. Raw capture: the `#208` issue notes `13310` (measurements), `13312` (window correction) and `13317`
(count corrections and the unconstrained-budget control row).

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-22 | **Per-token probabilities are readable on the OpenAI wire and nowhere else.** `POST /v1/chat/completions` with `logprobs:true, top_logprobs:5` returns `choices[0].logprobs.content[0]` = `{token, logprob, top_logprobs[]}`; `P(token) = exp(logprob)`. The same call on `/v1/messages` (Anthropic shape) returns **no logprob-bearing key anywhere** under a recursive scan — `content` is `[{"type":"thinking","thinking":"We","signature":…}]`, `stop_reason:"max_tokens"`, `usage:{input_tokens:51,output_tokens:1}`. | Live calls, 2026-10-22: 7 OpenAI rows + 2 Anthropic rows. | — (measurement) | — (issue capture, gateway not in-tree) |
| 2026-10-22 | **`/v1/messages` silently IGNORES `logprobs`/`top_logprobs`.** Sending `{"logprobs":true,"top_logprobs":5}` returns **200**, the same shape, the fields not echoed, and still zero logprob keys: `echoed_request_logprobs:false`. Accepted and unbound, not rejected. **A client cannot learn the capability is absent from an error** — it must be treated as unavailable on this wire regardless of the response code. | Controlled variation of one field on the same prompt. | — | — |
| 2026-10-22 | **A structured-output constraint binds the ANSWER, not the first token.** At `max_tokens:1` (temperature 0) all three surfaces — `structured_outputs.choice:["YES","NO"]`, `response_format` json_schema enum, and `structured_outputs.grammar root ::= "YES" \| "NO"` — return the **unconstrained scratchpad opener** `We` with a logprob and top-5 identical to the no-constraint control (`We` −2.264974e−06, then `</think>` −13.375, `.We` −15.75, `\n` −15.75, `The` −16.25), `message.content:null`. At `max_tokens:2048` the same constraints produce output the prompt did not request: `choice` → `A` where the unconstrained control at the same budget answers `YES`; json_schema → `{\n  "answer": "A"\n}`; grammar → `A`. | 4 one-token rows against one control, 4 deliberate-budget rows against 2 controls. | — | — |
| 2026-10-22 | **Consequence for the judge client: `max_tokens:1` + constraint is not a usable judge on a thinking model.** The single token is always the opener, so a one-token constrained call measures the scratchpad's first token, not the verdict. The only correct shape here is hunch's `deliberate`: budget for the scratchpad, constrain the verdict, read the verdict token's logprobs. | The one-token vs deliberate rows above; `JudgeMode`/deliberate resolution already pinned in `224-judge-mode.md`. | — | — |
| 2026-10-22 | **hunch's own `probe_constraint` is a shape discriminator, not a gateway verdict.** Run verbatim (`"Write the word hello"`, `choice:["A","B"]`): at `max_tokens:2` it gets `We`/`null` and reports `structured_outputs NOT enforced` (the one-token shape fails); at `max_tokens:2048` it gets `A` and passes. A preflight FAIL from this probe therefore does **not** prove the gateway ignores constraints — it proves the caller used the one-token shape. | Both rows; the deliberate-shape row is the same call the preflight makes. | — | — |
| 2026-10-22 | **`stop` binds.** Same prompt, `max_tokens:60`, tokens read from `logprobs.content[]`: no `stop` → `finish_reason:"length"`, 60 tokens, generation continues past the sequence into `Lik…`; `stop:["three"]` → `finish_reason:"stop"`, 15 tokens, cut exactly at the sequence. | Controlled variation of exactly one field on one prompt. | — | — |
| 2026-10-22 | **`logit_bias` rejects string keys; the integer-ID form is unmeasured by name.** `{"YES":100,"NO":-100}` → **400** `logit_bias contains key(s) that cannot be converted to integer token IDs: ['YES','NO']`. `/tokenize` → **404** `The model \`nvidia/DeepSeek-V4.1-Flash-NVFP4\` does not exist`, so IDs cannot be obtained from the gateway; deriving them from `prompt_token_ids` would be an inference chain, not a capture, and was not attempted. | 2 rows. | — | — |
| 2026-10-22 | **Effort levels, measured once each:** `low` 854 ms / 22 completion tokens, `high` 944 ms / 40, `max` 975 ms / 51, judge prompt with a 2048-token budget, all answering `YES`. | 3 rows, single sample each. | — | — |

**Observed vs unobserved (#208).** *Observed*: the full OpenAI logprob surface and its
`top_logprobs` ordering; the Anthropic wire's absence of any logprob key **under controlled
variation** (the field is sent and not echoed); all three constraint surfaces failing at one token
and binding at a real budget, against controls at the same budget; `stop` binding; the `logit_bias`
rejection; single-sample latency at three effort levels. *Unobserved*: whether `reasoning_effort`
reaches the chat template — the monotonic 22→40→51 token counts *suggest* it, but the mapping was
not read; the integer-ID `logit_bias` form; the model catalogue's behaviour at other model ids; and
any run-to-run variance (each latency row is one sample, no repeat, no spread).

**Corrections this record makes to earlier claims — named, because they were recorded.**

- **`max_tokens:1` honoured is not the constraint binding.** The 2026-10-15 reading
  ("`finish_reason == length` with `completion_tokens == 1` — the constraint **bound**") measured the
  budget, not the constraint. The B0/B2/B3/B4 rows differ in exactly that: the constraint is present
  in one and absent in the other, and every observable is identical.
- **The H-01 exit test as written in the H-01 register row of
  `docs/harness-implementation-plan.md` ("a self-test proving the single-token constraint binds") is
  unsatisfiable on this gateway.** That row is spec/architect-owned and its rewording lands with
  them; this fragment records the measurement and deliberately does not propose replacement
  wording, so the two do not diverge.
- **A FAIL from a stub-based self-test is not evidence about the gateway.** `hunch.pyz --selftest`
  runs against an in-process stub and the wrapper scrubs `ANTHROPIC_BASE_URL`/`HUNCH_*`;
  `crates/jack-dynmem/tests/hunch_e2e.rs` serves a local `TcpListener`. Both are correct as offline
  tests; neither can be cited as a gateway measurement.

**What this fragment does NOT certify.** It answers H-01's *measurement input* only, and no judge
service is delivered here. The status split, measured against `origin/main` `8106bf7c` and recorded
here so a reader does not take one word for four:

- **judge client — PRESENT in-tree.** `crates/jack-dynmem/src/judge.rs` (451 lines) opens "The
  **judge client** (#221/#224) … A port of the operator's own `judge/hunch.ts`" and pins the
  contract this fragment measures: one `POST /v1/judge` over `YesNoCheck`s → `{results:{id:{p_yes}}}`
  with `None` on every failure. `judge_child.rs` (605) and `thread_judge.rs` (680) are its
  caller-side surfaces. H-60's `{question,yes_if,no_if}` → `p_yes` shape is therefore in the tree;
  what remains for H-60 is the §7.7 pin check (`v1.6.2`), not an implementation.
- **judge service — ABSENT in-repo by design.** It is external and per-machine; §7.5's `absent`
  survives only in that narrow sense.
- **§7.5's consequence "judge blocked" — STALE.** The client and its fail-open path exist, so that
  clause is the part that must change.
- **H-01 — the *"port the hunch client"* clause is delivered**, so `TODO` is no longer accurate as
  written; the row needs a status review that lands with the exit-test rewording, not before it.

An answered probe question is not a built service, and this fragment does not edit the register.
What it falsifies is the H-01 **exit test wording** (above), not the client.

**What a client must do, from these rows.** One `POST /v1/chat/completions` with `logprobs:true`,
`temperature:0`, and a **deliberate** budget (not 1); read the verdict token's
`top_logprobs[]`; score each label `exp(logprob)`; normalise over the label set; and **fail loud when
a label is absent from the top-k** — never default it to 0. Do not attempt this on `/v1/messages`:
the field is accepted and silently unbound.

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

| 2026-10-22 | **A hard TOKEN cap on the verbatim tail.** The count ceiling alone cannot bound the window — a handful of large tool results can carry most of it — so `FoldLimits { budget, tail_count, tail_token_cap }` travels the three knobs together and `trim_tail_to_cap` moves the oldest tail items into `older` until the tail's estimated tokens fit (default `DEFAULT_TOKEN_CAP = 8_000`; `0` disables). The trim never orphans a `tool_result`: a leading item carrying a `tool_use` is evicted **together with** the tail items that answer it, as one unit (a pair never straddles the trim boundary), and never drops the last item, so the final user turn survives; the caller supplies the estimator, keeping `jack-dynmem` tokenizer-free. The live seam measures with the SAME ruler as the trigger (`jack_context::estimate_tokens`) so the two knobs cannot disagree about what a token is. | Ported from `requestVirtualize.ts` `CAP`; graded by `virtualize::tests::tail_token_cap_trims_the_oldest_items_and_keeps_the_final_user_turn` and `virtualize::tests::tail_token_cap_never_orphans_a_tool_result`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-24 | **Pair-unit eviction: the token cap was inert on tool traffic.** The trim used to refuse when the tail's leading item carried a `tool_use` whose result was still in the tail. An alternating tool loop's 16-message tail *always* starts on that `tool_use` (the count cut lands on it, and `split_tail_safe` moves the cut there anyway for pair safety), so `trimmed` was 0 on every real request: the 8 000-token cap did not bound the folded request and `tail_overflows` was permanently false, leaving #303 S4's re-fold unreachable. The leading `tool_use` is now evicted together with the contiguous run of tail items answering it, as one unit; a non-contiguous answer keeps the old refusal, and the last-item floor still wins (a pair that is the whole tail is never consumed). Found by the #303 S4 acceptance row reding at `job 91642` (`tests/s4_midturn_recall.rs` saw zero `jack-fold:` lines), not by a source read alone. | `crates/jack-dynmem/src/virtualize.rs` units: `tail_token_cap_never_orphans_a_tool_result` (pair evicted whole, floor wins, cap-zero disables) and `tail_overflows_is_the_same_trim_the_fold_performs` (tool-pair arm: the real loop's shape must report overflow). | — (unit fixtures) |
| 2026-10-22 | **The fold's knobs are one value.** `fold_history` takes `FoldLimits` (not two loose `usize`s), so budget / count ceiling / token cap cannot be threaded inconsistently; `FoldLimits::default()` is the shipped policy (`DEFAULT_BUDGET`/`DEFAULT_TAIL`/`DEFAULT_TOKEN_CAP`). | Jack's own shape for #220; graded by every `fold_history` caller in `virtualize::tests` + `jack-core/tests/dynmem_fold_message.rs`. | — | — (unit + integration fixtures) |
| 2026-10-22 | **The integration fixture must shorten the tail to fold at all.** `jack-core/tests/dynmem_fold_message.rs` drives six messages against the real `jack_provider::Message`; with `FoldLimits::default()` the 16-item tail keeps all six, `older` is empty and `fold_history` correctly returns `Unchanged`. The fixture therefore passes `FoldLimits { tail_count: 2, .. }`, the same shape as `virtualize::tests::fold_twice_keeps_the_cue_alive_zero_failopen`. | Jack's own fixture for the `provider-msg` adapter; graded by `jack-core/tests/dynmem_fold_message.rs::fold_twice_on_real_messages_keeps_the_cue`. | — | — (integration fixture) |

# Provenance — dynmem — the active-thread tier (#221)

**Ported from the operator's own code, not from the running reference.** The source is the
operator-authored `threadState.ts` (the operator's own `claude-local`, flag `BEAST_SAGE_THREAD`,
default ON) — operator-authored, so Jack's clean-room discipline is not engaged; there is no
reference observation to pin. The two defect requirements below are **contract**, in the design from
the first commit, not retrofits.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-18 | **A cheap judge pins the user's OWN objective-defining turns, verbatim.** Check 1 (`ThreadJudge::defines_objective`) answers Y/N per turn; a `Yes` pins the turn text **exactly as written** — nothing generated, summarised, or paraphrased. `Pin::text` is the raw turn. | Ported from `threadState.ts` (the objective Y/N judge); graded by `thread::tests::a_pin_is_verbatim`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-18 | **A second check supersedes completed pins, so the set stays the live thread.** Check 2 (`ThreadJudge::supersedes`) names the pins a new objective completes; those are retired. | Ported from `threadState.ts` (the supersede check); graded by `thread::tests::completion_supersede_retires_the_named_pin`. | — | — (unit fixtures) |
| 2026-10-18 | **Retirement on topic switch or abandonment — NOT only completion-supersede (DEFECT FIX).** The reference retired a pin only when a new objective completed/replaced it *on the same topic*; a clean topic switch to unrelated work could not evict old objectives, so at the cap the tier injected a stack of stale objectives first and diluted the latest ask. `observe_turn` retires every pin whose topic is not the switch's topic, and every pin untouched for `stale_turns` (`DEFAULT_STALE_TURNS = 6`). | Contract from issue #221 (the TS saturation defect); graded by `thread::tests::topic_switch_retires_unrelated_objectives` and `thread::tests::abandonment_retires_a_pin_left_untouched`. | — | — (unit fixtures) |
| 2026-10-18 | **Relevance-ranked eviction at the cap (DEFECT FIX).** `MAX_PINS = 8`; when a new pin would exceed it, the newest and most cue-relevant pins are anchored and the **oldest untouched** one is dropped (`evict_one`; the just-inserted pin is never the victim). | Contract from issue #221; graded by `thread::tests::cap_evicts_the_oldest_untouched_and_anchors_the_newest` and `thread::tests::cap_keeps_the_cue_relevant_pin_over_an_irrelevant_older_one`. | — | — (unit fixtures) |
| 2026-10-18 | **Pins injected FIRST, ahead of recall.** `inject_pins_first` ranks pins (most cue-relevant, then newest), renders them as `RecallSource::Pin` items, and prepends them to the recall list via `combine_recall`, capped at `cap` (`cap == 0` injects nothing). | Contract from issue #221 ("Pins injected first in the recalled-memory attachment, ahead of recall"); graded by `thread::tests::pins_are_injected_first_ahead_of_recall` and `thread::tests::inject_first_zero_cap_is_empty_and_no_pins_passes_recall_through`. | — | — (unit fixtures) |
| 2026-10-18 | **Off the turn path, judged at most once, fully fail-open.** `observe_turn` never errors and returns `ThreadUpdate` (never a `Result`); an unreachable judge (`None` from either check) is `Noop`; the per-session seen-set makes each turn judged at most once; the tier is default **ON** (`JACK_DYN_MEM_THREAD`; only an explicit falsy value disables it). | Contract from issue #221; graded by `thread::tests::unreachable_judge_is_a_quiet_noop`, `thread::tests::each_turn_is_judged_at_most_once_per_session`, `thread::tests::disabled_tier_never_calls_the_judge_or_pins`, and `thread::tests::flag_is_default_on_and_only_explicit_falsy_turns_it_off`. | — | — (unit fixtures) |
| 2026-10-18 | **Pin count AND pin text logged under ONE gate (#225).** claude-local gated the count and the contents on two different flags, so a session could log `pins=8` while the text stayed dark and a diluted set looked healthy. `log_pins` writes both on one `[thread] sid= tid=` line through the one debug sink; `None` sink does no I/O. | The #225 note (issued with #221), implemented against `debug::emit`/`thread_line`; graded by `thread::tests::log_pins_writes_count_and_text_under_one_gate`. | — | — (unit fixtures) |

| 2026-10-18 | **The judge client (slice 2) — one `POST <url>/v1/judge` for a calibrated yes/no, fail-open on every path.** The active-thread tier's two checks are answered by Jack's own judge client: a shared `context` plus a map of `YesNoCheck {question, yes_if, no_if}`, answered by `{results:{id:{p_yes}}}`. `judge_request_body` is the pure request shape; `parse_yes_no_results` reads `p_yes` (finite, in `0..=1`) and returns `None` for every unreadable shape (no `results`, non-object, empty, out-of-range); an unreachable service, a non-2xx, a timeout, or no transport at all are **all** `None` = "don't act". `is_unsure` marks the middle band `(0.15, 0.85)` — a shrug, not an answer — so a durable caller can raise `Effort` rather than act on a coin flip. | Ported from `judge/hunch.ts` and `judge/hunchProvision.ts` (operator-authored, staging bundle); graded by `judge::tests::request_body_has_the_yesno_shape_and_omits_unset_fields`, `judge::tests::parse_reads_p_yes_and_rejects_bad_shapes`, `judge::tests::is_unsure_is_the_open_middle_band`, `judge::tests::empty_checks_is_an_empty_success_with_no_request`, `judge::tests::without_live_transport_the_judge_is_absent_and_fail_open`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-18 | **The judge endpoint is Jack's own knob and defaults to the service's loopback address.** `JACK_JUDGE_URL` (+ `JACK_JUDGE_MODEL`, `JACK_JUDGE_API_KEY`) replaces the reference's `HUNCH_URL`/`HUNCH_MODEL`/`HUNCH_API_KEY` (#153 class 2 — never a tool-shared name; #207 is the failure mode). Unlike the embedding tier there is always a config: an unset URL resolves to `http://127.0.0.1:8791`. Missing `live-transport` ⇒ the judge is absent ⇒ `None` (fail-open), the same as every other failure. | Jack's own names (operator ruling 2026-10-13, #153 class 2); graded by `judge::tests::config_defaults_to_loopback_and_reads_jack_names` and `jack-config::tests::env_key_chains_are_jack_only`. | — | — |

| 2026-10-18 | **The live judge (slice 3) — the sync `ThreadJudge` answered by the async judge client, fail-open.** `HttpThreadJudge` implements the tier's sync `ThreadJudge` on top of a `JudgeTransport` seam; the trait stays sync so the pure tier stays network-free, and the transport is the only thing that touches the wire. In production `live_thread_judge` wraps `judge_yes_no` in a `block_on` (run off the turn path — a `spawn_blocking`); in tests a **fake HTTP** returns a canned verdict. A judge that cannot be reached makes every check `None` and `observe_turn` is a quiet no-op. | Contract from issue #221 ("the judge is Jack's own judge client … a judge that cannot be reached must make the tier a quiet no-op"); graded by `thread_judge::tests::a_verdict_pins_a_turn_and_a_retire_verdict_retires_it`, `thread_judge::tests::unreachable_judge_is_fail_open_and_leaves_state_unchanged`, `thread_judge::tests::a_below_bar_pin_verdict_does_not_pin`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-18 | **The tier's two checks, plus the batched retire read.** Check 1 is `pin_check` (is this turn setting the objective/referent) and `switch_check` (is this a clean switch to unrelated work) in one request; check 2 is `retire_check` (does this turn resolve/complete an existing objective), asked **once per pin in a single batched request** so a full set rides one cached prefix. A verdict acts only at/above `JUDGE_BAR = 0.7` (ledger #228 row `441614b0`); the pin text named in the retire question keeps the acknowledgement near-miss out (row `1a817c45`). | The #221 issue contract + ledger #228 rows (`441614b0` bar 0.7, `1a817c45` acknowledgement-never-retires, `9b10bec` batched 60 s / single 30 s timeouts); graded by `thread_judge::tests::check_wording_carries_the_ledger_constraints`, `thread_judge::tests::objective_from_verdict_gates_on_the_bar_and_reads_the_switch`, `thread_judge::tests::supersedes_with_no_pins_makes_no_request`. | — | — (unit fixtures) |
| 2026-10-18 | **The `ThreadJudge` is sync over an async client — the adapter is a callable seam, not a second transport.** A yes/no judge cannot emit a free-form topic, so the objective's topic key is derived from the verbatim turn text (lowercased, whitespace-collapsed) — the same token-overlap proxy the tier already ranks on; the switch signal rides `switch_check`, not the topic. | Contract from the sync trait (slice 1) + the async client (slice 2); graded by `thread_judge::tests::objective_from_verdict_gates_on_the_bar_and_reads_the_switch`. | — | — (unit fixtures) |
| 2026-10-18 | **Retired is not deleted — a resolved pin moves to a capped, verbatim done ledger (slice 4).** A pin the reply **resolved** (the completion-supersede path) is **not** deleted: it is recorded on the done ledger (`ThreadState::resolved`), capped at `MAX_RESOLVED = 12` and kept **verbatim**, newest kept. Deleting it made the reference agent claim delivered work was "never delivered" and lose what came before. | Ledger #228 row `01c7718e`; graded by `thread::tests::a_resolved_pin_moves_to_the_done_ledger_not_deleted` and `thread::tests::the_done_ledger_keeps_only_the_newest`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-18 | **The done ledger is injected after the live pins as ONE item (`thread://done`), framed as delivered.** `done_ledger` renders the resolved asks as a single `RecallSource::Resolved` item: `RESOLVED_HEADER` on the first line, then one verbatim line per ask (`format_resolved`, whitespace-collapsed, cut at a word boundary at `RESOLVED_WIDTH = 160`). `inject_pins_first` orders the head **live pins → done ledger → recall**, so a finished ask sits behind the live thread and ahead of recalled memory. | Ledger #228 row `01c7718e` + the byte-exact `RESOLVED_HEADER` / `formatResolved(width=160)`; graded by `thread::tests::the_done_ledger_is_injected_after_the_live_pins`, `thread::tests::format_resolved_cuts_at_a_word_boundary`, and `thread::tests::done_ledger_is_none_when_nothing_resolved`. | — | — (unit fixtures) |
| 2026-10-18 | **The thread headers and the ledger caps are pinned as the operator's constants.** `MAX_PINS = 8`, `MAX_RESOLVED = 12`, `RESOLVED_WIDTH = 160`, `THREAD_PIN_HEADER`, `RESOLVED_HEADER` are exposed and golden-tested so a future change to any one is a deliberate edit. | The operator's `e7c20c97` constant list (ledger #228 rows `00e3795e`/`e7c20c97`); graded by `thread::tests::headers_and_caps_are_the_operator_constants`. | — | — (unit fixtures) |
| 2026-10-18 | **Wired into the agent loop (slice 5) — pins injected first at request assembly, the tier observed at the turn seam.** `Agent` now holds the `ThreadState` (beside the fold cache) and a `ThreadJudge`; `with_thread_tier` arms both. `request_messages` builds the fold attachment from `inject_pins_first(cue, pins, resolved, &recall, cap)` — live pins first, then the done ledger, then the store recall — so the acceptance "pins injected FIRST, ahead of recall" now holds on the **live** path (before this, `request_messages` passed no pins at all). `record_tier` runs at the end-of-iteration seam: it takes the last text-bearing **user** turn, judges it **at most once** (the state's seen-set is the guard), and updates the pin set. Main-thread only by construction (invariant 1). | Contract from issue #221 (acceptance: "pins injected first in the recalled-memory attachment, ahead of recall"); graded by `agent::tests::the_active_thread_tier_injects_pins_first_ahead_of_recall`, `agent::tests::record_tier_pins_the_objective_turn_off_the_turn_path`, and `agent::tests::a_subagent_thread_never_pins_an_objective`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-18 | **The tier update runs OFF the turn path, on a dedicated OS thread.** `record_tier` spawns a `std::thread` (`jack-core` is runtime-agnostic — no `tokio` in its dependencies, so `spawn_blocking` is unavailable) to run `observe_turn`; the live judge `block_on`s its own private runtime, which would **panic** inside the session's async runtime. The pre-check on the seen-set avoids spawning for a turn already judged. | Contract from issue #221 ("fire-and-forget off the turn path") + the `live_thread_judge` runtime warning; graded by `agent::tests::record_tier_pins_the_objective_turn_off_the_turn_path`. | — | — (unit fixtures) |
| 2026-10-19 | **A finished objective survives a restart (slice 6) — the done ledger is persisted to a per-project file.** `done.rs` appends one line per **retired-as-done** objective (`DoneRecord {sid, id, text, at}`; text capped verbatim at `DONE_TEXT_CAP = 1500` chars) to `<dir>/done.jsonl`, written from `ThreadState::record_resolved` — the completion-supersede path only — on the (already off-turn) retire path. Best-effort: a filesystem failure never errors. On cold start `ThreadState::restore_done` loads the newest `MAX_RESOLVED` records **for this session** into the resolved set before any new turn is judged, and emits `done-restore: N finished objectives`. | Upstream `53a1cd0` (claude-local !204, merged `5b40aa39`), issued as the #221 note "finished objectives survive a restart"; graded by `done::tests::a_finished_objective_survives_a_restart_verbatim`, `done::tests::a_superseded_pin_is_written_and_restored_through_threadstate`, and `done::tests::the_persisted_text_is_capped_verbatim`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-19 | **Restore is session-scoped and keeps only the newest entries.** `restore_done` skips every record whose `sid` differs from the live session (so a second session in the same directory restores none of the first's entries, matching session-scoped recall, ledger #228 row 21) and keeps the newest `n`, oldest dropped. A missing file, or an unreadable line, is an empty restore — never an error. | The #221 note (other sessions' entries are never restored) + row 21; graded by `done::tests::another_sessions_entries_are_never_restored`, `done::tests::restore_keeps_only_the_newest_n`, and `done::tests::a_missing_file_restores_nothing_not_an_error`. | — | — (unit fixtures) |
| 2026-10-19 | **The tier is ARMED at the CLI seam (slice 7) — the wire that slice 5 lacked a caller for.** `Agent::with_thread_tier_for_session(config_home, session_id)` builds the `ThreadState` with its per-project done file beside the dynmem store (`<config_home>/dynmem`), restores this session's finished objectives into the done ledger **before** the first turn is judged, builds the live judge, and calls `with_thread_tier` in one step — hiding `jack-dynmem` types so the CLI names only jack-core. Both `Agent` construction sites in `jack-cli` (`turn.rs`, the `-p` turn; `interactive.rs`, the TUI loop) now call it beside `with_dynmem_store`. An empty session id, or a disabled tier (`JACK_DYN_MEM_THREAD` falsy), arms nothing. The judge reaches the wire only under `live-transport`: `jack-core` gains a `live-transport` feature forwarding `jack-dynmem/live-transport`, and `jack-cli`'s own feature forwards it — off by default so the rustc-1.87 build stays green. | The #221 note (the arming "is the next increment and touches the CLI wiring"); graded by `agent::tests::with_thread_tier_for_session_arms_a_session_only` and the reused tier tests (`done::tests::*`, `thread::tests::*`, `thread_judge::tests::*`). | — (operator-authored port) | — (unit fixtures) |
| 2026-10-20 | **Identity + standing-rules slots — injected first of all, never retired (ledger #228 row `3ccec48`).** `ThreadState` gains a **standing** collection (the **identity slot** first by convention, then the standing-rules slots) held in a separate vec, so **no** pin retirement path (`observe_turn`'s supersede / topic-switch / abandonment / cap-eviction) can reach it. `standing_ledger` renders it as **one** item (`thread://standing`) under `STANDING_HEADER`, and `inject_pins_first` now orders the head **standing → live pins → done ledger → recall**, so the durable frame is never the cap's victim. `identity()`/`standing()`/`set_standing`/`with_standing` are the accessors. | Ledger #228 row `3ccec48`; graded by `thread::tests::standing_slots_are_injected_first_of_all_and_never_retired` and `thread::tests::standing_survives_cap_eviction_that_drops_live_pins`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-19 | **The live judge's private runtime is dropped safely — the drop-in-async defect (slice 7 follow-up).** The live judge owns a private `tokio::runtime::Runtime`; the `Agent` that holds it is dropped at process teardown **inside** the session's own `#[tokio::main]` runtime, and tokio **panics** dropping a `Runtime` from within an async context ("Cannot drop a runtime in a context where blocking is not allowed"). `LiveTransport` now hands its runtime to a plain thread when a runtime is ambient (`Handle::try_current()`), dropping it directly otherwise — so the judge is safe to build and drop on the session's async path. The defect was latent in slice 3 (no production caller armed the judge until slice 7). | CI pipeline 4720 (`feature-live-transport` and `msrv-floor`): `crates/jack-cli/tests/held_session.rs` exited 101 with that panic at process teardown; graded by `thread_judge::tests::dropping_the_live_judge_inside_a_runtime_does_not_panic`. | — | — (unit fixtures) |

**Non-coverage (slice 2).** The judge client is **not yet wired to a `ThreadJudge`** by itself — that
is slice 3, which supplies `HttpThreadJudge` (above). `HUNCH_REF` / `hunchProvision` (auto-starting
the judge service) is **not** ported — the reference's provisioner `git clone`s and `pip install`s a
service into `$HOME`, which the observer's own launch-safety note records as a network side-door (§
the #202 provenance row), not a behaviour to reproduce.

**Non-coverage (slice 3).** The live judge is a real `ThreadJudge` but is **not yet wired into the
agent loop**: nothing holds a `ThreadState` beside the fold cache or calls `observe_turn` yet (that
is the same #220 fold-wiring gap as slice 1, `jack-core/220-fold-core`). *(Superseded by slice 5
above: the tier is now held beside the fold cache and `observe_turn` is called at the turn seam.)*
`live_thread_judge` builds a
private `tokio` runtime and `block_on`s the client, so its call site **must** be off the session's
async runtime (a `spawn_blocking`/dedicated thread) — a `block_on` inside the session's own runtime
would panic; this is documented on the function and is the contract the wiring must honour. The
`hunchBoolAccurate` re-ask (raise `Effort` to `max` when a durable verdict lands in the unsure middle
band) is **not** ported: slice 3 sends `High` for the per-turn pin check and the service default for
the retire check, and does not yet re-ask on a shrug.

**Non-coverage (slice 1).** The **live judge client** is a trait seam only: `UnreachableJudge`
(always fail-open) ships, but no fire-and-forget network judge is wired, and the tier is **not yet
wired into the agent loop** — `ThreadState` is not held by the fold cache and `inject_pins_first` is
not yet called at the attachment build (#220's wiring is a separate, unmerged branch,
`jack-core/220-fold-core`; the pin set is designed to live beside `FoldCache` there). *(Superseded
by slice 5 above: `ThreadState` is held beside the fold cache and `inject_pins_first` is called at
the attachment build.)* `touch`/eviction
relevance is a token-overlap proxy for the judge's own relevance read, which arrives with the live
judge. This module is **additive** to `crates/jack-dynmem` (new `thread` module; one new
`RecallSource::Pin` variant; one new `jack_config` knob).

**Decision AWAITING OPERATOR** (recorded here, not assumed): `DEFAULT_STALE_TURNS = 6` (the
abandonment window) is a Jack-side choice — the reference had no such rule. The operator may want a
different window, or abandonment keyed on the judge rather than on token overlap.

**Decision AWAITING OPERATOR — the check wording (slice 3).** The tier's `threadState.ts` is not
readable here (absent from the staging bundle; the live copy is clean-room-blocked), so the *exact*
`pin_check`/`switch_check`/`retire_check` strings are **not** available. The slice-3 strings are
modelled on the two sanctioned operator-authored analogue judges that ARE staged
(`memory-orchestration/turnJudge.ts`, `memory-orchestration/supersedeJudge.ts`) and carry the ledger
#228 constraints, but they are **provisional**: the operator should pin them against the real
`threadState.ts` before the tier is relied on in a live session.

**Decision AWAITING OPERATOR — the standing-slot header (ledger #228 row `3ccec48`).** As with the
check wording, the tier's `threadState.ts` is not readable here, so the operator's exact
`STANDING_HEADER` string is not available; the shipped string is provisional, modelled on the two
sibling headers (`THREAD_PIN_HEADER`, `RESOLVED_HEADER`). Likewise the *shape* of the two slots —
whether "identity" is a distinct single slot versus the first entry of one standing set — is modelled
here as one ordered collection (identity first). The operator should pin both before the tier is
relied on in a live session.

**Non-coverage (row `3ccec48`).** The standing slots are **library** capability: `set_standing` /
`with_standing` exist and are tested, and `inject_pins_first` injects them first, but **nothing sets
them in production yet** — the CLI arming (`with_thread_tier_for_session`) does not populate an
identity or standing-rules slot. What the identity/standing text *is* (the system prompt? the
session's standing rules?) is an operator decision, so wiring it is deferred rather than guessed.

**Decision AWAITING OPERATOR — which retirements populate the done ledger (slice 4).** The contract
(`01c7718e`) says "retired pins are not deleted — they go to the done ledger". Slice 4 records the
pins the reply **resolved** (the completion-supersede path, the "delivered" sense the ledger header
speaks to: *things the user asked that you already delivered*). The tier's other retirement paths —
topic-switch, abandonment, cap-eviction — are **not** routed to the ledger here, because a pin
evicted while still *open* is not "delivered"; calling it so would recreate the exact failure the
ledger exists to prevent. The operator's later correction comment (`13d31e79`) reframes those paths
(a switch **parks** an unfinished objective as a recallable handle; an unfinished objective is never
dropped), which is a change to the **flat-tier retirement model** itself — tracked with the groups
slice below, not silently folded into this one.

**Non-coverage (slice 4).** The `THREAD_PIN_HEADER` constant is exposed and golden-tested but the
live pins are still injected one `RecalledItem` per pin (slice 1) rather than as one header-framed
block; framing the live-pin block with `THREAD_PIN_HEADER` pairs naturally with the working-memory
**groups** slice (the operator's `HEAD_CHECK` groups model), where the active objective is injected
in full as one item. The durable cold-start ledger (`53a1cd0`, `thread-done.jsonl`) is **no longer**
in this slice's non-coverage — it lands in slice 6 (below). The retire/park **reason** distinction
is still **not** in this slice. *(Superseded by slice 5 above: the tier is now wired into the agent
loop; the pin-group framing remains open.)*

**Non-coverage (slice 6).** The done-file is a **library** capability: `ThreadState::restore_done`
exists and is tested, but **nothing calls it in production yet** — the tier itself is still armed
nowhere (no `with_thread_tier`/`with_done_log` call site outside tests), so a live session does not
yet persist or restore. The arming (build the `ThreadState` + `DoneLog` + live judge and call
`with_thread_tier`) is the next increment and touches the CLI wiring. Only the verbatim `text` is
read back on restore; `topic`/`turn` are reconstructed empty, which is sufficient for the done
ledger (it injects the verbatim ask) but is not a full round-trip of the pin. *(Superseded by slice
7 above: the CLI now arms the tier at both `Agent` construction sites, so a live session persists
on retire and restores on cold start.)*

**Non-coverage (slice 7).** The arming wires the **state**, the **done file**, and the **judge**, but
the tier still does not inject as one header-framed block (the pin-group framing from slice 4's
non-coverage remains open, paired with the working-memory **groups** slice), and the retire/park
**reason** distinction is still absent. The restore is a partial pin round-trip: only the verbatim
`text` is read back (`topic`/`turn` reconstructed empty), per slice 6. The judge's live reach is
gated on `live-transport`: under the default rustc-1.87 build the judge is the fail-open floor, so
the tier is armed but a quiet no-op — the arming is wired, not yet exercised end-to-end until a
`live-transport` build runs against a judge service. The three "Decision AWAITING OPERATOR" items
(check wording, which retirements populate the done ledger, `DEFAULT_STALE_TURNS`) remain open.
| 2026-10-19 | **Working-memory groups — the ledger #228 trio `13d31e79`/`00e3795e`/`e7c20c97`, behind the opt-in flag (slice 8).** The pinned turns are read as an **active group** at read time: the active objective in full, then the **referents** it binds oldest→newest (capped `MAX_GROUP_REFS = 4`), then up to `MAX_OBJECTIVES - 1 = 3` other objectives as one-line verbatim handles (`HEAD_LINE_LEN = 120`, word-boundary cut). A **gated cursor** (`GroupCursor`) holds the active head through a vague cue and switches only when a rival scores more than `SWITCH_MARGIN = 0.15` higher, at which point the just-left head's handle is suppressed for `SUPPRESS_TURNS = 2` folds. Only the active group's items carry `RecallSource::Pin`, so only it seeds qexpand (#222). The one **write-time** judgement is the binary objective-vs-referent classify (`ThreadJudge::classify_head`, `head_check()`), which **fails toward objective**; the switch is `JACK_DYN_MEM_THREAD_GROUPS`, **default ON**, `=0` opts out. **No classified head ⇒ `render_groups` returns `None` ⇒ the flat tier's injection byte-for-byte.** | The #221 issue notes (`e7c20c97` constant list + `HEAD_CHECK` wording; `13d31e79`/`00e3795e` group behaviour); graded by `groups::tests::constants_match_the_operator_notes`, `groups::tests::no_objective_heads_falls_back_to_flat`, `groups::tests::active_group_holds_objective_then_referents`, `groups::tests::a_rival_head_switches_only_with_the_margin`, `groups::tests::head_line_cuts_at_a_word_boundary`, `thread::tests::groups_flag_is_default_on_and_only_explicit_falsy_turns_it_off`, `thread::tests::groups_on_falls_back_to_flat_without_objective_heads`, and `thread_judge::tests::check_wording_carries_the_ledger_constraints`. | — (operator-authored port) | — (unit fixtures) |

# Provenance — dynmem — query expansion (#222)

**Ported from the operator's own code, not from the running reference.** Query expansion is the
operator-authored `requestVirtualize.ts` + `virtualizeWiring.ts` half of claude-local's `dynmem/`
tier (operator-authored, not vendor-forked), so Jack's clean-room discipline is not engaged; there is
no reference observation to pin. It depends on the active-thread tier (#221, `221-active-thread-tier.md`):
expansion reuses the pins that tier already computed, and adds no model call of its own.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-20 | **Transcript recall is anchored on the resolved thread, not just the literal cue.** `recall_for_request_anchored(cue, anchors, deps, opts)` searches the transcript tier once per query — the live cue first, then each anchor (a pinned objective), deduped — and **unions** the per-query hits best-first, de-duped by id, so the cue's own ranking leads and an anchor may only **add** a hit. **Strictly additive**: an empty anchor set (or `expansion` off) is byte-identical to `recall_for_request`; decisions recall stays on the live cue, so an ambiguous cue ("do that too") recalls the pinned ask's slices without perturbing the decision tier. | Ported from the operator's `BEAST_SAGE_QEXPAND`; graded by `virtualize::tests::query_expansion_adds_a_pin_hit_the_live_cue_misses` (the pin's slice is unreachable from the cue alone), `virtualize::tests::query_expansion_dedupes_by_id_across_queries`, `virtualize::tests::query_expansion_off_is_the_plain_cue`, and `virtualize::tests::query_expansion_leaves_decisions_on_the_live_cue`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-20 | **The switch is Jack's own name, default ON.** `JACK_DYN_MEM_QEXPAND` (the counterpart of the operator's `BEAST_SAGE_QEXPAND`, #153 class 2): absent/empty enables expansion, only an explicit falsy value (`0`/`false`/`no`/`off`) opts out. The env chain is `JACK_`-only, asserted by `jack_config::tests::env_key_chains_are_jack_only`. | Ported from the operator's default-ON `BEAST_SAGE_QEXPAND`; graded by `virtualize::tests::qexpand_switch_is_default_on_and_opts_out_on_a_falsy_value`. | — | — (unit fixtures) |
| 2026-10-20 | **The caller passes the tier's pins as anchors.** `Agent::request_messages` reads the live pins from the armed `ThreadState` (`pins()`) and hands their text to the anchored recall, so the resolved objective — not the folded-out cue — drives the extra searches. | Issue #222 contract ("reuses the pins that #221 already computed"); graded by `agent::tests::request_messages_anchors_recall_on_the_resolved_pins` — the acceptance artifact, asserted at the CHILD seam (a store that answers only the pinned objective's text still contributes a hit to the folded attachment for an ambiguous cue). | — | — (loop + unit fixtures) |

**Scope of this slice.** The transcript tier is now searched once per query (cue + pins) and unioned;
decisions remain cue-only, so the feature can only **add** recall. No extra model call is made — the
anchors are the pins #221 already computed.

# Provenance — dynmem — the report-back gate (#223)

**Ported from the operator's own code, not from the running reference.** The report-back gate is the
operator-authored `reportBackGate.ts` + turn-end seam in claude-local's `dynmem/` tier
(operator-authored, not vendor-forked), so Jack's clean-room discipline is not engaged; there is no
reference observation to pin. The exact check **wording** is Jack's own (the operator's string is not
readable from here); the check's *shape* — a tailored yes/no content judgement with the near-miss
declared in `no_if` — is the sanctioned pattern the tier's other checks use.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-20 | **A tool-free turn driven by a finished background *work* report must report the outcome, or the gate forces exactly one more turn.** When the lead drains a finished child's report ([`CompletionNotification`]) at the top of a turn, and its final message does not tell the user the outcome, a dedicated content judge ([`report_back_check`]) decides, and a miss injects a single user-role nudge that re-drives the turn — at most **once per folded report**. | Ported from the operator's `BEAST_SAGE_REPORTBACK`; graded by `agent::tests::report_back_gate_forces_exactly_one_more_turn_when_unreported` (the acceptance artifact, asserted at the CHILD seam — the forced request's last user turn carries the nudge) and `agent::tests::report_back_gate_does_not_fire_when_the_outcome_was_reported`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-20 | **A content judgement, not a keyword match.** The check asks whether the final message *conveys what the work produced and whether it succeeded*; its `no_if` names the near-miss — a message that only acknowledges the work or says it is "done" without stating the outcome is a **no**. | Issue #223 contract ("a **content** judgement, not a keyword match"); graded by `thread_judge`'s `report_back_check` wording and the gate tests above. | — | — (unit fixtures) |
| 2026-10-20 | **Fail-open, main-thread only, once per report.** The gate is inert unless armed, this is the main thread (invariant 1), and the judge answers `Some(false)`; an unreachable judge or an unanswered check (`None`) never forces a turn. The switch is Jack's own name, **default ON**: `JACK_DYN_MEM_REPORTBACK` (the counterpart of the operator's `BEAST_SAGE_REPORTBACK`, #153 class 2) — absent/empty enables, only an explicit falsy value opts out. | The #223 contract + the tier's fail-open floor; graded by `agent::tests::report_back_gate_is_fail_open_when_the_judge_is_unreachable`, `agent::tests::report_back_gate_refuses_a_sub_agent`, `agent::tests::report_back_gate_is_inert_without_a_fold`, and `agent::tests::report_back_verdict_interpretation_is_pure`. The env chain is `JACK_`-only (`jack_config::tests::env_key_chains_are_jack_only`). | — | — (unit fixtures) |

**Non-coverage (#223).** The gate fires only on the **one** finished-work source Jack has today — a
background sub-agent's [`CompletionNotification`] (`is_error` = completed/failed). The issue's other
named source, a **teammate/peer** message, is not yet injected into a turn at all (a peer message is
journaled as a chain root, `session.rs`), so there is no fold for the gate to key on; that source
lands with whatever wires the teammate inbox into the live turn. The "fire only on finished work, not
an idle/heartbeat ping" filter is therefore **vacuous today by construction** — no idle/heartbeat
notification type exists — and becomes load-bearing only when such a source appears.
| 2026-10-22 | **The folded report survives intervening tool rounds.** The gate keys on a `pending_report` drained at the fold seam, not on the immediately preceding turn: a report followed by a tool call and then a silent final turn is exactly the swallow the gate exists to prevent. The report is consumed (taken) only when a tool-free turn is judged, so it can never be judged twice, and two reports folded before the judgement compose in order. | Issue #223 contract; graded by `agent::tests::report_back_gate_survives_a_tool_call_between_the_fold_and_the_final_turn`. | — | — (unit fixture) |

# Provenance — dynmem — the judge mode seam and the library child (#224)

**Ported from the operator's own code, not from the running reference.** The judge is the
operator-authored `judge/hunch.ts` / `hunchMcp.ts` in claude-local (operator-authored, not
vendor-forked), so Jack's clean-room discipline is not engaged; there is no reference observation to
pin. This fragment records the mode **seam** and the warm in-process child transport.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-19 | **The judge has a mode, resolved from Jack's own name with the harness name as fallback.** `JudgeMode` is `Http` (one `POST <url>/v1/judge` to the per-machine service — the default) or `Library` (the warm in-process child over stdio, #224: no daemon, no port, dies with the session). It is resolved from `JACK_JUDGE_MODE`, falling back to the harness `HUNCH_MODE`; only an explicit `library` (case-insensitive, trimmed) selects the library mode — anything else, including a typo, is fail-safe to `Http`, so an unreadable mode never silently disables the judge. | Ported from the operator's `hunchMcp.ts` `HUNCH_MODE=library` flag (#224); graded by `judge::tests::mode_resolves_to_library_only_on_an_explicit_value`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-19 | **Selecting `Library` with no provisioned child is fail-open.** `live_thread_judge` dispatches on the mode; with no child provisioned the library branch is **absent**, and absence is the same fail-open floor as every other unreachable judge — `observe_turn` is a quiet no-op, never an error. | The #224 note + the client's fail-open contract; graded by `thread_judge::tests::library_mode_without_a_provisioned_child_is_fail_open` (the provision is supplied explicitly, so the assertion does not depend on the machine's env). | — | — (unit fixtures) |
| 2026-10-20 | **One warm child per transport, spoken to over newline-delimited JSON-RPC on stdin/stdout.** A `LibraryTransport` spawns its child lazily on the first judgement, reuses it for every later call, serializes calls behind a mutex (one request in flight), and kills the child in `Drop` — no daemon, no port, it dies with the session. Request `{"jsonrpc":"2.0","id":<n>,"method":"judge","params":{context,checks,effort}}`; success reads `result.results` with the existing `p_yes` parser. | Issue #224 contract ("one judge child per session over JSON-RPC on stdin/stdout, kept warm"); graded by `judge_child::tests::the_child_stays_warm_and_reaches_the_live_judge` (a fake child over a real pipe logs one spawn across two calls, then answers the tier's checks through `HttpThreadJudge`). | — (operator-authored port) | — (fake child fixture, offline) |
| 2026-10-20 | **The child is spawned with a managed config file, never env-only.** The launch is `<child> --config <managed-config>`; `JudgeConfig.model` is written into that file (and a stale `model` is removed when Jack has none — the child's own default then applies **procedurally**, but the documented source of that default is the *session's* model, which Jack does not yet pass: `crates/jack-dynmem/src/judge.rs:177 @ 97e0d1a0` fills `JudgeConfig.model` from `JACK_JUDGE_MODEL` only, `crates/jack-config/src/lib.rs:196-197` documents the session model as the expected default, and `crates/jack-core/src/agent.rs:763`/`:791 @ 97e0d1a0` pass no session model), while other fields provisioning wrote are preserved. Env carries **paths only**: `JACK_JUDGE_CHILD`, `JACK_JUDGE_MANAGED_CONFIG`, and `JACK_JUDGE_MANIFEST`. This is the trap #224 already paid for: an env-only spawn silently falls back to a low-accuracy single-token mode. | The #224 trap + the supervisor's authoritative decision (managed config file, no hardcoded model); graded by `judge_child::tests::the_child_stays_warm_and_reaches_the_live_judge` (the managed file carries the configured model and ref), `judge_child::tests::the_managed_config_never_hardcodes_a_model`, and `judge_child::tests::a_stale_managed_model_is_removed_when_jack_has_none`. **Acceptance:** the decision's *model from the session's own config* — the tests above prove the file write and the no-hardcode rule, not that the session model reaches the judge; that half was unmet at `97e0d1a0` and is met from `9f070d8f`, measured green on an installed bundle in CI at `f24d19d9` (2026-10-22 row below). | — | — (unit fixtures) |
| 2026-10-20 | **Release lock with an offline fallback ref — reader only.** The provision manifest records the exact child `ref` resolved at provision time and a `fallback_ref`; `resolve_child_ref` prefers the exact ref and uses the fallback only when the recorded ref is the `offline` sentinel (or blank). The resolved ref is written into the managed config as metadata. Jack performs **no** network resolution, no release lookup, and no provisioning side-door (#202). | The supervisor's authoritative decision ("locked to the latest release at provision time with an offline fallback ref", keep it minimal, no resolver); graded by `judge_child::tests::the_release_lock_prefers_the_exact_ref_and_falls_back_offline`. | — | — (unit fixtures) |
| 2026-10-20 | **Fail-open on every child failure.** No provisioned child, an unwritable managed config, a spawn error, a write/read error, a timeout, malformed JSON, an id mismatch, or a JSON-RPC `error` all return `None`. A timeout/IO error/desync also drops the child, so the next call respawns from a clean protocol state. | The tier/gate fail-open floor (#221/#223) and the #224 contract; graded by `judge_child::tests::a_timeout_is_fail_open_and_drops_the_child`, `judge_child::tests::malformed_and_error_replies_are_fail_open`, and `judge_child::tests::a_missing_provision_is_fail_open`. | — | — (fake child fixtures, offline) |
| 2026-10-22 | **The session's configured model is the managed file's model source when the judge override is unset, and the override still wins.** `LibraryTransport` carries `session_model` and writes `cfg.model.or(session_model)` as the managed file's `model` (`judge_child.rs:264`); a blank value counts as absent, `JACK_JUDGE_MODEL` still wins, and the value never reaches the HTTP `/v1/judge` body — the service's own default there is already the session model. The agent passes the session's model at both live-judge wiring sites (`agent.rs:767`/`:799`). | The #224 record (*"model from the session's own config"*), plus the controlled variation recorded in `9f070d8f`'s message: the same bundled turn with child + managed config and no model produced **0** `JUDGED` at the stub, and **3** once a model was present (~6 s). Graded by `judge_child::tests::the_session_model_is_written_when_the_judge_override_is_unset` and `judge_child::tests::the_judge_override_wins_over_the_session_model`; measured on the installed bundle by `ops/bundle-session-smoke.sh` arm 6 in CI job `72879` (pipeline `5759`, push) at `f24d19d9` — six `SMOKE ARM n PASS` tokens and `SMOKE PASS`, rc 0. | — | — (unit + CI arm) |

**Observed vs unobserved (#224).** *Observed*: the transport's JSON-RPC line protocol against a
**fake child over a real pipe**, the managed-config write (model/ref/stale-model removal), warm
reuse (one spawn across calls), every fail-open path (missing provision, malformed reply,
JSON-RPC error, timeout, spawn failure), and — on a **pushed tree, in CI** — the **installed**
product's own judge path: `bundle-session-smoke` job `72879` (pipeline `5759`, push, `f24d19d9`,
finished `08:43:18.902Z`) printed all six `SMOKE ARM n PASS` tokens and `SMOKE PASS` (rc 0; the
batch flushes at `08:42:46.249`, so read the lines as one ordered block, not as arm timings). Arm 6
ran with **no `JACK_JUDGE_*` env**: the installed managed config carried the backend endpoint, the
turn left `model='smoke-model'` in it, and a constrained Y/N call reached the backend stub —
witness *"defaults  the install's own defaults REACHED and ANSWERED at the judge backend (no
JACK_JUDGE_* env)"*. The red half came from one local run whose tree is `97e0d1a0` + the arm-4
rewrite later published as `7d67ff9c:544-578` (that block asserts the verbatim `write RPC`
refusal and a dispatched `sage_backlog` with no transport error, which is what makes arm 6
reachable): with the model absent, **no `JUDGED` line appeared at the judge backend stub** within
the arm's 60 s wait and the turn returned **rc 0** (silent fail-open). The die text was branch (B),
asserting both installed files present, so the run had passed the install-wiring gate and the
silence was jack's default resolution, not a missing managed config. The `no JUDGED line` text
spans four trees — `e4bf529d` (`f60df917`), `9f309c70` (`bcdb83d9`), `97e0d1a0` and `9f070d8f`
(both `f103e0f5`) — and is gone from `7d67ff9c` (`5f45ca54`), where arm 6 splits into a named file
half and stub half, and from `f24d19d9` (`e131ebae`). The 60 s is scoped: it is the post-turn poll,
reached only when the turn **succeeded** — at `97e0d1a0:553-557` a non-zero turn also falls into
the poll, and only `ac5eab46` added a fast `die` before it, so "the silence lasts 60 s" is a claim
about a succeed-then-say-nothing turn, not about the arm's red latency in general. *Unobserved*:
the **response side** — arm 6 asserts a constrained call arrived, not that a verdict was consumed
(`result.results` parsing stays behind the fail-open floor; the instrumented stub log with
`RECV`/`SENT` points is #109); a spawn against a **real** provisioned `hunch.pyz` under the
installed prefix driven outside CI; and the **offline fallback as a live network-removed
procedure** — the ref precedence is unit-tested as a pure reader; no network path was removed and
watched fall back.

**Supervisor decisions — needs-operator-ruling.**

- **`JACK_JUDGE_MANIFEST` is a third paths-only knob.** The decision named only
  `JACK_JUDGE_CHILD` / `JACK_JUDGE_MANAGED_CONFIG`; the manifest needs a location too, so it is
  exposed as another path-only env name (no behavioural value in env). If the operator prefers the
  manifest beside the managed config (or inside it), only `JudgeProvision::from_getter` changes.
- **The child CLI contract is assumed, not observed.** `--config <path>`, method `judge`, and the
  `result.results` response shape are from the supervisor's authoritative decision; they need a pin
  against the real child before the transport is declared interoperable.
- **The resolved ref is config metadata, not a binary selector.** Per the instruction to build no
  resolver/network check, the ref is written into the managed config and not used to choose an
  installed release; whether provisioning should instead lay out `<root>/<ref>/…` is open.
- **One child per transport, not per session-wide wiring.** The thread tier
  (`with_thread_tier_for_session`) and the report-back gate (`with_report_back_from_env`) each
  construct a live judge, so a session arming both currently owns two `LibraryTransport`s and thus
  two children. Sharing one child across the two arms is a wiring decision, deliberately not taken
  here (each transport still owns exactly one warm child and kills it on drop).

**Non-coverage (#224).** Jack does **not** port the reference's network provisioning (`git clone` +
`pip install` into `$HOME` — the #202 launch-safety note). The child executable, managed config path,
and manifest are supplied by provisioning; Jack only reads the paths and writes the model/ref into
the managed config. Nothing here resolves the latest release over the network or mutates `$HOME`.

# Provenance — dynmem — the debug sink and the sufficiency measure (#225)

**Ported from the operator's own code, not from the running reference.** The source is the
operator-authored `beastSage/` modules in the operator's own `claude-local`
(`src/services/beastSage/virtualizeWiring.ts` `vdbg`/`logRecallSufficiency`, and
`threadState.ts` `tdbg`) — operator-authored throughout, so Jack's clean-room discipline is not
engaged; there is no reference observation to pin.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-18 | **A debug sink that is a FILE from the start, never stdout/stderr.** In an interactive session the TUI owns the terminal, so a diagnostic on stderr is swallowed or painted into the alternate screen — `BEAST_SAGE_DEBUG` was a silent no-op in every interactive session and a wrong conclusion was drawn from it. `emit(Some(path), line)` appends to `path` through its own `create+append` handle; `emit(None, _)` does no I/O. The process's stdout/stderr are never written. | Ported from `virtualizeWiring.ts::vdbg` / `threadState.ts::tdbg`; graded by `debug::tests::emit_appends_and_creates_the_file` and `debug::tests::absent_sink_does_no_io_and_never_panics`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-18 | **One gate, and it is the file.** claude-local gated pin count and pin text on two different flags, so a session could log counts while the contents stayed dark. `sink_from` yields a sink **iff a non-empty `JACK_DYN_MEM_DEBUG_FILE` resolves**; the master switch `JACK_DYN_MEM_DEBUG` (truthy `{1,true,yes,on}`) is inert without a file. | Ported from the #225 note ("log both under one gate"); graded by `debug::tests::a_sink_exists_iff_a_nonempty_file_resolves` and `debug::tests::truthy_matches_the_reference_set`. | — | — (unit fixtures) |
| 2026-10-18 | **Fail-open.** Every diagnostic I/O error (unwritable path, missing parent, full disk) is swallowed — a diagnostic never affects the turn. | Ported from `vdbg`'s `try/catch { /* diagnostic only */ }`; graded by `debug::tests::emit_fails_open_on_an_unwritable_path`. | — | — (unit fixtures) |
| 2026-10-18 | **Observed record shapes, with Jack's session + thread ids.** `[thread] sid=<sid> tid=<tid> <msg>` (every thread line starts `[thread] sid=` — #225 note), `recalled: total= pins= done= inject= qexpand= sid= tid=`, `sufficiency: p=0.NN\|null recalled=N sid= tid=`, `FOLD #<n>: sid= tid= older= tail= recalled= cap=`. `sid`/`tid` are passed in (the sink holds no session state); `p=null` is the unreachable-judge case, never a silent `0.0`. | Ported from `virtualizeWiring.ts` (lines 463/482/129) + `threadState.ts` (the `[thread] sid=` prefix); graded by `debug::tests::line_shapes_match_the_reference` and `debug::tests::thread_lines_start_with_the_thread_prefix`. | — | — (unit fixtures) |

**Non-coverage.** The **sufficiency measure's judge call** is not in this fragment: `sufficiency_line`
formats the record, but no judge is invoked — Jack has no fire-and-forget yes/no judge client wired
to the dynmem tier yet, and that call needs the live fold wiring (#220's next increment). The
**`[thread]` line emitters** used by the thread tier are here, but the tier that produces the
cursor/classify/consolidate decisions is #221.

**Decisions** (settled by the **supervisor** on 2026-10-18, not by the operator — Jack's own choices,
previously recorded here as AWAITING OPERATOR): the tag for fold/recall lines stays `[dynmem]` — Jack
names it for itself, not the upstream's `[sharpshooter]` — and the two knob names stay
`JACK_DYN_MEM_DEBUG` / `JACK_DYN_MEM_DEBUG_FILE`. These remain a one-line change if the operator
later rules otherwise, but they are not held open.

**Sufficiency judge now wired (2026-10-22).** The non-coverage above is closed: the live fold seam
(`agent.rs`) resolves the file sink once per session and, when it exists, arms `dynmem_judge` and
spawns one fire-and-forget `did_recall_suffice` per fold on a dedicated OS thread (the live judge
`block_on`s its own runtime, which would panic inside the session's async runtime). Its only sink is
the debug file; `p=null` still means "not measured". The judge is armed **only** when a sink exists —
an instrument that is logged nowhere is not worth a model call.

| 2026-10-22 | **One sufficiency judgement per fold, off the turn path.** `did_recall_suffice(transport, cue, recalled)` asks the dedicated `sufficiency_check` (near-miss: recalled material merely adjacent to the ask) at `Effort::High` with `SUFFICIENCY_TIMEOUT_MS = 30_000`; `None` (unreachable/unanswered) logs as `p=null`. The FOLD line is numbered by a per-thread `FoldCache` fold count (`folds`/`note_fold`, non-main threads refused), and the recall counts come from the fold's own merge. | Ported from `logRecallSufficiency`; graded by `thread_judge::sufficiency_check` wording + `agent::tests` on the gate's fail-open shape and `virtualize::tests::fold_twice_keeps_the_cue_alive_zero_failopen` (asserts the fold counter). | — | — (unit fixtures) |

# Provenance — dynmem — the meta-turn ledger (#228)

**Ported from the operator's own claude-local dynmem tier**, not from the running reference
(operator-authored, so the clean-room discipline is not engaged; there is no reference observation
to pin). The parity rows live in the lane's MR body; this fragment carries the one behaviour whose
absence is a correctness bug rather than a cosmetic gap.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-22 | **Harness feedback is marked, never mistaken for the user's words.** `jack_provider::Message` carries `is_meta` (`#[serde(default)]`, so transcripts written before the field decode as ordinary). The dynmem tier skips meta turns as a recall cue (`last_user_text`), as an objective pin (`observe_turn`'s candidate scan) and as a recall-store seed (`record_turns_to_store`) — otherwise the harness's own folded report, resume note, report-back nudge or recalled-memory attachment would define, and later recall, the user's objective. A meta message is still sent to the model exactly like any other; the wire encoding ignores the field. | Ledger row `a93727b` (#228); graded by `virtualize::tests::a_meta_turn_is_never_the_cue`, `session::tests::meta_turn_round_trips_as_meta_while_ordinary_turns_keep_the_bare_string`, and the `is_meta` arms in `agent::tests`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-22 | **Meta survives `--resume`.** The transcript wire keeps the bare-string shape for an ordinary user text turn (byte-identical to pre-#228) and adds `"is_meta": true` only for a meta turn; `message_from_wire` reads it back and defaults absent to `false`. Without this, a restart would re-read the harness's own report as the user's ask. | The `--resume` round-trip is the observable; graded by `session::tests::meta_turn_round_trips_as_meta_while_ordinary_turns_keep_the_bare_string`. | — | — (unit fixture) |

# Provenance — dynmem — install-time judge wiring and the bundle session smoke (#272)

**Ported from the operator's own install + judge code; there is no reference observation to pin.**
The Hunch judge is operator-authored (see `224-judge-mode.md`), and the install layout is Jack's
own bundle contract (#269), so nothing here needs a reference-CLI fixture. What #272 adds is the
**seam between three shipped pieces** — the installed binary, the bundled judge child, and the
bundled SAGE node — plus the smoke that can go red when that seam is broken.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-22 | **The install writes the managed judge config.** `install.sh` creates `<prefix>/etc/jack/judge-managed.json` as `{}` when absent, beside the already-installed `bin/jack-hunch` shim. It never invents a model or a ref (behaviour is filled at spawn, #224) and **never replaces an existing file** — an existing managed config is the user's. | The #272 wiring gap (a shipped child that no managed config names), graded by `ops/bundle-session-smoke.sh` arm 6 on a real bundle; unit rows below cover the resolution, not the write. **The arm is a second, later writer, so what it greens is the spawn contract, not this write:** it replaces the file with its own `mode`/`base_url` config — the stub's URL and `one_token` mode — *before* spawning, and the endpoint it reaches is therefore its own, not the install's — so its green certifies the installed child is present and reachable, the installed prefix resolves, the managed path is read, no `JACK_JUDGE_*` is set, and the session-model fallback lands in the file the arm rewrote; it says nothing about the `{}` `install.sh` wrote, and could not, since none of the install's content survives into the config the child reads (the turn rewrites only `model`/`ref`). Citation: `ops/bundle-session-smoke.sh:670-672 @ 36250de7` (the `cat > "$INSTALLED_MANAGED"` heredoc). | — (operator-authored install) | — (CI smoke arm) |
| 2026-10-22 | **Provision paths default exe-relative, and only when the files exist.** `JudgeProvision::from_env` reads `JACK_JUDGE_*` first, then fills what the environment did not name with `<exe_dir>/jack-hunch` and `<exe_dir>/../etc/jack/judge-managed.json`. A default is adopted only when `is_file()`, so a tree with no bundled judge keeps the HTTP default instead of naming a phantom child; an explicit path always wins. | #272's "the install must wire itself" + the fail-open floor (#224); graded by `judge_child::tests::exe_relative_defaults_are_adopted_only_when_the_files_exist` and `judge_child::tests::an_explicit_path_wins_and_a_named_but_absent_path_is_not_available`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-22 | **`is_available` means present ON DISK, not named.** A half-provisioned or dangling pair is absent, so the library transport stays fail-open rather than dying inside a spawn on a path that was named but never installed. | The #224 half-pair rule, tightened at #272; graded by `judge_child::tests::an_explicit_path_wins_and_a_named_but_absent_path_is_not_available`. | — | — (unit fixtures) |
| 2026-10-22 | **The effective mode: explicit wins, else an installed child selects `Library`.** `JudgeConfig::mode_explicit` (true only when `JACK_JUDGE_MODE`/`HUNCH_MODE` was set) wins; otherwise an available provision selects `Library` and its absence leaves the fail-safe `Http`. Without the second rule an install that ships both files would only use them if the user exported a knob — the product's own wiring would be inert. | #272 defect statement; graded by `thread_judge::tests::an_installed_child_selects_library_unless_the_mode_was_named`. | — | — (unit fixtures) |
| 2026-10-22 | **The managed file carries the session's model when the judge override is unset.** `LibraryTransport` takes the session's configured model (`with_session_model`) and writes it as the managed file's `model` whenever `JACK_JUDGE_MODEL` named nothing; an explicit override always wins, and a blank value counts as absent. This is scoped to the child-spawn file write: the HTTP `/v1/judge` body is unchanged, because the service's own default there is already the session model. | The #224 record (*"model from the session's own config"*), plus two red records at artifact `97e0d1a0`, each labelled by its instrument: **(a) harness against the kept installed prefix at `97e0d1a0`** — one judge stub, the same turn, only `JACK_JUDGE_MODEL` added → stub `JUDGED` **0 → 3** (A→C, B→D), which pins the cause to the missing model fallback and excludes the mode/child candidates and the inherited tool file (cell E); **(b) the script itself, same artifact** — `SMOKE ARM 6 FAIL defaults: no JUDGED line at the stub with every judge knob unset. The two installed files ARE present …` (the installed `jack-hunch` and managed config both exist, so this red measured the missing judge answer, not the install write). The harness cell is not presented as script output; the two are different instruments. Graded by `judge_child::tests::the_session_model_is_written_when_the_judge_override_is_unset` and `judge_child::tests::the_judge_override_wins_over_the_session_model`. The green half is claimed **only** from the CI trace at the fixed tip, and only if both halves print: the managed file carries `"model":"<session model>"` after the turn **and** ≥1 `^JUDGED` at the stub. A red that names a half is reported verbatim, not summarised. The local end-to-end was **refused** by preflight — not waived — because the operator's live hunch holds `127.0.0.1:8791`; that service was not touched. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-22 | **The bundle session smoke emits machine tokens, and its sixth arm (the install's own judge wiring) is a reachable check, not red by design.** Every verdict is one line `SMOKE …` (`PASS`, `ARM <n> PASS\|FAIL\|REFUSED`, `PREFLIGHT REFUSED`), appended to `$SMOKE_TOKEN_LOG` FIRST and to stderr second, so a SIGKILL job timeout keeps the oracle. The installed-judge arm asserts that the `install.sh`-installed product reaches its own judge child; as of 2026-10-22 the install write ships (first row) and the arm is **green on a pushed tree**: the session-model fallback landed (`9f070d8f`, so the managed file names the session's model when no override does), and CI job `72879` (pipeline `5759`, push) at `f24d19d9` returned `SMOKE PASS` with all six arms PASS and rc 0, arm 6 witnessing *"the install's own defaults REACHED and ANSWERED at the judge backend (no JACK_JUDGE_* env)"*. | #270/#272 acceptance sentence ("jack runs a real session with SAGE + Hunch judge"); the token contract is consumed by the `bundle-session-smoke` CI job (architect-owned block) and graded by that job's last-`^SMOKE` classification. | — | — (CI arm) |

**Where the token contract is authoritative.** It lives in the two files that must agree, not in
this record: `ops/bundle-session-smoke.sh:54-70 @ 3f5b9015` lists the five shapes and states that
nothing is inferred from `rc`, and the `bundle-session-smoke:` block in `.gitlab-ci.yml`
(`:1453 @ 3f5b9015`) maps those five tokens plus the no-terminal-token case to six classifier
arms, of which only the catch-all is a product red (it is where `SMOKE ARM <n> FAIL` lands). Read
those; this row cites them.

**Observed vs unobserved (#272).** *Observed*: the resolution rules and `is_available` on real
temporary files (unit), the managed-file session-model write (unit), and — **on a pushed tree, in
CI** — the install's own judge wiring as a **green**: job `72879`, pipeline `5759` (push),
`pipeline.sha f24d19d9`, ran `ops/bundle-session-smoke.sh` against the unpacked artifact to
`SMOKE PASS`, `SMOKE ARM 1-6 PASS`, rc 0 (tokens flush as one batch at `08:42:46.249`; read them
ordered, not timed). Arm 6 had **no `JACK_JUDGE_*` env**: the installed managed config carried the
endpoint, the turn left `model='smoke-model'` in it, and a constrained Y/N call reached the backend
stub. The red half came from one local run — tree `97e0d1a0` + the arm-4 rewrite later published as
`7d67ff9c:544-578`, **not** a pushed or CI verdict (arm 4 at `97e0d1a0` is the completed-turn form
and ends the job at `:440`; the `no JUDGED line` text is gone from `7d67ff9c`) — with every
`JACK_JUDGE_*` knob unset the installed product ran, no `JUDGED` line appeared at the judge backend
stub within the arm's 60 s wait, and the turn returned rc 0 (silent fail-open). That die text is
branch (B), which asserts **both installed files present** — so the install wiring was reached and
the break was jack's default resolution, not the install half; `9f070d8f` then carried the session's
model into the managed file and the arm went green. *Unobserved*: the **response side** (arm 6
asserts the call arrived, not that a verdict was consumed — `result.results` parsing stays behind
the fail-open floor; the instrumented stub log is #109); a spawn against a **real** provisioned
`hunch.pyz` under the installed prefix driven outside CI; and — structurally rather than by
omission — **the content the install wrote**, because arm 6 smoke-writes that file as the user
before it spawns (first row), so its green speaks about the spawn contract and not about
`install.sh`'s write.

# Provenance — dynmem — the judge-child test's wait is a CEILING, not a budget (#275)

**Jack's own test contract; there is no reference observation to pin.** The judge child is
operator-authored (#224, `224-judge-mode.md`), so the clean-room discipline is not engaged. What
#275 fixes is the *test's* timing contract, not the transport: the fail-open path was already
correct and is still pinned by `a_timeout_is_fail_open_and_drops_the_child`.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-22 | **A slow runner must DELAY the happy-path judge test, not fail it.** `the_child_stays_warm_and_reaches_the_live_judge` passed a literal `5_000` ms to `LibraryTransport::judge`. The fake child answers in milliseconds, so that literal was a budget measured against the runner's scheduling, not against the child; under load the transport failed open (`None`) and the `expect("the fake child answers")` panicked. The test now passes `ANSWER_CEILING_MS = 120_000` and names the **ceiling** in its panic, so a genuine hang still reds (fail-open at the ceiling, assert fires) while a loaded runner merely delays it. | Issue #275, measured red on main `683b9141` (pipeline `5510`, job `67894`): `judge_child::tests::the_child_stays_warm_and_reaches_the_live_judge ... panicked at ...: the fake child answers`, while `a_timeout_is_fail_open_and_drops_the_child` passed in the same binary at the same moment — the sibling is the discriminator that this is a wait-budget race, not a service dependency and not a broken fail-open path. The control is `judge_child::tests::a_stall_longer_than_the_old_budget_is_absorbed`: a child that sleeps 6 s — longer than the old 5 s budget — is answered inside the ceiling, so reverting the ceiling to the old budget reds that case on its own assertion. | — (Jack-only) | — (unit fixtures) |

# Provenance — dynmem — the resident-memory release (#277)

**Jack's own design, not a port.** The sibling harness's resident tool-result eviction is the
motivation recorded in the issue body, not a source: the mechanism here is derived from Jack's own
fold boundary (`crates/jack-dynmem/src/virtualize.rs`) and the token ruler it uses
(`crates/jack-context/src/estimate.rs`).

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-22 | **The fold shrinks the wire, never the resident history.** `Agent::request_messages` returns a *copy* (`FoldOutcome::Folded`) and the live `Vec<Message>` keeps every past tool result — text, a Read tool's base64 image, a document Read's `tool_use_result`. This is the #277 leak's shape in Jack. | Read at `cca6bd69`: `crates/jack-core/src/agent.rs:1220` (fold over `messages`, returns a new vector) and `crates/jack-cli/src/interactive.rs:1203` (`history = result.messages` retains it across turns). | — | — |
| 2026-10-22 | **The fold trigger is size-blind for images by design.** The token ruler prices an image/document block at a flat 2 000 tokens (spec §15.6), so megabytes of base64 never cross the 16 000-token budget. The **release** therefore gates on **bytes** (`ResidentLimits::budget_bytes`, default 64 MiB); the fold trigger is unchanged — it answers a different question (the model's window), and the operator's spec pins the image constant. | `crates/jack-context/src/estimate.rs:70-88` (flat `IMAGE_DOC_TOKENS` for `image`/`document`, never payload length) and `crates/jack-dynmem/src/virtualize.rs:112` (`should_virtualize` on tokens). | §15.6 | — |
| 2026-10-22 | **Old tool-result payloads are released in memory only.** `evict_resident_payloads` stubs the oldest payloads beyond the last `keep_recent` messages (16, the fold's verbatim tail) until the retained payload is within budget; a text result keeps its leading 2 KiB and gains a marker naming the evicted size, an image/document block becomes a one-line text marker, and a document Read's transcript-only binary is dropped. No message is removed and every `tool_use` stays paired with its `tool_result`. | `crates/jack-dynmem/src/resident.rs`; graded by `resident::tests::old_payloads_shrink_and_the_recent_window_stays_verbatim`, `the_document_read_binary_is_released_from_memory`, `a_second_pass_is_idempotent`, and `below_the_budget_is_byte_identical` (a short session is untouched). | — | — (in-process fixtures) |
| 2026-10-22 | **The release runs after persistence, so the on-disk transcript stays complete.** `Agent::run_with` releases before the first request of a turn; the previous turn was already written by the caller (`turn.rs::finish_turn` records `messages[initial_len..]`; the interactive loop records `result.messages[start + 1..]`), and the current turn's messages do not exist yet. `--resume` therefore replays the full history. | `crates/jack-core/src/agent.rs` (`release_resident` at the top of `run_with`), `crates/jack-cli/src/turn.rs:158-179`, `crates/jack-cli/src/interactive.rs:980-1203`. | — | — |
| 2026-10-22 | **Bounded growth is measured, and the measurement is non-vacuous.** A driver adds 40 turns of one tool call + a result carrying 128 KiB of text and a 512 KiB base64 image, and records retained payload bytes per turn: with the release armed every turn stays within the byte budget; with the release disabled (`ResidentLimits::disabled`) the same assertion is false. | `jack_core::dynmem::resident_growth_tests::retained_bytes_stay_bounded_across_turns` and `the_same_bound_reds_with_the_release_disabled` (runs in the existing `cargo test --workspace` job; in-process, deterministic, no network). | — | — (in-process fixtures) |

**Scope of this slice / non-coverage.** The release bounds **tool-result payloads** — the space the
leak was measured in. Message envelope growth (roles, ids, short text) is untouched. The fold's
token trigger and the `IMAGE_DOC_TOKENS` constant are deliberately unchanged (see row 2). RSS itself
is not sampled by the test: the measured quantity is retained payload bytes, which is the quantity
the fix controls.

# Provenance — dynmem — the resident release's CADENCE and its witness (#277, slice 2)

**Jack's own design, measured on Jack.** The sibling harness's leak is the motivation in the issue
body, not a source. Every row here was read or run at the revision named in the row.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-22 | **The release runs once per RUN, not once per turn.** `Agent::run_with` calls `release_resident` BEFORE its loop, so an interactive session releases at the start of each user prompt, and a `-p` turn releases once, on the history it restored. There is exactly one production call site; every other caller is a test. | Read at `eeaa0d17`: `crates/jack-core/src/agent.rs:949` (the single call, above the loop) — `grep -rn release_resident crates/` returns no other production site. | — | — |
| 2026-10-22 | **The non-interactive path can never exercise the release, by construction.** `-p` sets `max_turns: 8`, so a run holds at most `1 + 2×8 = 17` messages; the release never touches the last `keep_recent: 16` messages. Only the Text prompt falls outside the window and it carries no tool-result payload, so evictable bytes are 0 at any payload size. A `-p` witness would report green on a release that never ran. | Read at `eeaa0d17`: `crates/jack-cli/src/turn.rs:719` (`max_turns: 8`), `crates/jack-dynmem/src/resident.rs:56` (`DEFAULT_RESIDENT_KEEP_RECENT = 16`), `resident.rs:160` (`cut = total − keep_recent`). | — | — |
| 2026-10-22 | **The shipped unit test's cadence differs from production.** `resident_growth_tests::drive` calls `evict_resident_payloads` once per turn inside its loop; production calls it once per run. The test remains a valid, non-vacuous test of the eviction FUNCTION (its disabled arm must exceed the bound), but its result does not certify the session's per-run cadence. | `crates/jack-core/src/dynmem.rs` `resident_growth_tests::drive` (the call inside the turn loop) vs `crates/jack-core/src/agent.rs:949`. | — | — |
| 2026-10-22 | **Per-turn eviction mid-run cannot be adopted without changing persistence.** The interactive driver persists only the messages a run ADDED, after the run returns (`start = history.len()` … `record_message` for `result.messages[start + 1..]` … `history = result.messages`). Stubbing mid-run would write the stubs to the transcript, breaking the on-disk-complete requirement. Per-run is therefore the design, not an oversight. | Read at `eeaa0d17`: `crates/jack-cli/src/interactive.rs:980`, `:1183`, `:1203`. | — | — |
| 2026-10-22 | **The witness is opt-in and samples BOTH sides of the release.** `--resident-stats <budget_kib>` (hidden) prints one `RESIDENT-STATS turn=<n> pre=<bytes> post=<bytes> rss_kb=<n\|na> budget_kib=<n>` line at each run entry, `pre` before the release and `post` after, and lowers the release budget so the pass is reachable in a bounded number of prompts. Absent, no line is emitted and every run is byte-identical. | `crates/jack-core/src/dynmem.rs` `resident_stats_line` + `resident_stats_tests::the_flag_being_absent_emits_no_line`, `the_line_is_prefixed_and_carries_both_sides_and_the_budget`; wired at `crates/jack-core/src/agent.rs` (the `resident_stats_kib` branch at the release seam), `crates/jack-cli/src/main.rs` (`--resident-stats`, `hide = true`), `crates/jack-cli/src/turn.rs`, `crates/jack-cli/src/interactive.rs`. | — | — |
| 2026-10-22 | **The harness verdict cannot pass vacuously.** `ops/dynmem-resident-budget.sh` drives N prompts of one session through the shipped binary against a loopback stub (a 1.2 MB single-line text Read and a 1.08 MB PNG Read, alternating), and requires at least one observed DROP (`pre > post`) AND every post-drop sample under the limit for PASS; no drop is INCONCLUSIVE. Its `--self-test` proves the FAIL path fires on a planted 2 MiB/turn series. | `ops/dynmem_resident_budget.py --self-test`: bounded series PASS, planted-growth FAIL, no-drop INCONCLUSIVE, short series INCONCLUSIVE, parser rows as printed. | — | — (stub fixtures generated in-job) |

**Scope of this slice / non-coverage.** The witness runs at a REDUCED budget (`budget_kib=` is on
every line): it proves the mechanism and the bound, not the shipped 64 MiB default's value — that
default only decides WHEN eviction starts. It witnesses per-RUN (per-prompt) boundedness, which is
production's cadence; it does not claim per-turn shedding, which rows 1 and 4 rule out by design.
`rss_kb` is recorded for context and is not the assertion (allocator retention makes RSS a noisy
quantity; the assertion is on retained payload bytes, the quantity the release controls).

# Provenance — dynmem — the resident ledger covers tool-USE input bodies (#277, R1)

**Jack's own design, measured on Jack.** Every row was read or run at the revision named in it.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-29 | **At `5447e0d5` the resident ledger was blind to a tool-use input body.** `block_payload_bytes` returned `0` for every block that was not a `ToolResult` (`_ => 0`), and `evict_resident_payloads` matched only `ToolResult` and `continue`d everything else. A `Write`/`Edit` body is the very next thing `input.get("content")` reads, so it was retained for the whole session, counted zero, and never evicted — a class of growth the budget was structurally unable to see: it could read green while memory grew. | Read at `5447e0d5`: `crates/jack-dynmem/src/resident.rs:120-129` (the counting match) and `:162-175` (the eviction match); the retained body is `crates/jack-tools/src/write.rs:82` (`input.get("content")`), whose schema marks it a string at `:65-75`. | — | — |
| 2026-10-29 | **Count, eviction and `evicted_bytes` are one predicate, net of the stub.** `shrink_stub` is the only place that decides whether a stub is applied; `block_payload_bytes` measures with it, the pass applies it, and `ResidentStats::before_bytes − evicted_bytes == after_bytes` holds for every block shape. Keys, numbers and sub-threshold values are neither counted nor rewritten (a counted-but-unevictable byte would make `budget_bytes` unreachable). | Covered by `jack-dynmem::resident::tests::the_counter_equals_what_an_isolated_eviction_frees` (small result, large result, already-stubbed, `Write` with a large `content`, tool-use with only a small `file_path`): the ledger equals what an isolated eviction of that exact block frees, and the pass's books balance. | — | — |
| 2026-10-29 | **A stub is applied only when it is strictly smaller.** The previous flat `MIN_EVICT_BYTES = 512` sat below the stub's own cost (`stub_head_bytes = 2 048` plus marker): a 512–2 150-byte payload "stubbed" to something *larger*, freed 0, and was still tagged, after which it could never be evicted again — the same count≠evict error one level down. The stub builder now refuses a non-shrinking rewrite, and the floor is derived from the default head. | Covered by `resident::tests::a_stub_that_would_grow_the_payload_is_not_applied` (a 600-byte text beside a large one under a 2 048-char head comes back byte-identical, untagged) and `a_second_pass_is_idempotent`. | — | — |
| 2026-10-29 | **A tool-use input body is stubbed like a tool result.** The large string leaves of `input` — at any nesting depth — are rewritten to a head-plus-marker locator; every key keeps its name and its JSON type (a stubbed value stays a string), and the block keeps its id and its pairing with its `tool_result`. The wire history therefore stays schema-valid for the tool it names. | Covered by `resident::tests::a_tool_use_input_body_is_stubbed_and_its_schema_survives` (`file_path` untouched, `content` still a string, id preserved) and `a_second_pass_never_re_stubs_a_tool_use_body`. | — | — |
| 2026-10-29 | **The bound is non-vacuous for this class.** A `Write`-heavy driver under a 2 MiB budget stays under it with the release, and the disabled control arm exceeds it — the count cannot be zero, or the control would pass vacuously. | Covered by `jack-core::dynmem::resident_growth_tests::write_bodies_are_bounded_and_the_count_is_non_vacuous`. | — | — |
| 2026-10-29 | **The witness harness has a `write` arm and can FAIL where it used to shrug.** `read` (tool results) and `write` (tool-use bodies) both run; the verdict is the worse. A series whose net **ledger** GREW with no release is FAIL — counted bytes that were never freed. Growth is read off `pre`, so this branch cannot see an *uncounted* class: that reads flat and is INCONCLUSIVE here, and is caught instead by the Rust control arm (row above). The printed verdict and the exit code are derived from the same aggregation, so a FAIL is never reported as exit 2 (INCONCLUSIVE) because a sibling arm was inconclusive. | `ops/dynmem_resident_budget.py --self-test`, run at `5447e0d5`+this change: bounded-with-drop PASS, planted-growth FAIL, growth-no-release FAIL (`counted bytes grew with no release (counted but unevictable)`), flat no-drop INCONCLUSIVE, too-few-prompts INCONCLUSIVE, arm aggregation PASS<INCONCLUSIVE<FAIL, arm exit code (PASS,PASS)=0 (PASS,INC)=2 (FAIL,PASS)=1 (FAIL,INC)=1. | — | — |

**Scope of this slice / non-coverage.** The Rust rows are *asserted by* the named tests; they are
not claimed to have run here (this machine does not build). The `read` arm's numbers shift slightly
because the ledger is net of the stub, not gross; the drop requirement and the limit comparison are
unchanged. The harness still runs at a REDUCED budget — it proves the mechanism and the bound, not
the shipped 64 MiB default's value.

# Provenance — dynmem — the sub-agent fold (#346)

**Jack's own design, measured on Jack.** Every row here was read or run at `e6137ee6` — the
branch point this work started from, which after the #346 rebase is an **ancestor** of the
branch's base `4e903b89`, not the base itself. The `file:line` cites below are therefore relative
to `e6137ee6`; the grading fixtures are named by the test that carries them and live at the head.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-27 | **A sub-agent thread folds under its own key.** `fold_history` no longer refuses a non-main thread, and every `FoldCache` accessor/mutator accepts any `ThreadKey`. Isolation is by **namespacing** — `prefixes`, `cues`, `folds` and `pin_ids` are keyed by the full `ThreadKey` — so a child has its own prefix, cue and fold counter and can neither read nor clobber the lead's. `FoldOutcome::Refused`/`FoldRefusal` were removed with the guard: no code path could produce them, and the enum variant would have been dead API. **Supersedes** the 2026-10-18 "thread attribution by construction" refusal row in `220-virtualize-policy.md` and the `sub_agent_thread_is_refused_on_real_messages` fixture. | Read at `e6137ee6`: `crates/jack-dynmem/src/virtualize.rs:991` (the `fold_history` guard) and `:564-641` (the eight `FoldCache` guards), both removed on this branch. Graded by `virtualize::tests::fold_folds_a_non_main_thread_under_its_own_key`, `virtualize::tests::fold_cache_namespaces_a_non_main_thread`, and `jack-core/tests/dynmem_fold_message.rs::sub_agent_thread_folds_under_its_own_key_on_real_messages` — the three tests that pinned the old refusal, flipped with their new assertions. | — | — (unit + integration fixtures) |
| 2026-10-27 | **The lead's `request_messages` no longer early-returns for a child.** `request_messages` keys on `thread_key()` (any thread) instead of `main_thread()` (`None` for a sub-agent, which returned the transcript unchanged at `agent.rs:2199`). The fold's own fail-open preconditions are unchanged and still apply per thread. | Read at `e6137ee6`: `crates/jack-core/src/agent.rs:2199` (`main_thread`) and `:2207` (the early return). Graded by `agent::tests::a_subagent_thread_folds_to_the_same_bound_as_the_lead`. | — | — (live-loop unit fixture) |
| 2026-10-27 | **The sub-thread policy IS the lead's recall prefix path — and only that.** A child's attachment is the store recall for its own cue; the **tier** (`ThreadState::inject`, pins, done ledger) is never consulted for a sub-thread, because it is session-scoped and `inject` advances the groups read cursor. With no recall source, or recall yielding nothing, invariant 3 still returns the history unchanged — the same fail-open as the lead, never a crippled request. Chosen over a trim/pin-only policy because it reuses the seam that already has a bounded-growth proof, instead of a second trimming rule that could disagree with the lead's. | Read at `e6137ee6`: `agent.rs` `shape_request` (the tier block) and `virtualize.rs` `fold_history` (invariant 3). Graded by the same live-loop test (an armed `FixedRecall` yields a folded request) and by the unchanged `fold_keeps_full_history_when_recall_is_empty_invariant_3`. | — | — (unit fixtures) |
| 2026-10-27 | **The child is armed by the CLI as a store READER only.** `ChildFactory` carries a clone of the session's `DynmemStore` and arms the child with `Agent::with_dynmem_recall`, which sets `recall` and leaves `sink` unarmed — a child can recall what the session wrote (the store is `Arc`-backed) and never writes it. Without the arming a child had `recall: None`, so removing the guards alone could not reach the done-when. | Read at `e6137ee6`: `crates/jack-cli/src/subagents.rs` `ChildFactory::build` (built with `.with_tools` only) and `agent.rs` `with_dynmem_store` (recall + sink together). Wired at both `agent_tool_runner` call sites (`jack-cli/src/turn.rs`, `jack-cli/src/interactive.rs`) from one hoisted store handle. | — | — |
| 2026-10-27 | **Every session-scoped seam stays main-only.** The fold became per-thread; the **store write** (`record_transcript`), the **pin/done tier** (`record_tier`, `inject`), the **shared mid-turn memo** (`mid_turn_recall`, `append_memory_blocks`, `set_prefix_ids`), the **sufficiency judge** and the report-back gate still take effect on the main thread only (`set_prefix_ids` is called with the caller's key and no-ops off-main; the others resolve through `main_thread()`). The old guard protected those seams; #346 drops only the fold prohibition. Debug fold records are labelled `main`/`sub` so a child fold is not read as a lead fold. | Read at `e6137ee6`: `agent.rs:2653`, `:2750`, `:2776`, `:2835`, `:3023` (the `main_thread()` call sites); each is retained except `record_cue`, which now keys by thread. | — | — |
| 2026-10-27 | **The bound is the lead's, and the witness cannot pass vacuously.** A 12-read sub-agent turn (≈1,500 tokens per read) is asserted to (1) carry the `<recalled-memory>` attachment, (2) still carry the child's **task prompt** verbatim — the fold must not bound a child by evicting its instruction, (3) stay at or under `DEFAULT_BUDGET` (16,000 tokens) while its transcript is past it, and (4) release settled reads — every request still carrying every read so far would mean the cap never applied. With the refusal restored, (1) reds: the child sends the full transcript again. | `agent::tests::a_subagent_thread_folds_to_the_same_bound_as_the_lead` (a `FixedRecall` stub; the same ruler, `history_tokens`, as the trigger). | — | — (live-loop unit fixture) |

# Provenance — dynmem — the RSS column is measured, or its absence is declared (#357 A5)

**Jack's own design, measured on Jack.** Every row here was read at `477f2afa` (`main` when this
branch was cut; parents `008513c7` + `24e05c3e`). The `file:line` cites are relative to that rev.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-28 | **The `rss_kb=` column had no test that could tell a measurement from `na`.** `resident_stats_tests::the_line_is_prefixed_and_carries_both_sides_and_the_budget` asserted only `line.contains("rss_kb=")`, which holds identically whether the formatter emitted a number or the literal `na`. So the A5 question — "is the resident set size actually *read* on this host, or merely formatted as unavailable?" — was unanswerable from the suite: on a platform with no `/proc/self/status` the test passed green while the value was absent, and on Linux it passed green without ever exercising the parse. That is absent-**unasserted**, the shape the #357 census must not record as measured. | Read at `477f2afa`: `crates/jack-core/src/dynmem.rs:600` (the contains-only assertion) and `:449-453` (`rss_kb()` — `read_to_string("/proc/self/status").ok()?` then `VmRSS:` then parse, i.e. three independent ways to yield `None`). | — | — (unit fixtures) |
| 2026-10-28 | **A symmetric pair replaces it, and the negative arm is a *declaration*, not a silent skip.** Under `#[cfg(target_os = "linux")]`, `rss_kb_is_measured_from_proc_self_status` asserts `rss_kb().is_some()` with the message `/proc/self/status VmRSS must parse` — this is the A5 measurement, and it reds if the file or the field disappears. Under `#[cfg(not(target_os = "linux"))]`, `rss_kb_declares_absence_where_no_source_exists` asserts `rss_kb().is_none()` — absence stated in an assertion rather than dropped, so the day a platform gains an RSS source this reds and forces the census cell to be revisited. **Precision, so the cell is not over-claimed:** the non-Linux arm moves A5 from *absent-unasserted* to *absent-asserted*; it is not "measured present", and the page cell must stay **ABSENT (declared)** — do not let it read green. A `#[cfg(target_os = "linux")] assert!(rss_kb().is_some())` on darwin was rejected as the opposite error: a permanently-red census that measures nothing. | Graded by `resident_stats_tests::rss_kb_is_measured_from_proc_self_status` (Linux) and `resident_stats_tests::rss_kb_declares_absence_where_no_source_exists` (every other target). The existing contains-only arm is retained unchanged: it still pins the line's *shape* and the `na` spelling. | — | — (unit fixtures) |

# Provenance — dynmem — window-scaled in-turn limits (#385)

**Jack's own design; measured on Jack's own debug logs and session files.** The observation below
was read from `~/.jack/debug` and the session's `jack-3871423.txt` (session id `e8ab8dc8`,
2026-10-30 15:13–16:15Z) — not from any reference implementation. The rule the fix applies was
**relayed by the supervisor on 2026-10-30**, quoting the operator's 2026-10-18 ruling on the sibling
project verbatim: context may grow when one request needs it, "as long as it doesn't constantly grow
to trigger the /compact … the idea is not to add up all the time"; there, the in-turn limits scale
with the model's context window (trim at a quarter, ceiling at half). **No file record of that ruling
was located in this repository — the supervisor's relay is the witness, not a quoted artifact.**

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-30 | **The fixed tail cap was smaller than the working turn it protects.** Across 295 sampled requests the kept tail measured 8,010–22,553 tokens (median 12,602) against `tail_token_cap = 8,000`: every new result evicted the oldest protected one, the model re-read the same files, and a lead ran 336 tool calls without an edit. 91 Reads covered 10,971 lines for 1,925 unique (5.7× redundancy); 67/91 reads were ≥90% already read that turn; 24 exact repeats each had ≥6 folds between them (median 26 intervening reads / 19.4 min). The turn's real working set was four files, 1,925 unique lines ≈ 20k tokens — 2.5× the cap. No single Read exceeded the cap (max 2,756 tokens), so shrinking reads was not the cure. | Measured from `~/.jack/debug` fold records (`jack-fold: re-recall`, `#339 read-window-kept`) and the session transcript; the counts are reproduced in the #385 measurement note. | — | — (measurement record) |
| 2026-10-30 | **The in-turn limits are derived from the context window.** `FoldLimits::for_window(window)` sets `tail_token_cap = window / 4` and `budget = window / 2`. The shipped default is `DEFAULT_CONTEXT_WINDOW = 200_000`, which is a **shipped assumption, not an observation**: nothing in Jack measures a model's window (the only other 200k values in the tree are test literals). A deployment declares its window through `JACK_CONTEXT_WINDOW`, which both CLI fronts read (`jack-core::dynmem::context_window_from_env` → `AgentConfig::context_window`, `crates/jack-cli/src/turn.rs` and `crates/jack-cli/src/interactive.rs`); an undeclared or zero window lands on the assumption. The old fixed pair (8,000 / 16,000) is exactly this rule at a 32k window, so the change generalises the constants rather than replacing one guess with another. The message-count ceiling (`DEFAULT_TAIL = 16`) does not scale. | `virtualize::tests::fold_limits_scale_with_the_context_window` asserts both the 200k and the 32k case and the unknown-window fallback; the parse path is `jack_core::dynmem::context_window_from_config`, graded by `dynmem::tests::context_window_parses_a_declared_value_and_ignores_junk` (absent / blank / zero / junk → `None`, whitespace-trimmed integer → `Some`) so no test mutates process env; the two CLI assignments are the non-test readers of the knob. | `docs/spec/core/request-assembly.md` §6 | — (unit fixture) |
| 2026-10-30 | **A 20k working set stays verbatim; the old cap still reds on the same input.** An eight-round turn at 2.5k tokens per read is kept whole under the shipped limits (kept tail 20,008), while the same turn under `for_window(32_000)` (cap 8,000) still trims to the five-round window and reports an overtake — the control that keeps the arm from passing vacuously. | `virtualize::tests::a_twenty_k_working_set_survives_the_window_scaled_cap` (the control is `tail_overflows` under `for_window(32_000)`, asserted `true`). | `docs/spec/core/request-assembly.md` §6 | — (unit fixture) |
| 2026-10-30 | **Growth across turns stays bounded.** Twenty turns, each appending a 4k-token tool round, fold once history passes the budget; every folded request lands on the same bounded tail and the size does not grow with the turn number. The cross-turn behaviour (tail count, stable prefix, recall attachment) is unchanged — only the two in-turn token limits moved. | `virtualize::tests::a_twenty_turn_session_does_not_grow_turn_on_turn`. | `docs/spec/core/request-assembly.md` §6 | — (unit fixture) |
| 2026-10-30 | **The fold's own debug record reports the effective cap, not a global constant.** The `jack-fold:` line passed `jack_dynmem::DEFAULT_TOKEN_CAP` while the trim used `limits.tail_token_cap`, so a deployment on a 32k window would have logged `cap=50000` for a fold it actually trimmed at 8,000 — the very record #385 was diagnosed from. It now passes `limits.tail_token_cap`, as the sibling re-recall line already did. | Read at `77b0f773`: the `fold_line` call site in `crates/jack-core/src/agent.rs` against the trim in the same function; the two log sites now agree by construction. **Compiled in CI only** — this host never compiles. | `docs/spec/core/request-assembly.md` §6 | — (unit fixture) |

# Provenance — dynmem — token-bounded tail, fold-once-per-regrow, non-blocking recall, and in-turn progress (#434)

**Jack's own design, established by reading Jack's own tree and by unit tests.** Nothing here is
ported or observed from the reference CLI. The defect diagnosis in #434 comes from J2's lane log
(a real lane turn whose context kept discarding what it had just read and whose recall lookups
blocked the request); the observations below are the code-level causes and the shapes this change
pins. **Compiled in CI only — this host never compiles.**

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-30 | **The verbatim tail is bounded by tokens, and the message ceiling is a floor, never a cap.** `natural_cut` walks the history newest-to-oldest until `tail_token_cap` worth of items is kept; the cut is `min(token_cut, len - DEFAULT_TAIL)`. Before this change the tail was *also* hard-truncated to a fixed message count, which could cut a token budget short and, in a tool loop with two items per round, halved the effective working set. | Read at the branch point in `crates/jack-dynmem/src/virtualize.rs` (the `natural_cut`/`split_at_safe` pair) and graded by `virtualize::tests::a_long_tool_loop_folds_far_rarer_than_it_steps`. | `docs/spec/core/request-assembly.md` §6.1 | — (unit fixture) |
| 2026-10-30 | **A fold is taken once per regrow, not once per step past the budget.** `FoldPlan` carries the anchor cut and the `history_len` it was taken at. On a continuation step, if the anchor is still valid for this transcript and the kept tail is within `regrow_limit = budget - budget / 4` (three quarters), the plan reuses the anchor and re-pins the live ask at the tail head; the last quarter is headroom for the prefix and memory blocks the request appends after the fold. Previously every step whose history exceeded the budget folded again, so a long tool loop re-folded on every step and each fold evicted the reads the step had just made. | `FoldPlan` / `compute_plan` in `crates/jack-dynmem/src/virtualize.rs`; graded by `virtualize::tests::a_long_tool_loop_folds_far_rarer_than_it_steps` (which asserts `continued > folded`) and by the existing cross-turn bounded-growth test. | `docs/spec/core/request-assembly.md` §6.1 | — (unit fixture) |
| 2026-10-30 | **The tail is cut on a turn boundary, not inside one.** `split_at_safe` pulls the cut left to keep (a) the final user text — the live ask — in the tail, (b) the live step's opening item so the assistant turn is not left without its prompt, and (c) both halves of any tool-use/tool-result pair. A tail starting on a result whose use was folded away teaches the model a round it did not run. | `split_at_safe` in `crates/jack-dynmem/src/virtualize.rs`; graded by `virtualize::tests::a_long_tool_loop_folds_far_rarer_than_it_steps` (the kept tail is asserted pair-clean) and by the existing `#337` live-ask tests. | `docs/spec/core/request-assembly.md` §6.1 | — (unit fixture) |
| 2026-10-30 | **Two fold fixtures had to be measured with the fold's own ruler, not the count-era one.** (a) The 20k working-set fixture seeded the caller's history total at `1,000,000` while its per-message ruler put the whole history under the tail cap; the token-bounded cut then kept everything and by design no fold engaged (`Unchanged`). The settled rounds now carry the weight that puts the transcript past the budget under the same ruler. (b) The twenty-turn fixture asserted a flat request (spread ≤ one turn). That bound belongs to the pre-#434 per-step fold: with a continued fold the tail regrows from the cap (20k) to three quarters of the budget (30k) before the next cut, so the spread is structural, not drift. The fixture now asserts the operator's bound — every folded request stays under the budget — plus no upward drift across the cycles. | Replayed `compute_plan`/`fold_history` on the fixture transcripts: the continued arm re-cuts on the first turn whose tail would pass `regrow_limit` (tail 30,200 > 30,000), producing a bounded period rather than growth; the 20k fixture now folds (`Folded`) and the 8k control still trims. | `docs/spec/core/request-assembly.md` §6.1 | — (unit fixtures) |
| 2026-10-30 | **Recall never blocks a request.** The decisions tier is now a cache read: `SageDecisionRecall` keeps the last successful answer behind a mutex and admits at most one background refresh at a time (`AtomicBool`), so `recall_decisions` hands the cached list back immediately and the wire call runs on its own thread. There is no timeout on the request path at all — the old 5 s bound still spent up to 5 s of a request's wall clock on a loaded node. All three Jack lanes share one SAGE node and one local embedder (the jack-trial `sage-gui` and its llama-server), so a synchronous embed queues behind other lanes' work; that contention no longer reaches the turn. A cold tier answers empty once and fills within one round-trip. | Read in `crates/jack-cli/src/sage.rs` (`SageDecisionRecall::recall_decisions` / `DecisionCache`) against the recall call in `crates/jack-core/src/agent.rs`; the surrounding embed client stays fail-open by its existing tests (`embed::tests::without_live_transport_embedding_is_absent_and_fail_open`, `vector::tests::search_with_no_embedding_degrades_to_token_overlap`). **The live acceptance is a lane turn past 150k tokens, not these unit tests.** | `docs/spec/core/request-assembly.md` §6.2 | — (unit fixtures) |
| 2026-10-30 | **In-turn progress survives a fold.** A folded request appends a `<progress-ledger>` built from the live transcript: every command, write and non-read tool action the turn already took, de-duplicated by name and argument, each line carrying **every** step it ran at (so a re-issued fetch reads as "steps 3, 9 — ran twice"), and `→ failed` for a call whose result reports an error. A call with no result has not completed and is not listed. File reads and the recognised shell reads (`cat`, `sed -n`, `head -n`) are the read ledger's lines and are excluded, so the two ledgers never restate each other. The measured defect this closes is the J2 run of #434: 561 tool calls and zero diff, with the same issue fetched about twenty times because the fold had hidden the earlier rounds. | Read in `crates/jack-core/src/progress_ledger.rs` (`summary`/`render`, a new module) and wired in `crates/jack-core/src/agent.rs` `request_messages` on the same post-fold seam as the read ledger; graded by `progress_ledger::tests::a_repeated_command_is_one_line_with_every_step`, `…::a_failed_action_is_named_and_a_resultless_call_is_not`, `…::a_file_read_is_left_to_the_read_ledger`, `…::actions_before_the_live_ask_are_not_this_turn`, `…::a_multiline_command_stays_one_line`. **Compiled in CI only — this host never compiles.** | `docs/spec/core/request-assembly.md` §6.3 | — (unit fixtures) |
| 2026-10-30 | **A synthesized block never owns the live ask.** The request assembler records the shaped request's length before it pushes the memory delta, the mid-turn memo, the two ledgers and the read nudge; after all pushes it drains exactly that run and re-inserts it **directly under the transcript's live ask** — or, when the fold carried only a prefix, above the newest tool round (never between an assistant `tool_use` and the `tool_result` that answers it). The run is bounded by the recorded length, not by `is_meta`, because the transcript itself may carry a meta row. Measured trigger: J3, 2026-11-01 23:11Z, `older=795 tail=17` — a `<mid-turn-recall>` block became the request's final user block and the lane answered the previous task ("Nothing further to run"), dropping the brief. | Read in `crates/jack-core/src/agent.rs` (`request_messages`, `lift_synthetic_blocks`) and graded by `agent::tests::mid_turn_recall_fires_once_and_rides_below_the_live_ask`, the inverted positional arm in `agent::tests::…` (`memo_at < ask_at`, ask final), the rewritten universal arm in `crates/jack-core/tests/s4_midturn_recall.rs` (`memo_at < tool_at` wherever both appear), and the unchanged #416 arms that keep the ask final on a turn's opening request. **Compiled in CI only — this host never compiles.** | `docs/spec/core/request-assembly.md` §6.3 | — (unit fixtures) |

# Provenance — dynmem — a foreign `HUNCH_MODE` never selects, reaches, or silently disables Jack's judge (#454)

**Jack's own design, established by reading Jack's own tree and by unit tests.** Nothing here is
ported or observed from the reference CLI. The defect is operator-reported at #454: `jack-local`
deployments legitimately export `HUNCH_MODE=library` for their own Hunch use, and Jack's judge read
that foreign key as its own transport selection, silently switching to (and, unprovisioned,
disabling) the library transport — the #443 trap resurfacing. Hunch's own behaviour, relayed by the
Hunch side: `HUNCH_MODE` is consulted only when the config declares no model, and `library` is an
invalid mode whose errors vanish through the child's nulled stderr. **Compiled in CI only — this
host never compiles.**

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-02 | **PRIMARY: Jack's managed config always names an explicit, valid judging mode beside the model.** `write_managed_config` (and the pure `managed_config_value`) ensure a `mode` key: absent/empty/`library` becomes [`JUDGE_CHILD_MODE`] (`one_token`); a valid provisioning choice (`one_token`, `deliberate`, `auto`) is preserved. With a model AND a valid mode in the file the zipapp copies, Hunch never consults an inherited `HUNCH_MODE`, so `HUNCH_MODE=library` cannot reach it. `one_token` is the mode the bundled-child contract test and `hunch_e2e` already validate; `auto` only resolves to it after an extra unconstrained probe. | Read at the branch point in `crates/jack-dynmem/src/judge_child.rs` (`ensure_judging_mode`, `write_managed_config`); graded by `judge_child::tests::a_managed_config_without_a_mode_gets_an_explicit_one` and `…::the_invalid_library_mode_is_repaired` (both red with the ensure call removed, green with it) and by `…::a_spawn_never_clobbers_the_child_judging_mode`. | — (unit fixtures) | `crates/jack-dynmem/src/judge_child.rs` |
| 2026-11-02 | **SECOND LAYER: a parent-exported `HUNCH_MODE` never reaches the judge child.** The child spawn removes `HUNCH_MODE` from the inherited environment (`.env_remove`) before `exec`. **Why:** belt-and-braces beside the config fix — a value the session's parent chose must never become the child's. | Read in `crates/jack-dynmem/src/judge_child.rs` (`LibraryTransport::spawn`) and graded by `judge_child::tests::a_parent_hunch_mode_never_reaches_the_judge_child`, which exports `HUNCH_MODE=library` in the process environment, spawns the fake child, and asserts what the CHILD observed (`unset`) while the judge still answers. That test is red before the fix (the child observed `library`). | — (unit fixture) | `crates/jack-dynmem/src/judge_child.rs` |
| 2026-11-02 | **Jack's judge reads only Jack's own transport key.** `JUDGE_MODE_KEYS` is `["JACK_JUDGE_MODE"]`; `HUNCH_MODE` is Hunch's own judging mode and is never consulted as a Jack transport choice, under any alias. With only the foreign key exported, `judge_config_with` resolves `JudgeMode::Http` and reports `mode_explicit = false`; Jack's own key still wins beside a contradictory foreign value. | Read at the branch point in `crates/jack-dynmem/src/judge.rs` (`JUDGE_MODE_KEYS`, `judge_config_with`) and graded by `judge::tests::a_foreign_hunch_mode_never_selects_jacks_transport`, which models an environment exporting only `HUNCH_MODE=library` through the real resolver. That test is red before the fix (the export selected `Library`) and green after. | — (unit fixture) | `crates/jack-dynmem/src/judge.rs` |
| 2026-11-02 | **A judge that cannot answer is never a silent fail-open: one startup round-trip runs at session resolution and a failure is written LOUDLY.** `SessionJudge::resolve` probes the library arm once with `startup_smoke` — one real `judge()` call on a known yes/no check. Success is `JudgeHealth::Available`; no calibrated verdict is `JudgeHealth::Unavailable(reason)` plus a `STARTUP SMOKE FAILED: judge UNAVAILABLE …` line on Jack's own dynmem sink, and the CLI surfaces the same reason on its pre-screen line. The HTTP arm is `NotProbed` by design: its per-call path already names every failure, and a boot-time network probe would tax every session. | Read in `crates/jack-dynmem/src/thread_judge.rs` (`startup_smoke`, `SessionJudge::resolve`, `unavailable_reason`) and `crates/jack-cli/src/sage_node.rs` (`hunch_unavailable_notice`); graded by `thread_judge::tests::the_startup_smoke_reports_availability_and_names_a_failure` (one check, one call; failure loud + `UNAVAILABLE`) and `judge_child::tests::{the_startup_smoke_reports_an_answering_child_as_available, the_startup_smoke_reports_a_dead_child_as_unavailable_and_loud}` (real child process). | — (unit fixtures) | `crates/jack-dynmem/src/thread_judge.rs`; `crates/jack-dynmem/src/judge_child.rs` |
| 2026-11-02 | **The session's judge firing is visible as ONE counter line at session end.** A `CountingTransport` wraps the session transport (both arms) and increments `calls` for every call that reaches it — an errored call still counts — and `verdicts` only for a non-null calibrated verdict. The line `[hunch] judge counters: calls=<n> verdicts=<m>` is written once, from the counters' `Drop` (the last session handle), so it is cheap and non-blocking and a dead judge reads as `calls=0 verdicts=0` rather than silence (#455's baseline). **The startup smoke is deliberately NOT counted:** it runs on the inner transport before the counting wrapper exists, so a reachability probe never inflates the session baseline. | Read in `crates/jack-dynmem/src/thread_judge.rs` (`JudgeStats`, `CountingTransport`, `SessionJudge::resolve`); graded by `thread_judge::tests::the_judge_counters_separate_calls_from_verdicts` (2 answered + 1 error ⇒ `(3, 2)`) and `…::the_session_counters_line_is_written_once_at_drop` (exactly one line, stable field names, and a never-called judge reports `calls=0 verdicts=0`). | — (unit fixtures) | `crates/jack-dynmem/src/thread_judge.rs` |
| 2026-11-02 | **The release lock no longer carries the foreign key.** `bundle.lock` drops the dangling `HUNCH_MODE=library` row; the lock pins the Hunch release (`HUNCH_TAG`/`HUNCH_SHA`/`HUNCH_REQUIRED`) and Hunch's mode stays where the #224 contract puts it — in the installed managed config file. Nothing reads `HUNCH_MODE` from the lock (read `ops/bundle-pin-check.sh`, `ops/sage-bundle-gate.sh`, `ops/release.sh`). | Read `bundle.lock` and its consumers in `ops/`; no consumer resolves `HUNCH_MODE`. | — (config artifact) | `bundle.lock` |

# Provenance — dynmem — the bundled Hunch judge moves to v2.1.0 (#455)

**Jack's own design, established by reading Jack's own tree and by unit/contract tests.** Nothing
here is ported or observed from the reference CLI. The change is a plain dependency bump (not an
A/B experiment): the pin moves to the v2.1.0 release tag, the parser accepts v2's additive result
keys, the spawn keeps the agent's own LLM environment out of the judge child, and the bundled
child keeps reasoning off unless its managed file opts in. **Compiled in CI only — this host never
compiles.**

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-03 | **The bundled judge is pinned to the v2.1.0 release tag and its full sha.** `bundle.lock` carries `HUNCH_TAG=v2.1.0` / `HUNCH_SHA=ebf197407efbc2a1b405366d36ae00b3f98d1f56`, and `ops/build-hunch-zipapp.sh` uses the same pair as its defaults. The CI `hunch-zipapp` job invokes the script with no tag/sha argument, so the build reads the pinned pair from the script, never a moving branch; the script additionally refuses unless the tag resolves to that exact commit. | Read `bundle.lock`, `ops/build-hunch-zipapp.sh` (the `TAG`/`SHA` defaults and the tag→commit guard) and the `hunch-zipapp` block in `.gitlab-ci.yml` (it calls `bash ops/build-hunch-zipapp.sh --out ...` with no `--tag`/`--sha`); the job's own `--version` line is the runtime witness. | — (release input) | `bundle.lock`; `ops/build-hunch-zipapp.sh` |
| 2026-11-03 | **Jack reads v2.1.0's `answer` / `probability` / `reasoned` result keys without changing its decision axis.** `parse_yes_no_results` reads `p_yes` first (v1.6.2 and v2.1.0 yesno both carry it) and falls back to `answer` + `probability` only when `p_yes` is absent. `probability` is the confidence of the ANSWER, not P(yes): `answer:"no"` at `probability:0.9` is P(yes)=0.1. `answer:null` (under the caller's floor) is not a verdict, and `probability` without `answer` is never guessed at. `reasoned` is informational. No result struct uses `deny_unknown_fields`, so the extra keys are not rejected. | Read at the branch point in `crates/jack-dynmem/src/judge.rs` (`read_p_yes`, `parse_yes_no_results`, and a search of `crates/jack-dynmem` for `deny_unknown_fields` yielding none); graded by `judge::tests::parse_accepts_the_v2_answer_probability_and_reasoned_payload`, which feeds the real v2 yesno shape, an answer-only payload, the `answer:"no"` inversion, and the two non-verdict shapes. | — (unit fixture) | `crates/jack-dynmem/src/judge.rs` |
| 2026-11-03 | **Hunch v2 never discovers Jack's judge from the agent's own `ANTHROPIC_*` / `OPENAI_*` / `LLM_*` environment.** The bundled `--config` child removes every agent-LLM name in Hunch v2's endpoint/key/model discovery lists (`_LLM_ENV` in `ops/hunch-zipapp-main.py`) before the library reads them, so the managed config file (or Hunch's own `HUNCH_BACKEND_*`) is the only source of endpoint, key and model. A managed file that names no endpoint therefore fails open instead of silently judging through the session's provider. The scrub lives in the child entry, not in the exported Rust source, so the product tree stays vendor-clean (`ops/` is excluded from the GitHub export). `HUNCH_MODE` keeps its own #454 Rust-side scrub. | Read in `ops/hunch-zipapp-main.py` (`_LLM_ENV`, `run_child`); graded by `ops/hunch-child-contract-test.py`, which drives the real archive twice: with Jack's endpoint and `ANTHROPIC_BASE_URL` exported, Jack's endpoint gets the one call and the agent stub gets NONE; with no Jack endpoint, the child returns a JSON-RPC error and the agent stub still gets NONE. The agent stub's `POST` records any call and returns 500, so a regression is a counted hit, not an inferred one. | — (contract fixture) | `ops/hunch-zipapp-main.py`; `ops/hunch-child-contract-test.py` |
| 2026-11-03 | **The bundled child answers in one token unless its managed file opts into reasoning.** `ops/hunch-zipapp-main.py`'s `--config` child passes `reasoning="off"` to Hunch v2 when the managed config names no `reasoning`; an explicit `reasoning` value (`on`, `auto`) in the file, or a per-call `params.reasoning`, wins. This keeps a CPU-only install from switching on v2's thinking path by default. | Read in `ops/hunch-zipapp-main.py` (`run_child`: `reasoning = config.get("reasoning") or "off"`) and checked by `ops/hunch-child-contract-test.py`, which runs the real archive and now requires each result to carry `reasoned` (with `reasoning=off` the contract's calls are one-token, so the flag is `false`). | — (contract fixture) | `ops/hunch-zipapp-main.py`; `ops/hunch-child-contract-test.py` |

# Provenance — dynmem — a debug-only capture of every judge request unblocks the bundled-Hunch bump (#455)

**Jack's own design.** The bundled Hunch judge is being bumped from v1.6.2 to v2.1.0, and that
bump is held until a no-regression replay runs on **real** `judge()` requests. No request was ever
captured, so this row records the seam that captures them: the exact payload Jack sends, written
once per request to a local, size-capped JSONL file that a replay can consume. Nothing here is
ported or observed from the reference CLI. **Compiled in CI only — this host never compiles.**

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-02 | **Every judge request is captured once as one JSONL line, in the exact shape the judge receives, and capture is default-off.** The library transport records `{id, context, checks, [effort]}` from the same `request_value` object it writes to the child's stdin (the id is the JSON-RPC request id); the HTTP arm records its request body (no correlation id exists there, so none is invented). `capture_path` resolves `JACK_JUDGE_CAPTURE` first, then — only under `--debug` — `~/.jack/debug/judge-capture.jsonl`; absent both, no path and no I/O. A file is capped at 5 MiB: an append that would cross the cap (including one oversized line) is refused, so the capture is a fixed prefix and never grows unbounded. The file holds session content and is local-only (its name is gitignored; nothing ships or embeds it). | Read in `crates/jack-dynmem/src/judge_capture.rs` (`capture_path_from`, `request_record`, `append_capped`), wired at `crates/jack-dynmem/src/judge_child.rs` (`LibraryTransport::with_debug_sink`, `ChildHandle::exchange`) and `crates/jack-dynmem/src/judge.rs` (`judge_yes_no`, the HTTP arm). Graded by `judge_capture::tests::{capture_is_off_by_default, the_env_path_wins_over_the_debug_default, debug_defaults_under_the_config_home, a_record_is_the_request_body_plus_an_id_when_given, each_request_is_one_json_line, the_capture_stops_at_the_size_cap, a_single_line_larger_than_the_cap_is_dropped}` and `judge_child::tests::the_capture_record_is_the_json_rpc_request_payload` (the record built from the real `request_value`). | — (debug-only capture) | `crates/jack-dynmem/src/judge_capture.rs`; `crates/jack-dynmem/src/judge_child.rs` |

# Provenance — dynmem — memory supersession: the REPLACES gate on the write (#456)

**Established by executing running software, not by reading the reference.** The SAGE node was a
**scratch** `sage-gui` started on its own `SAGE_HOME` under `/tmp` with its own ports, driven by signed
HTTP from throwaway Ed25519 keys generated for the probe; the judge was the **real pinned
`hunch.pyz` v2.1.0** driven over its `--config` JSON-RPC against an in-process OpenAI-compatible stub
backend that forces the label distribution. Both were launched through `/tmp/jack-fleet/probe-run`, the
fleet-wide one-at-a-time interlock. No reference-CLI source file was opened (`reference.lock` policy
`behavioral-oracle`); the code claims below were read in **Jack's own** tree. **Compiled in CI only —
this host never compiles.**

The observed SAGE build **is** the held pin (`sage-version.lock` `SAGE_TAG=v11.25.4`,
`SAGE_SHA=dca0a1cd93…`), so these rows do not advance it.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-11 | **Threshold on `p_yes`, never on `probability` — reading `probability` inverts the gate.** A forced-`no` REPLACES check returns `{"p_yes":0.05,"answer":"no","probability":0.95}`: `probability` is the confidence of the *answer*, not P(yes), so a gate keyed on `probability` at 0.9 would fire on a non-replacement. | Real `hunch.pyz` v2.1.0 over `--config` JSON-RPC, stub backend forcing each label; request/response pairs recorded verbatim (a1/a2). | `docs/spec/dynmem/memory-supersession.md` §2.1 | `conformance/fixtures/hunch/replaces-check-v210.txt` |
| 2026-11-11 | **`answer:null` (below the caller's `min_probability`) means keep-as-is.** At floor 0.9 a `p=0.55` check returned `answer:null` while an in-band `p=0.97` returned `"yes"`; the null is a shrug, not a "no" and not a pin/retire decision. | Same harness, the floor arm (b1/b2/b3). | `docs/spec/dynmem/memory-supersession.md` §2.2 | `conformance/fixtures/hunch/replaces-check-v210.txt` |
| 2026-11-11 | **`replaces_memory_id` is not a submit field; realised replacement is a four-call protocol.** GET old → `POST /v1/memory/submit` with an ordinary body → poll the new record to `committed` → `POST /v1/memory/{id}/challenge`, and the old record becomes `deprecated` on one strike. A body carrying `replaces_memory_id` supersedes nothing. | Signed HTTP against a scratch `sage-gui v11.25.4` at the held pin; the four calls executed end to end with the before/after record reads (F2 (a)–(d)). Corroborated by `conformance/ab/replaces/RESULTS.md:31`, where the field-based A/B realised **0/78 in both arms**. | `docs/spec/dynmem/memory-supersession.md` §4 | `conformance/fixtures/beast/sage-replaces-fourcall.txt` |
| 2026-11-11 | **The node does not hide deprecated records — the client filter is the entire guarantee.** With no `status_filter`, recall returned **both** superseded records (`total_count:2`, both `deprecated`); with `status_filter:"committed"` it returned `0`. Jack's recall requests `committed` (`crates/jack-sage/src/wire.rs:170` `OBSERVED_STATUS_FILTER`, used at `:1698`), so dropping the stale fact is Jack's constant, not the node's behaviour. | Same scratch node, the four search filters compared directly. | `docs/spec/dynmem/memory-supersession.md` §4.1, §5 | `conformance/fixtures/beast/sage-replaces-fourcall.txt` |
| 2026-11-11 | **The substitution decision is 100% Jack's — the node will not check it, and will happily deprecate the newer record.** The reverse challenge (challenging the *newer* record) also returned 200 and deprecated it, so a gate that gets the direction wrong silently loses the current fact as a lost update. | Same scratch node, the reverse-challenge arm. | `docs/spec/dynmem/memory-supersession.md` §6 | `conformance/fixtures/beast/sage-replaces-fourcall.txt` |
| 2026-11-11 | **The `--config` child accepts five check kinds and refuses the rest.** `invalid_request: check '<id>': kind must be one of yesno, pick, scale, tags, sort` for an `extract` kind. REPLACES needs none of the exotic kinds — it is a plain `yesno`. | The #457 capture, re-read here for the kind surface this page's shape sits in; real archive, no stub. | `docs/spec/dynmem/memory-supersession.md` §2.4 | `conformance/fixtures/hunch/extract-v210-not-a-kind.txt` |

# Provenance — dynmem — a fresh install's judge child inherits Jack's own LLM endpoint (#511)

**Jack's own design, established by reading Jack's own tree and by the real v2.1.0 archive.** Nothing
here is ported or observed from the reference CLI. J1 reproduced the defect twice on v0.2.0: a fresh
install writes a managed config with no endpoint (`install.sh` writes `{}`), the spawn maps no
`JACK_*` gateway to the child, and the bundled child — which scrubs the agent's
`ANTHROPIC_*`/`OPENAI_*`/`LLM_*` discovery names (#455) — answers `no LLM endpoint`, so the turn is
blocked by `StopGatePrevented`. The child does read Hunch's own explicit `HUNCH_BACKEND_URL` /
`HUNCH_BACKEND_KEY`, so the spawn fills those from Jack's gateway only where the deployment left them
unset. **Compiled in CI only — this host never compiles.**

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-06 | **PRIMARY: the judge child inherits Jack's endpoint and key as `HUNCH_BACKEND_*`, never overriding an explicit deployment value.** `LibraryTransport::spawn` applies `inherited_backend_env` to the child `Command`. Precedence, highest first: (1) the managed config file's `base_url`/`url`/`api_key`/`backend.*` — the zipapp passes those into Hunch explicitly; (2) an explicit `HUNCH_BACKEND_URL`/`HUNCH_BACKEND_KEY` already in the inherited environment — only a **missing** name is filled; (3) Jack's own `JACK_BASE_URL`/`JACK_API_KEY`, whose names come from `jack_config::BASE_URL_KEYS`/`API_KEY_KEYS`. | A/B on the real v2.1.0 archive (`/tmp/g457/hunch.pyz`, `hunch v2.1.0+ebf19740…`), minimal `env -i` child, in-process OpenAI-compatible stub answering a constrained Y at `logprob:0.0`: with `JACK_*` only the child answered `{"error":{"code":"invalid_request","message":"no LLM endpoint: set HUNCH_BACKEND_URL (or ANTHROPIC_BASE_URL / OPENAI_BASE_URL)"}}`; with `HUNCH_BACKEND_URL`/`_KEY` exported the same call returned `{"results":{"smoke":{"p_yes":1.0,…}}}`. Graded in-tree by `judge_child::tests::a_jack_only_environment_yields_a_smoke_verdict` (fake child fails the smoke exactly when `HUNCH_BACKEND_URL` is unset) and `…::an_explicit_hunch_backend_is_not_overwritten_by_jacks_own` (the child observes the deployment values), plus `…::jack_backend_fills_only_names_the_deployment_left_unset` for the three-level precedence. The real-archive seam is `crates/jack-dynmem/tests/hunch_e2e.rs::a_jack_only_environment_reaches_the_bundled_hunch`, run by the CI `hunch-zipapp` job. | — (defect fix, not a reference observation) | `crates/jack-dynmem/src/judge_child.rs`; `crates/jack-dynmem/tests/hunch_e2e.rs` |

# Provenance — dynmem — one slow judgement must not evict the warm judge child (#514)

**Jack's own defect, reproduced by J1 in this lane.** Nothing here is ported or observed from the
reference CLI: the judge child is operator-authored (#224). J1 recorded the cascade on the installed
in-process child (`jack-hunch` → `python3 …/lib/jack/hunch.pyz`): a single slow judgement returned
`Err(())` from `ChildHandle::exchange`, `LibraryTransport::judge` dropped the handle (killing the
child), and every later site — thread judge, sufficiency judge, auto-dispatch, the stop gate —
spawned cold inside its own judgement budget. The debug sink showed a fresh `[hunch] spawn` before
each `verdict: FAILED (timeout/desync …)`, then healthy verdicts once the child stayed warm; the
blocked turn was `stop-gate: axis=U decision=unavailable`. The reported cold start was **3.4 s
idle**, longer under load, against a 20 s `DEFAULT_JUDGE_TIMEOUT_MS` that covered spawn + exchange
together. **Compiled and tested in CI only — this host never compiles or runs `cargo test`.**

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-09 | **PRIMARY: a timeout keeps the child; only a desync drops it.** `ChildHandle::exchange` now matches replies by JSON-RPC `id` in a loop, discarding a late reply to an earlier timed-out request, so a slow model does not become a desync. `judge` keeps the handle on `ExchangeFailure::Timeout` (a late reply is matched away) and drops it only after `MAX_CONSECUTIVE_TIMEOUTS = 2` in a row (a wedge bound, so requests cannot accumulate until the child's stdin pipe fills). An IO error, EOF, malformed line, or uncorrelated reply is `ExchangeFailure::Desync` and still drops the child. | J1's cascade above; in-tree by `judge_child::tests::a_slow_judgement_times_out_without_evicting_the_child` (slow first reply → timeout, then the SAME child answers; spawn log stays at 1) and `…::a_timeout_is_fail_open_and_drops_the_child` (first timeout keeps, second consecutive timeout drops, the call after respawns once). | — (defect fix, not a reference observation) | `crates/jack-dynmem/src/judge_child.rs` |
| 2026-11-09 | **The cold-start budget is separate from the judgement budget.** A child that has not yet answered gets its own `DEFAULT_SPAWN_TIMEOUT_MS`, capped by the caller's judgement budget (`min(spawn, judgement)`) so a cold call never overruns the caller's ceiling; a warm child gets exactly `timeout_ms`. Exceeding it is recorded via `spawn_failure()` and written LOUDLY to the debug sink as `cold start: no first answer within N ms (spawn budget X ms, judgement Y ms)`, distinct from a slow judgement; the child is kept. A spawn that fails at `exec` is likewise recorded (`spawn: …`) and written as `spawn: failed: …`. Do not raise the 20 s judgement timeout — the defect is the shared window, not its size. | In-tree by `judge_child::tests::a_cold_start_is_bounded_separately_and_fails_loudly` (spawn bound 50 ms cuts a never-answering child inside a 5 s judgement budget; cause names both numbers; sink carries the line; child kept) and `…::a_fast_none_names_the_spawn_cause` (the EACCES spawn failure is both recorded and on the sink). | — | `crates/jack-dynmem/src/judge_child.rs` |
| 2026-11-09 | **The spawn line names the transport actually in effect.** `transport_mode` no longer returns `cfg.mode` (which defaults to `http`): it applies the same policy as `thread_judge::effective_mode` — an explicit mode wins; otherwise an available provision selects the in-process `library` child. The installed case therefore logs `transport=library`, not `transport=http`. | J1 reports the wrong word on the installed child, and it sent the investigation at the HTTP judge service first; in-tree by `judge_child::tests::the_spawn_line_names_the_effective_transport` (`mode_explicit=false`, `cfg.mode=Http`, provision installed → sink says `library`, never `http`). | — | `crates/jack-dynmem/src/judge_child.rs` |

**Unmeasured here.** The 3.4 s cold start is J1's measurement on the lane's box, not re-measured in
this MR; the fix bounds and separates the budgets, it does not claim a new cold-start value. The
pre-existing #275 ceiling contract (`ANSWER_CEILING_MS = 120_000`) is unchanged, so a loaded runner
still delays rather than fails the happy-path tests; the new cold-start tests use a small
`with_spawn_timeout_ms` seam so they measure the budget boundary, not the runner.

# Provenance — dynmem — an explicit `JACK_DYN_MEM_DEBUG_FILE` wins over `--debug` (#517)

**Jack's own design, established by reading Jack's own tree and by a unit test.** Nothing here is
ported or observed from the reference CLI. The defect is operator-reported at #517: `--debug`
unconditionally published its flag-derived sink path into the process environment, overwriting a
non-empty `JACK_DYN_MEM_DEBUG_FILE` the operator had already set, so the dynmem tier's diagnostics
went to the flag path instead of the operator's chosen file. **Compiled in CI only — this host
never compiles.**

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-09 | **PRIMARY: an explicit non-empty value wins over the flag-derived default.** `debug_file_env_is_unset` returns `false` for a non-empty value and `true` for unset/empty; the `--debug` sink block calls `set_var` only when it is `true`. `jack_config::env_first_set` already skips empty values, so a resolved value at that point is a non-empty operator choice and is never overwritten; an unset or empty value is still filled by the flag path. | Read at the branch point in `crates/jack-cli/src/main.rs` (`debug_file_env_is_unset` and the guarded `std::env::set_var`); graded by `debug_env_tests::explicit_wins_and_only_an_unset_or_empty_slot_is_filled` (explicit preserved; `None` and `""` filled). | — (Jack-internal rule) | — (unit fixture) |

**Non-coverage.** The startup debug line and the provider/agent sink installation still follow the
`--debug`/`--debug-file` path; #517 governs only the env publication that the dynmem tier resolves
its own sink from, not the flag's own sink file.

# Provenance — dynmem — library-mode judge provisioning, an unwritable config and a zipapp child (#681)

**Jack's own design; the deployment shape is a field report, not a reference observation.** The
judge is operator-authored (#224, `224-judge-mode.md`), so the clean-room discipline is not engaged
and there is no reference-CLI behavior to pin. What #681 records is the **provisioning contract** for
the one judge transport that works with no local model and no local judge service, taken from the
KAI-online container integration of 2026-11-24 (green in CI), plus two defects that report exposed:
a managed config the agent cannot write, and a child path naming the bundle's `hunch.pyz`. Both were
silent, because the transport is fail-open by contract (#679) — the turn stayed green and the judge
simply never answered. The mechanism below is a tree-read of Jack's own sources; no fresh container
was built from this tree. **Compiled in CI only — this host never compiles.**

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-24 | **Library mode is the transport for a deployment with no local model.** `JACK_JUDGE_MODE=library` selects [`JudgeMode::Library`]: one warm child per transport over newline-delimited JSON-RPC on stdin/stdout, spawned on the first judgement, killed when the transport drops. There is no daemon, no port and no service — it dies with the session. `http` (the default) is one `POST <url>/v1/judge` to a per-machine service that needs a local model behind it. `library` is Jack's transport word, never written into the child's `mode` key, which carries Hunch's own judging mode (`one_token`). | The field report's working configuration, cross-read against the mode seam ported in #224. Graded by `judge::tests::mode_resolves_to_library_only_on_an_explicit_value` (existing) and stated as the page's §1-§2. | `docs/spec/dynmem/judge-library-mode.md` | — (no fixture: the contract is a deployment shape, not a wire behavior) |
| 2026-11-24 | **An unwritable managed config is named at startup, not discovered as a silent outage.** The managed config is rewritten on every spawn, so a root-owned file under the install prefix fails that write with `EACCES`; the child's stderr is nulled and the judge is fail-open, so the session went quiet. `managed_config_writable` probes the file for write at session resolution, **before** the startup smoke, opening for write only — never truncating, creating or altering a byte — and `managed_config_write_reason` builds a message with the path, the OS error and the knob. `SessionJudge::resolve` short-circuits the smoke on a probe failure, so the pre-screen `Hunch judge UNAVAILABLE` notice prints *that* reason. | The field report's `EACCES`, found by reading the spawn path in the source. Graded by `judge_child::tests::an_unwritable_managed_config_is_detected_without_writing` (the probe writes no byte) and `thread_judge::tests::an_unwritable_managed_config_is_named_at_startup` (the resolve arm short-circuits the smoke). | `docs/spec/dynmem/judge-library-mode.md` §9 | — (unit fixtures) |
| 2026-11-24 | **`JACK_JUDGE_CHILD` may name the zipapp, run through an interpreter with the shim's own precedence.** `hunch.pyz` has no shebang and no exec bit, so the previous `Command::new(<path>)` was refused by the OS; the judge went silent. `child_command` now applies the `jack-hunch` shim's three arms: a **directly executable** child is exec'd exactly as before; a **zipapp** runs through the bundled interpreter (`<exe_dir>/../lib/jack/python/bin/python3`), then a host `python3` on `PATH`; and with neither, the spawn is **refused** with a cause naming the file, the missing interpreter and the knob, rather than handed to `execve` for an `EACCES` that describes a permission bit and not the mistake. The interpreter is anchored on the **running binary's** directory — the same anchor `JudgeProvision::with_exe_defaults` uses to find the child at all — because `<prefix>/lib/jack/hunch.pyz`'s own parent cannot name the prefix. Zipapps are recognized by `.pyz` extension, consulted only *after* the executable test has declined the direct arm. | The field report's first failure, plus `install.sh`'s `jack-hunch` shim as the precedence of record. Graded by `judge_child::tests::a_directly_executable_child_is_executed_exactly_as_before`, `a_zipapp_child_runs_through_the_bundled_interpreter`, `a_zipapp_child_falls_back_to_a_host_python3`, and `a_zipapp_with_no_interpreter_is_fail_open_and_names_the_cause`. | `docs/spec/dynmem/judge-library-mode.md` §9 | — (unit fixtures: fake children over real pipes, offline) |

**The fail-open floor is unchanged (#679).** Every path above that produces no verdict — a missing
provision, an unwritable managed config, a child no interpreter can run, a spawn/write/read error, a
timeout, malformed JSON, an id mismatch, a JSON-RPC `error` — returns `None`, so the tier is a quiet
no-op and the turn ends normally. The two hardening items are **diagnostics**: they make a
provisioning mistake loud and by name, never a new way for a turn to fail.

**Observed vs unobserved.** *Read*: the spawn precedence and every failure arm in
`crates/jack-dynmem/src/judge_child.rs`, and the resolve/probe wiring in `thread_judge.rs`.
*Reported, and green in CI there, but not reproduced from this tree*: the whole deployment shape —
the working container configuration, the `EACCES`, and the `.pyz` spawn failure. *Deliberately not
claimed*: that a spawn refusal's cause reaches the human-facing startup line. It does not — the cause
reaches the `--debug` sink as `verdict: FAILED to have a child: <cause>`, and `startup_smoke`'s
`JudgeHealth::Unavailable` stays generic because it judges a verdict and never reads
`spawn_failure()`. The page's §5 says so.

**Trap this change re-paid for.** A near-miss `JACK_JUDGE_MODE` resolves to `http` (fail-safe, by
design), so a container that misspells it posts to a service that is not running and gets no judging
at all. Provisioning must be checked through §7's three checks, not inferred from a green turn.

# Provenance — dynmem — the companion's interrupt, and the bound that it never touches the answer (#711 S4)

**Jack's own design, graded against the spec's own bound.** S4 adds no reference behaviour to port:
its contract is `docs/spec/dynmem/companion.md` §3 (interrupt is reserved for mid-turn work, never
the final answer; "that is the operator's bound and it is absolute") and the S4 stage row at
`:242` ("interrupt for mid-turn work only (T4 among the triggers)", done when the A/B shows the
answer-never-interrupted bound proven). The bound is graded from the inside too, and the first arms
written for S4 failed it: an escalation is judged on the turn's **last** tool result, so its
interrupt was taken at the assembly that builds the answer request, counted, cancelled nothing
(there is no in-flight call to stop between calls) and rode a request with no successor. The frame
reported an interrupt and not one byte of the answer had changed. The loop now rolls such a firing
back (`SteerDesk::roll_back_interrupt`) when the reply proves to be the answer, recounting it as
the suppression it was, and commits a take that a following tool call proves was mid-turn
(`commit_interrupt`). The reference `node dist/cli.mjs` has no companion, so
there is nothing to observe on it and no conformance fixture to capture. What is pinned instead is
that each arm can go RED, and — for the bound, the one thing §3 forbids breaking — that the answer
still arrives.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-28 | **An ignored steer escalates to exactly one interrupt, and the answer still arrives (#711 S4).** T1 fires, the steer is delivered on the next provider request, and the same failure returns behind a directive the model has already been given — the escalation's entire precondition, reachable on a scripted gateway. These arms run the `EscalatedPastTheFence` script, which leaves one further `Bash` failure before the answer so the interrupt has a request to be applied at; the argument counts are identical (T1 is latched on its second firing), so this is the same condition the fence arm holds, only with the one thing the fence lacks: a successor request. The first firing must still ride as one steer (`steers == 1`, so the escalation is a SECOND action and not a replacement), the repeat must escalate (`interrupts == 1`), and nothing downgrades to an advise. **The bound is asserted first, on every escalated arm:** the interrupt is lead-attributed, so it cancels nothing and the model's answer must still be in stdout; an arm that ended without it means the interrupt withheld the user's answer. `s4_arms_without_s3_and_still_escalates` pins the arm site's OR — interrupt on with steer off must still escalate, so S4's evidence cannot depend on S3 also being on. | Jack-internal: three `CARGO_BIN_EXE_jack` arms in `crates/jack-cli/tests/companion_steer_711.rs` against a scripted mock gateway (no egress), green on the Jetson with the `live-transport` feature (13 passed, 0 failed) | `docs/spec/dynmem/companion.md` §3 (the interrupt bound), §8 S4 row | — (inline scripted arms, no conformance fixture) |
| 2026-11-29 | **An interrupt raised with nothing but the final answer left does NOT fire, and the same condition DOES fire when a request remains (#711 S4, the operator's absolute bound).** `s4_the_final_answer_is_fenced_from_the_interrupt` runs the escalation so that its second firing lands on the turn's last tool result: the answer is the next thing the model emits, the fence holds the interrupt, `interrupts == 0`, and the model's answer reaches stdout intact. The zero is made attributable three ways rather than one: the steer still rode (`steers == 1`, so the fence withholds the escalation and not the trigger's first action), the escalation was SEEN (`suppressed >= 1`, so it is not a desk that never repeats), and the retraction is on the wire as `event=interrupt action=rolled_back reason=the_final_answer` — a bare zero cannot tell a fence from a stage that never fired. `s4_the_same_condition_interrupts_when_a_request_remains` is the negative control: the same script and switches one call further on, where a request remains after the escalation, and there `interrupts == 1`. Both halves of the fence were proved load-bearing by breaking them — removing the rollback fails the fence arm only, neutering the commit fails the control only, so neither can be deleted without a red. | Jack-internal: two `CARGO_BIN_EXE_jack` arms, same file and gateway; the rollback's unit half is `a_rolled_back_interrupt_is_recounted_as_a_suppression` and `a_rollback_with_no_firing_is_free` in `crates/jack-core/src/companion_steer.rs`. Green on the Jetson (13 passed in the CLI file, 1303 in the jack-core lib, `clippy --workspace --all-targets -D warnings` clean) | `docs/spec/dynmem/companion.md` §3 (the absolute bound) | — (inline scripted arms) |
| 2026-11-28 | **The switch gates it, and OFF restores S3 byte for byte (#711 S4).** `s4_off_leaves_the_ignored_steer_suppressed` runs the identical script and identical S3 switch with `JACK_COMPANION_INTERRUPT` absent: the first firing still steers once, nothing is counted as an interrupt, and the ignored repeat is held as SUPPRESSED — the exact count the interrupt replaces. Gating on the script alone would prove nothing, and asserting `suppressed >= 1` stops the control passing on a script that never repeated at all. The switch defaults OFF, so this is what every existing turn still does. | same arms, OFF contrasted against the identical ON script | `docs/spec/dynmem/companion.md` §8 (`JACK_COMPANION_INTERRUPT`, default OFF) | — (inline scripted arms) |

**Non-coverage:** no A/B yet. The stage's stated exit criterion (`:242`) is an A/B on passes and
time, which needs a built binary, a live node and a model endpoint — none of which exist in CI. This
row pins the *mechanism* and the bound; the pass difference is unmeasured until the S2+S3+S4 arm is
run, and `conformance/ab/flag-gated/PROTOCOL.md` is its pre-registration.

# Provenance — the T2 call identity (#711, #696)

**Measured, then implemented.** The waste population below comes from the block-5 **control** arm
behind #696 (82 trials, `~/jack592/tb/jobs/block5-control/*/agent/jack-debug.txt` on
`fdef-mac-mini`; counts taken from that log, never from transcripts). The module implements the
"identical" and "near-identical" cuts the analysis ranked, and nothing else.

## The population this exists for

Rounds spent on **passing** trials, by shape, in that arm:

| Shape | Rounds | Cut by this module |
|---|---|---|
| Re-read of a path already read, unchanged | 205 | `Waste::Reread` |
| Near-identical command (same body, one token differs) | 169 | `Waste::NearRepeat` |
| Immediately repeated identical command | 104 | `Waste::Repeat` |
| Inspection burst after a write (`JACK_VERIFY_SKIP_VERIFIED`) | 37 | no — that is the verify switch |
| Long model round with no tool call | 10 | no — stall terminator |
| Failed command retried with no change (T1) | 4 | no — T1 already covers it |

Total **378 rounds** of pure speed. T2 could see none of the first three: `CompanionEvent::ToolCall`
carried a `name` and no input, so two `Read`s of different files were one signature.

## The rule, and why it is not just "same call twice"

An identity alone over-fires. `make`, `make`, `make` is a rebuild loop, and a re-read after a write
is a *necessary* read, so both would be cut wrongly. The desk therefore holds a **generation**,
bumped by any state-changing call, and:

- a re-read of `P` counts as waste only if nothing wrote `P` since it was last read;
- a repeat counts as waste only if the generation has not moved since that identity was last seen.

A write through a shell redirect, `sed -i`, `mv`/`cp`/`rm`/`tee`/`touch`/`chmod`/`mkdir`, a heredoc
or a package install all bump it. `/dev/null` excluded, so `./build > /dev/null` stays repeatable.

## Bounds, named rather than assumed

- Mutation detection is a **marker scan**, not a shell parse. `git checkout`, `patch` and any other
  unmarked mutation miss, and a re-read after one is called waste — the error is a missed
  suppression, never a false one on a path that was not written.
- A quoted word directly after a flag is that flag's pattern, not a path, so `sed -n '1,20p' f`
  yields `f` alone. A pattern-only `grep` therefore contributes no path and cannot fire a re-read.
- The pure module holds no bus, clock or lock. It is judged on a pure API; the wiring into T2 passes
  it the event's own input and nothing else.

## Wired, and the fallback that keeps the old arms honest

`CompanionEvent::ToolCall` carries the call's `input`. T2 reduces it with
`companion_identity::canonical` and asks the desk; a `Waste` is the trigger. A call whose input is
`null` instead takes the **old name-level signature**, so every arm written before the identity
keeps exactly the behaviour it was written against and a null input is not silently read as "the
same call as the last one".

A success clears the repeat chain — T2 is a repeat with no *successful* result in between, which is
why the desk has a `progress` epoch separate from `generation`: a write and a success both end a
repeat, but only a write ends a re-read.

## Established by

`crates/jack-core/src/companion_identity.rs` `mod tests` — 20 arms, including the two the rule
exists for (`a_re_read_after_a_write_to_that_path_is_not_waste`,
`a_repeat_after_a_state_change_is_not_waste`) and their negative controls (a write to a *different*
path still leaves a re-read as waste).

`crates/jack-core/src/companion_steer.rs` `mod tests` — three arms on the wired arm itself
(`a_loop_is_the_same_call_not_the_same_tool`, `a_re_read_after_a_write_is_not_waste`,
`a_command_rewriting_a_file_makes_its_re_read_not_waste`), each with the negative half that would
pass if the identity were still the bare tool name.

`crates/jack-cli/tests/companion_steer_711.rs` — the acceptance arms at the **process boundary**,
over a scripted gateway with no egress: `t2_reread_of_an_unchanged_file_steers_once` (a real file
read twice, steered once) and `t2_reread_after_a_write_is_not_a_steer` (the identical re-read with
an `Edit` in between, then a second file's pair so the silence cannot pass on a dead desk — the
assertion is the exact suppressed count, 0 meaning dead and 2 meaning the write did not break the
chain).

# Provenance — dynmem — the bench judge that never returned a verdict (#802)

**A field measurement plus a tree-read of Jack's own sources.** The Hunch judge is
operator-authored (#224), so the clean-room discipline is not engaged and there is no reference-CLI
behaviour to pin. What #802 records is a defect in **Jack's own** library-mode judge path, found from
an operator bench run rather than from a fresh container: in the 2026-12-04 speed A/B on
`fdef-mac-mini` (112 trials, amd64 image under Docker Desktop emulation, `JACK_JUDGE_CHILD` →
`/usr/local/bin/jack-hunch`, `judge-managed.json`) the judge never produced a verdict in **any**
trial, so every judge-gated check (done-check, stop-check, verify gates, memory-gate decisions) was
silently OFF in both arms and the published numbers describe the arms without a judge.

Nothing here was inferred from a filename: the backend was probed live and the child was executed
from the run's own prefix. **Compiled in CI only — this host never compiles.**

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-04 | **The failure is "asked and always errored", not "never asked"** (#802). All 112 trials logged `[hunch] STARTUP SMOKE FAILED: judge UNAVAILABLE — …`, 73 also logged `[hunch] judge counters: calls=N verdicts=0`, the child spawned (pid recorded, `transport=library`), and `result.json` carried `metadata: []` — no judge field at all, so nothing downstream could see it. A stopped child would have logged no counters line; `calls=N verdicts=0` means the transport was reached and every call failed | read-only inspection of `~/jack592/bench/speed-ab-20261204/jobs/*/*/agent/jack-debug.log` and `result.json` on the bench host | `docs/spec/dynmem/judge-library-mode.md` §4 | — |
| 2026-12-04 | **The cause is a constrained read against a reasoning backend.** Managed config was `{"mode":"one_token","model":"Qwen/Qwen3.6-35B-A3B"}` — `one_token` plus a thinking model, with **no `reasoning` key**. Measured against the live endpoint: `max_tokens=1` returns `finish_reason=length` with `content=''`; `max_tokens=1` with `chat_template_kwargs:{enable_thinking:false}` returns `'Yes'`; `max_tokens=64` spends the whole budget on 243 characters of `reasoning_content` and still returns empty `content`. The verdict token is never emitted, so no verdict can parse — the smoke then reports UNAVAILABLE in ~1.4 s, not at the 60 s bound its own message blames | live read-only completion probes against that model. The latencies came from the trials' own timestamps | `docs/spec/dynmem/judge-library-mode.md` §4 | — |
| 2026-12-04 | **The real off-switch never reached the child, because it is only reachable behind a default-off flag.** `thinking_off_body` builds `chat_template_kwargs:{enable_thinking:false}`, but the only caller is `env_with_thinking_off`, which is reached only from `plan_for(&provision, probe)` — i.e. only when `JACK_JUDGE_PROVIDER_AUTO` is on. That flag defaults off, so the spawn got `inherited_backend_env` and nothing else. Hunch's own `reasoning: "off"` is `reasoning_effort: "none"` (`HUNCH_EXTRA_BODY` default), which #679 had already measured as *not* the off-switch on this wire | read in-tree at the bench base: `crates/jack-dynmem/src/judge_provider.rs:530` (`thinking_off_body`), `:913-940` (`env_with_thinking_off`), `:960` (`plan_for` → `env`), `crates/jack-dynmem/src/judge_child.rs:1024` (spawn applies `child_env`, which calls `plan().env` only); the zipapp's `effective_extra_body` drops the off-switch unless `deliberate`, and `reasoning` defaults to `"off"` = `reasoning_effort: none` in its managed-config reader | `docs/spec/dynmem/judge-library-mode.md` §4 | — |
| 2026-12-04 | **A trial now records what its judge did, three-valued.** `populate_context_post_run` writes `judge_unavailable` (`True` configured-and-never-answered, `False` it answered, `None` no judge configured), `judge_health` (`unavailable`/`alive`/`off`), `judge_calls` and `judge_verdicts` beside `jack_result`. `None` is kept distinct from `True` so a deliberately judge-off arm does not read as broken; an `off` trial does not count as judged in the share | graded (CI-only) by `judge_health.py selftest` (20 assertions: the 73-trial shape, the alive shape, the off shape, a failed smoke with no counters, respawn summing, one-verdict-is-alive, and the share) and by seven `#802` assertions in `jack_agent.py --selftest`. Run green under the bench venv on the Mac (1144-line copy of the adapter) before this page was written | `docs/spec/dynmem/judge-library-mode.md` §4 | `bench/tbench2-adapter/judge_health.py` |
| 2026-12-04 | **The per-cell gate must pass before an A/B is trusted.** `judge_health.py gate <trial-dir>... --require N` exits non-zero when the alive share is below `N`, and its line names the share first. `report` is the same reading with exit 0. Both are read-only and safe against a finished run | executed on three synthetic trial dirs: `report` exits 0 at `1/3 alive (33%), 1 unavailable, 1 off`; `gate --require 0.9` exits 1; `gate --require 0.3` exits 0 | `docs/spec/dynmem/judge-library-mode.md` §4 | `bench/tbench2-adapter/README.md` |
| 2026-12-04 | **The share is reported where the analysis reads a run, and gates the whole run on its worst arm.** `judge_health.py cells <jobs-dir> [cell...]` walks the layout `analyze.py` iterates and prints one line per cell, so the share sits beside the columns it qualifies rather than in a separate reading someone must remember. Every cell prints, including an empty one. `--require` fails the run on the WORST cell, not the average — an A/B is only as judge-alive as its weakest arm — and a jobs dir with no cells is not a pass | executed on synthetic jobs dirs: a 2-cell run prints `oldent 0/2`, `newent 2/2` and exits 1 on the worst cell at `--require 0.5` despite one cell being 100%; an empty dir prints `(no cells)` and exits 1 | `docs/spec/dynmem/judge-library-mode.md` §4 | `bench/tbench2-adapter/README.md` |
| 2026-12-04 | **Not observed**: a fresh speed-A/B cell with the fix in place, so whether `JACK_JUDGE_PROVIDER_AUTO=1` (or an explicit backend off-switch) actually restores verdicts on that box is **UNMEASURED** end-to-end. The two levers are recorded as the pre-A/B requirement, not as a verified cure | stated as a limit | — | — |
| 2026-12-05 | **The off-switch no longer needs the flag: it is gated on the backend being known to reason.** With `JACK_JUDGE_PROVIDER_AUTO` off there is no `plan_for` at all, so the fragment was unreachable and the defect above was unfixed in the DEFAULT configuration. `backend_is_known_to_reason` answers the gate from **either** source — a probe that measured `thinks_only`, or a model name on the `REASONING_MODEL_PREFIXES` allowlist (`qwen3`, `qwq`, `deepseek-r`, `magistral`, `gpt-oss`, `glm-z`, `kimi`; a router's `vendor/model` suffix is tolerated) — and `child_env` applies `thinking_off_fragment_from_env` whenever it has no plan. A backend neither source names keeps the pre-#802 vector **byte-for-byte**, which is the guard for backends that reject `chat_template_kwargs`. It stays inert for shapes with no chat template (Gemini and the Messages API carry an empty body), and an `HUNCH_EXTRA_BODY` the decision table or the deployment already set is never shadowed — two values for one env key is a latent bug and the operator's value is the deliberate one | the gate and the allowlist are graded in-tree by `judge_provider::tests::only_a_backend_known_to_reason_gets_the_off_switch` (probe-only, every allowlisted family, the `OpenAiReasoning` class, and four non-reasoning names asserted negative), `the_flag_off_fallback_reaches_a_reasoning_backend`, `the_flag_off_fallback_is_inert_for_shapes_without_a_chat_template`, `a_set_extra_body_wins_over_the_fallback` and `a_table_set_extra_body_survives_a_reasoning_model`; the spawn path by `judge_child::tests::a_flag_off_reasoning_backend_still_gets_the_off_switch`, `an_unknown_flag_off_backend_is_unchanged`, `a_flag_off_gemini_or_messages_backend_gets_no_off_switch` and `an_inherited_extra_body_survives_the_fallback`; `the_provider_selection_adds_nothing_when_the_flag_is_off` was re-worded to the narrowed invariant. Run green on `jetson-agx-orin`: `cargo test -p jack-dynmem --lib` → 379 passed, 0 failed, exit 0; `cargo clippy -p jack-dynmem --all-targets -- -D warnings` exit 0; `cargo fmt -p jack-dynmem -- --check` exit 0. Both smoke arms were driven through the real child against a local llama.cpp-shaped stub — without the switch `content='' finish_reason=length`, with it `p_yes:0.93`, `content='Y' finish_reason=stop` | `docs/spec/dynmem/judge-library-mode.md` §4 | — |
| 2026-12-05 | **The gate reads the right names, and the OpenAI reasoning families are on the allowlist.** Three defects an independent verification pass found in the row above, all real. (a) The allowlist carried no `o1`/`o3`/`o4`/`gpt-5`/`gpt-6` entry and `Provision::OpenAiReasoning` is only reached on an `openai.com` host, so `openrouter/openai/o3-mini`, an Azure `o3-mini` deployment and a Together `gpt-5` were all unswitched — the reporter's exact failure class behind a router. `model_reasons` now layers on `is_openai_reasoning` itself (so `classify_provision` stays the sole owner of that name rule and the two cannot drift) and the loose `reasoning` net stays where #679 put it, on `is_openai_reasoning`, rather than being moved. (b) The flag-off gate keyed on `JACK_BASE_URL` / `JACK_JUDGE_MODEL`, but the spawn's endpoint is an inherited `HUNCH_BACKEND_URL` when the deployment sets one, and its model is `cfg.model` / `session_model` — so a Hunch-native deployment got no fragment and a session-model judge could be gated on the wrong name. The gate now reads `HUNCH_BACKEND_URL` first (the same precedence [`inherited_backend_env`] uses) and takes the spawn's own model as an argument. (c) Gating `env_with_thinking_off` dropped #679's unconditional switch from FLAG-ON sessions on any model the allowlist does not name, so the fragment moved to `thinking_off_fragment_ungated` and only the plan-less fallback gates | graded in-tree: `only_a_backend_known_to_reason_gets_the_off_switch` now asserts five router-hosted/`OpenAi` reasoning names positively, `a_hunch_native_backend_gates_on_its_own_url` covers the Hunch-native name, its precedence over `JACK_BASE_URL`, and that the caller's model beats a stale `JACK_MODEL`, and `a_planned_non_allowlisted_model_still_gets_the_off_switch` pins the flag-on path to #679's unconditional fragment (plus Gemini inert there). Run green on `jetson-agx-orin` on the corrected tree: `cargo test -p jack-dynmem --lib` → 381 passed, 0 failed, exit 0; `cargo clippy -p jack-dynmem --all-targets -- -D warnings` exit 0; `rustfmt --check` on both files exit 0 | `docs/spec/dynmem/judge-library-mode.md` §4 | — |
| 2026-12-05 | **A judge-alive smoke script is written for the bench box.** `ops/judge-alive-smoke.sh <base-url> <model> <key>` is the exact command: it checks `/v1/models` actually serves the model, then makes two `max_tokens=1` verdict-shaped calls — one bare, one carrying the off-switch — and prints `content`/`finish_reason` for each. It PASSes only on the pair that proves the fix: OFF empty at `finish_reason=length` AND ON non-empty at `stop`; an OFF arm that already answers prints a NOTE, because then the box is not a thinking backend and the smoke proves nothing. The key goes in a 0600 `curl -K` config so it never lands on argv, as the `credential-argv-guard` hook requires, and the script re-words that as its own reason to exist | `bash -n ops/judge-alive-smoke.sh` → exit 0. **Not** yet executed: the arms have not been run against the real b8500 | `docs/spec/dynmem/judge-library-mode.md` §4 | — |
| 2026-12-05 | **Not observed**: whether the allowlist gate restores verdicts against the real b8500 / Qwen3.6 judge on `fdef-mac-mini` is **UNMEASURED** — the arms were proven only against a stub on the Jetson, not on the bench box. `ops/judge-alive-smoke.sh` is now the exact command to close that, and its PASS is the measurement, not the unit tests. Nor is the alias set proven complete: a thinking family missing from `REASONING_MODEL_PREFIXES` simply stays unswitched, silently | stated as a limit | — | — |

**Non-coverage:** does not change the judge's wire, does not make `provider-auto` default on, and
does not touch the remote analysis script.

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
| 2026-10-28 | **Incomparable means same embedding space, not just the same model name.** A chunk whose `vec` length differs from the query's is excluded from dense scoring, and `embed::cosine` returns the no-signal `0.0` for a mismatched pair instead of scoring the shared prefix. #227 namespaces vectors by producing model; a backend or GGUF swapped behind an unchanged `JACK_EMBED_MODEL` (what a local Metal embedder does) keeps the name and changes the width, and a `min(len)` comparison turned that into a confident-looking similarity. | Measured in-tree at `737b9c6e`: `vector::dense_comparable` compared namespace only; `embed::cosine` used `a.len().min(b.len())`. Graded by `embed::tests::cosine_is_zero_on_a_dimension_mismatch_not_a_prefix_score` and `vector::tests::a_same_model_vector_of_another_dimension_is_not_dense_comparable` (both fail before the guard). | — (defect fix, not a reference observation) | — (unit fixtures) |
| 2026-10-14 | **The transcript vector store is embedding-agnostic.** Chunks persist as JSONL (`{id,text,vec,meta}`), load into memory, dedupe by id, and a **corrupt line is skipped, never thrown**. Search fuses the dense (cosine) ranking with the sparse (BM25) ranking by RRF; params `k0=60`, BM25 `k1=1.5`/`b=0.75`. | Ported from `vectorStore.ts` + `hybridRecall.ts`; graded against **fixture vectors** (`vector::tests::*` — open/create/dedupe, corrupt-line skip, fused search, and the BM25-only degrade). No network. | — (operator-authored port) | — (unit fixtures with fake vectors) |

**Non-coverage:** does not wire the store into the loop, does not port the vectorization driver
(`requestVirtualize`), the decisions tier, or the judge. Virtualization ships **default-off**; this
crate is the transcript tier's storage-and-ranking half and its fail-open floor.

