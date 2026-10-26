# Provenance — core — #324: a mid-turn recalled item is cued at most once per turn

Observation-backed provenance for the #324 fix. Evidence rev is **`f1ef1e56`**, the last branch
commit that touches `crates/jack-core/src/agent.rs`; the commits after it (`e04f7069` and
`ac2b60ca`, both in `crates/jack-core/tests/s4_midturn_recall.rs`, then the provenance commits)
leave that file byte-identical. Base: `origin/main` **`668fc54e`** (the MR's
`diff_refs.base_sha` — the merge of !771, #313's output budget, which also edits `agent.rs`).
The merge sha is **pending** (the MR is not merged); `f1ef1e56` is reachable from the branch, so
every cite below is written as `path:LINE @ f1ef1e56` and resolves at that rev.

The behaviour is **Jack's own design, not a reproduced reference behaviour**. No reference
execution produced any row here; the evidence is the code seam plus the unit test that drives it.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-26 | **An item is cued at most once per turn.** The mid-turn memo attachment is request-only — `request_messages` rebuilds the request on every model round and the live transcript is never mutated — so `append_memory_blocks` re-derived it on every round. The query latch (`last_cue`) keys the *query*, not the *append*, so one long turn restated the same recalled items on every round: 168 appends of the same two ids in the observed session, one of them a long-finished pause instruction the model then treated as current. A per-turn `injected` id set (`crates/jack-core/src/agent.rs:934 @ f1ef1e56`, filtered at `crates/jack-core/src/agent.rs:2479-2483 @ f1ef1e56`) now drops any item this turn has already cued, and the set is cleared at the turn boundary in `reset_mid_turn` (`crates/jack-core/src/agent.rs:2551-2556 @ f1ef1e56`), so the next turn re-cues freely. The query latch is untouched: a changed subject still re-queries (`crates/jack-core/src/agent.rs:2587-2625 @ f1ef1e56`), and its answer is filtered rather than re-asked. The `<memory>` standing/pins/done block is deliberately NOT covered — it is a per-request frame, not an associative cue. | `crates/jack-core/src/agent.rs` unit `a_memo_item_is_cued_at_most_once_per_turn` (`crates/jack-core/src/agent.rs:7210 @ f1ef1e56`), three arms over a real three-request turn with a recall that answers every query with the same ids: request 1 carries exactly one `<mid-turn-recall>` with both `- ` items; request 2 (a new subject, so the store IS asked again — asserted by the `SECONDBATCH` query count) carries none; after `reset_mid_turn` the third request carries the memo again. Execution evidence **pending** at this rev: the pre-rebase `test` green (job 103458 @ `c2974988`) measured the pre-#313 `agent.rs`, so it is not evidence about this tree — the union is what the post-rebase pipeline measures. | `docs/303-s4-read-side-design.md` §2.2 (the #324 bullet) | — (no reference behaviour reproduced; Jack design) |
| 2026-10-26 | **The witness names why an item was chosen, and why an append was suppressed.** The `--debug` append line gains `already=<n>` (items this turn had already cued) and `tiers=<tier:count,…>` — the recall tier that chose each item, the issue's "why was it chosen" half (`crates/jack-core/src/agent.rs:2502-2509 @ f1ef1e56`; labels at `crates/jack-core/src/agent.rs:3628-3637 @ f1ef1e56`, mix at `crates/jack-core/src/agent.rs:3640 @ f1ef1e56`). When every candidate is already cued, nothing is appended and the path logs `jack-midturn: skipped reason=already-cued already=<n>` (`crates/jack-core/src/agent.rs:2493-2498 @ f1ef1e56`), so an absent attachment cannot be read as "the recall returned nothing" — the two states are distinguishable from the log alone. | Same unit: the debug file on disk is read back and asserted to contain `skipped reason=already-cued` and `appended … tiers=decision:1,transcript:1` (`crates/jack-core/src/agent.rs:7285-7290 @ f1ef1e56`). Execution evidence **pending** at this rev (same reason as the row above). | `docs/303-s4-read-side-design.md` §2.2 | — (no reference behaviour reproduced; Jack design) |

**Non-coverage / declared limits.** (1) **Age is not on the cue.** Issue #324's Expected block
also asks that "the cue says how old the item is"; this slice does not do that. No recalled item
carries a time today — `RecalledItem` has `id`/`text`/`source`/`links`
(`crates/jack-dynmem/src/virtualize.rs`), the SAGE mapping discards `created_at` and
`confidence`, and a transcript id is a message-list position (`<sid>:u<index>`), not a time. A
follow-up must add an age field through dynmem → the SAGE mapping → the renderer; nothing here
claims it. (2) The once-per-turn budget reduces *repetition*, not *staleness of selection*: a
finished instruction can still be recalled once for a cue that matches it. (3) Covered branches
only: the assertions above are unit-level; no live `--continue` session replay is recorded at
this rev.
