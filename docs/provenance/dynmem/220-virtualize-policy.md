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
