# Provenance — core — #324: a mid-turn recalled item is cued at most once per turn

Observation-backed provenance for the #324 fix. Evidence rev is **`f828cd41`**, the pre-merge
head of the branch that carries this fragment (base: `origin/main` `ba8ff0ca`). The merge sha is
**pending** (the MR is not merged); `f828cd41` is the pre-merge epoch and the two are never
interchangeable. Every cite below is written as `path:LINE @ f828cd41` and resolves only at that
rev — the fragment is committed on top of it, so these are not branch-tip numbers.

The behaviour is **Jack's own design, not a reproduced reference behaviour**. No reference
execution produced any row here; the evidence is the code seam plus the unit test that drives it.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-26 | **An item is cued at most once per turn.** The mid-turn memo attachment is request-only — `request_messages` rebuilds the request on every model round and the live transcript is never mutated — so `append_memory_blocks` re-derived it on every round. The query latch (`last_cue`) keys the *query*, not the *append*, so one long turn restated the same recalled items on every round: 168 appends of the same two ids in the observed session, one of them a long-finished pause instruction the model then treated as current. A per-turn `injected` id set (`crates/jack-core/src/agent.rs:904 @ f828cd41`, filtered at `crates/jack-core/src/agent.rs:2374-2390 @ f828cd41`) now drops any item this turn has already cued, and the set is cleared at the turn boundary in `reset_mid_turn` (`crates/jack-core/src/agent.rs:2453-2458 @ f828cd41`), so the next turn re-cues freely. The query latch is untouched: a changed subject still re-queries (`crates/jack-core/src/agent.rs:2470 @ f828cd41`), and its answer is filtered rather than re-asked. The `<memory>` standing/pins/done block is deliberately NOT covered — it is a per-request frame, not an associative cue. | `crates/jack-core/src/agent.rs` unit `a_memo_item_is_cued_at_most_once_per_turn` (`crates/jack-core/src/agent.rs:6936 @ f828cd41`), three arms over a real three-request turn with a recall that answers every query with the same ids: request 1 carries exactly one `<mid-turn-recall>` with both `- ` items; request 2 (a new subject, so the store IS asked again — asserted by the `SECONDBATCH` query count) carries none; after `reset_mid_turn` the third request carries the memo again. Execution evidence **pending** — no executed `test` row exists at this rev. | `docs/303-s4-read-side-design.md` §2.2 @ `f828cd41` (the #324 bullet) | — (no reference behaviour reproduced; Jack design) |
| 2026-10-26 | **The witness names why an item was chosen, and why an append was suppressed.** The `--debug` append line gains `already=<n>` (items this turn had already cued) and `tiers=<tier:count,…>` — the recall tier that chose each item, the issue's "why was it chosen" half (`crates/jack-core/src/agent.rs:2411 @ f828cd41`; labels at `crates/jack-core/src/agent.rs:3530 @ f828cd41`, mix at `crates/jack-core/src/agent.rs:3542 @ f828cd41`). When every candidate is already cued, nothing is appended and the path logs `jack-midturn: skipped reason=already-cued already=<n>` (`crates/jack-core/src/agent.rs:2398 @ f828cd41`), so an absent attachment cannot be read as "the recall returned nothing" — the two states are distinguishable from the log alone. | Same unit: the debug file on disk is read back and asserted to contain `skipped reason=already-cued` and `appended … tiers=decision:1,transcript:1` (`crates/jack-core/src/agent.rs:7011-7022 @ f828cd41`). Execution evidence **pending** — no executed `test` row exists at this rev. | `docs/303-s4-read-side-design.md` §2.2 @ `f828cd41` | — (no reference behaviour reproduced; Jack design) |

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
