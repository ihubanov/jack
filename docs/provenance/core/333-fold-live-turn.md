# Provenance — core — #333: a fold never drops a result the round in flight still needs

Observation-backed provenance for the #333 fix. Evidence rev is **`21b3e87a`**, the code commit on
this branch; every cite below is written as `path:LINE @ 21b3e87a` and resolves at that rev. Base:
`origin/main` **`5e86c9c7`** (the `!782` merge), which is also this branch's merge-base and the MR's
`diff_refs.base_sha`, because the lane was replayed onto it. The merge sha is **pending** (the MR is
not merged).

Observed behaviour, from the live field report on bundle `4f7543328` (session `bf3eb83d`): the task
was to read seven saved reports (7k–20k chars each) and write one summary. For an hour Jack listed
the folder and re-read the same files: the transcript grew from 18 MB to 27 MB in thirty minutes and
nothing was written. `--debug` showed, every round, `jack-fold: re-recall … tail_tokens=22830..31435
cap=8000`.

The mechanism is Jack's own design, not a reproduced reference behaviour; no reference execution
produced any row here. The evidence is the code seam plus the unit and live-loop tests that drive it.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-26 | **The round in flight is never split, and the tail cap never trims it.** `live_step_start` (`crates/jack-dynmem/src/virtualize.rs:710 @ 21b3e87a`) is the index of the newest assistant-authored item — the `tool_use` request whose results the next request consumes. `split_tail_safe` moves its cut left to that index (`crates/jack-dynmem/src/virtualize.rs:747 @ 21b3e87a`), and `trim_tail_to_cap` refuses any eviction unit that would cross it (`crates/jack-dynmem/src/virtualize.rs:811 @ 21b3e87a`, refusal at `crates/jack-dynmem/src/virtualize.rs:839 @ 21b3e87a`). The floor is the **step**, not the whole user turn: a result already answered by a newer assistant item is settled and folds normally, so the 8,000-token cap still bounds a long tool loop. With a 20k-char read (~5,000 estimated tokens) against an 8k cap, the old trim could evict the result on the round that landed it — the model then saw no evidence it had read the file and read it again, which is the re-read loop. | `crates/jack-dynmem/src/virtualize.rs` unit `a_fold_keeps_the_round_in_flight_and_releases_settled_ones` (`crates/jack-dynmem/src/virtualize.rs:1464 @ 21b3e87a`): an earlier turn, the live ask, then seven reads each priced at 5,000 tokens against an 8k cap; the split lands on `[use r5, result r5, use r6, result r6]`, the trim evicts the settled pair (returns `2`) and leaves `[use r6, result r6]`, `kept_tail_tokens` is back under the cap, and the real `fold_history` still ends on `result r6`. Units `split_tail_safe_never_splits_the_round_in_flight` (`crates/jack-dynmem/src/virtualize.rs:1542 @ 21b3e87a`, a 12-round turn against a 4-message count ceiling keeps its newest pair whole and lets the settled rounds fold) and `live_step_start_names_the_newest_request` (`crates/jack-dynmem/src/virtualize.rs:1575 @ 21b3e87a`, a trailing meta turn does not move the floor). Live loop: `crates/jack-core/src/agent.rs` test `a_fold_keeps_the_read_the_live_turn_has_not_acted_on` (`crates/jack-core/src/agent.rs:6837 @ 21b3e87a`) drives twelve 20k-char reads in one turn and asserts on the **sent** requests that request `k` carries the read issued in step `k-1`, that the last request is folded, and (anti-vacuity) that at least one request carries fewer than `k` reads — otherwise nothing was folded and the gate proves nothing. Measurement that forced the narrower floor: p6812 `test` red on `two_sessions_in_one_cwd_never_recall_each_others_chunks` (`crates/jack-core/src/agent.rs:7573 @ 21b3e87a`), a one-ask/48-round history the earlier whole-turn floor pinned entirely, leaving `older` empty and the fold `Unchanged`. Execution evidence for this rev: p6821 at `c0e24b42` **fully green** — `test`, `msrv-floor`, `tui-parity` and `conformance` all success (the only failure is the by-design `m8-gate-staleness` with `allow_failure`). p6820's `test` (job `105922`) was already success at `bd5d1cdb`, but that pipeline was superseded before `tui-parity`/`conformance` ran, so p6821 is the row that measures the whole stage. p6818 at `8b333ec6` is the completing measurement of the pre-retarget arms — see (6). | — (no reference behaviour reproduced; Jack design) | — |
| 2026-10-26 | **The overtake is named in `--debug`.** When the tail a fold will actually keep lands above the cap, the wiring logs `jack-fold: #333 live-turn-kept sid=… tail_tokens=… cap=…` (`crates/jack-core/src/agent.rs:2370-2380 @ 21b3e87a`), computed with `kept_tail_tokens` — the same cut and trim `fold_history` performs, measured after them (`crates/jack-dynmem/src/virtualize.rs:885 @ 21b3e87a`). Under the step floor the overtake can only be that one step held verbatim (a round whose own parallel reads exceed the cap), so an over-cap request is visibly attributable to the trip in flight rather than silently indistinguishable from a cap that was applied. | The unit `a_fold_keeps_the_round_in_flight_and_releases_settled_ones` asserts the post-trim tail is back under the cap (`kept_tail_tokens(..) <= limits.tail_token_cap`, `crates/jack-dynmem/src/virtualize.rs:1512 @ 21b3e87a`); the single-step-exceeds-cap case is not driven by a test. The log line itself has no execution witness — it is emitted on the production path only. | — (no reference behaviour reproduced; Jack design) | — |

