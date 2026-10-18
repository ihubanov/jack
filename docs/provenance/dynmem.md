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

**Non-coverage:** the **live wiring** is not in this fragment — the two seams in
`crates/jack-core/src/agent.rs` (`maybeVirtualize` at the `Request` build; `recordTurnsToStore` at
end-of-iteration), the per-session stable-prefix attachment, the token estimator call, and the
behavioural gate (fold twice, sent-token series bounded) are the **next increment**. The decisions
tier also needs a signed SAGE memory-write route Jack does not yet have. Virtualization remains
**default-off**.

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

