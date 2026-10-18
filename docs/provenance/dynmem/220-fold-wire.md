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