**Non-coverage / declared limits.** (1) **The cap is not scaled with the context window.** Issue #333
offered either remedy ("the most recent tool results … survive the fold …, or the fold cap scales
with the context window"); this slice takes the first. `DEFAULT_TOKEN_CAP` stays `8_000`
(`crates/jack-dynmem/src/virtualize.rs`) and no model window is plumbed into `FoldLimits` — the
`Thresholds` derivation in `jack-context` still has no production caller. (2) **The guard is one step,
not the whole turn.** A single step that issues several large parallel reads can still land above the
cap; that step is kept verbatim, bounded by the model's window rather than the fold. The wider floor
(the whole user turn) was tried first and rejected by measurement at p6812: on a one-ask/48-round
history it left `older` empty, so the fold never engaged and the request grew unsummarised — the
defect the fold exists to prevent. (3) **The #220 bounded-request gate changed driver, not
assertion.** `the_fold_bounds_the_sent_request_as_the_transcript_grows`
(`crates/jack-core/src/agent.rs:6667 @ 21b3e87a`) now drives ten successive user turns instead of one
48-round turn. Under the step floor the single-turn shape folds again — that is exactly what
`two_sessions_in_one_cwd_never_recall_each_others_chunks` measures — so the driver change is retained
for between-turn coverage, not forced. Its three properties — the fold engages at least twice, folded
requests stay under the budget, the stable prefix is reused verbatim — are unchanged. (4) **#333 was
re-scoped, not cured.** The live-loop arm that red'd at p6812,
`a_fold_keeps_every_read_the_live_turn_still_needs`, is **gone, not satisfied**: `21b3e87a` renames it
`a_fold_keeps_the_read_the_live_turn_has_not_acted_on` and replaces its per-request `body_count == k`
plus final-request `== READS` assertions with `body_count >= 1` for `k > 0` and the anti-vacuity
`k > 1 && body_count < k`. A green pipeline at this rev is evidence for a **strictly weaker** property
than the one that failed; it does not demonstrate the old whole-turn floor would pass — it would not,
which is why it was rewritten. (5) Covered branches only: no live `--debug` session replay is recorded
at this rev. (6) **Two pre-existing trim arms encoded the pre-floor contract and were retargeted.**
`tail_overflows_is_the_same_trim_the_fold_performs`' eviction arm and
`tail_token_cap_never_orphans_a_tool_result` both built a two-pair tail and asserted the *whole* pair
run evicts (4 items; the ask alone left), which the step floor now forbids — `trim_tail_to_cap`
refuses any unit that would cross the newest `tool_use` (`unit > protect_from`), so on `21b3e87a`
they cannot pass. They now put the settled pair *above* the round in flight and assert only that pair
evicts (`2`), plus an explicit arm that a single round over the cap is kept intact (`0`). The suite
therefore states the step floor; the pre-floor assertion is gone, not satisfied — the same discipline
as (4). That is now measured in both directions. p6818 (sha `8b333ec6`, before the retarget) ran
`test` to completion and red'd on exactly these two arms and nothing else — `139 passed; 2 failed`,
`tail_token_cap_never_orphans_a_tool_result` (`crates/jack-dynmem/src/virtualize.rs:1855 @ 8b333ec6`,
left `0` right `2`) and `tail_overflows_is_the_same_trim_the_fold_performs`
(`crates/jack-dynmem/src/virtualize.rs:1450 @ 8b333ec6`, left `2` right `4`) — so the pre-floor
assertion genuinely could not hold on `21b3e87a`, confirming it was replaced rather than satisfied.
p6820 (sha `bd5d1cdb`) then ran `test` to **success** with zero failures, and both retargeted arms
report `ok` alongside the live-loop arm `a_fold_keeps_the_read_the_live_turn_has_not_acted_on` and
the `two_sessions_in_one_cwd` arm the narrower floor was cut for. That pipeline was superseded
before `tui-parity`/`conformance` ran; p6821 at `c0e24b42` (docs row only on top of `bd5d1cdb`)
is the complete green row for this rev.
