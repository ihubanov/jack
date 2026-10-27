# Provenance — core — #333: a fold never drops a result the live turn still needs

Observation-backed provenance for the #333 fix. Evidence rev is **`c7bd7326`**, the code commit on
this branch; every cite below is written as `path:LINE @ c7bd7326` and resolves at that rev. Base:
`origin/main` **`13984623`** (the #328 merge, and the branch's `diff_refs.base_sha`). The merge sha is
**pending** (the MR is not merged).

Observed behaviour, from the live field report on bundle `4f7543328` (session `bf3eb83d`): the task
was to read seven saved reports (7k–20k chars each) and write one summary. For an hour Jack listed
the folder and re-read the same files: the transcript grew from 18 MB to 27 MB in thirty minutes and
nothing was written. `--debug` showed, every round, `jack-fold: re-recall … tail_tokens=22830..31435
cap=8000`.

The mechanism is Jack's own design, not a reproduced reference behaviour; no reference execution
produced any row here. The evidence is the code seam plus the unit and live-loop tests that drive it.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-26 | **The live turn is never split, and the tail cap never trims it.** `live_turn_start` (`crates/jack-dynmem/src/virtualize.rs:701 @ c7bd7326`) is the index of the last user turn that carries the user's own text — not a tool result, not an injected meta turn. `split_tail_safe` moves its cut left to that index (`crates/jack-dynmem/src/virtualize.rs:725 @ c7bd7326`), so a turn longer than the 16-message count ceiling keeps its ask **and every result it has produced** in the tail; `trim_tail_to_cap` refuses any eviction unit that would consume the live turn, and, with no live ask present, refuses to consume the newest `tool_use` round (`crates/jack-dynmem/src/virtualize.rs:789 @ c7bd7326`, refusal at `crates/jack-dynmem/src/virtualize.rs:832 @ c7bd7326`). The 8,000-token cap is therefore a **target** for history between turns, not a licence to drop the step in flight: with a 20k-char read (~5,000 estimated tokens) against an 8k cap, the old trim evicted the result on the round that landed it, which is the re-read loop. | `crates/jack-dynmem/src/virtualize.rs` unit `a_fold_never_drops_a_read_the_live_turn_has_not_acted_on` (`crates/jack-dynmem/src/virtualize.rs:1455 @ c7bd7326`): an earlier turn, the live ask, then seven reads each priced at 5,000 tokens; the split strands only the earlier turn in `older`, the trim returns `0`, every read id is still in the tail, and the real `fold_history` keeps all seven. Second unit `split_tail_safe_never_splits_the_live_turn` (`crates/jack-dynmem/src/virtualize.rs:1522 @ c7bd7326`): a 12-round turn against a 4-message count ceiling keeps its ask first and every read. Live loop: `crates/jack-core/src/agent.rs` test `a_fold_keeps_every_read_the_live_turn_still_needs` (`crates/jack-core/src/agent.rs:6637 @ c7bd7326`) drives twelve 20k-char reads in one turn and asserts on the **sent** requests that request `k` carries exactly `k` read bodies and that the last request is folded with all twelve still in it. Execution evidence **pending** at this rev: the branch pipeline is the first measurement of this tree. | — (no reference behaviour reproduced; Jack design) | — |
| 2026-10-26 | **The overtake is named in `--debug`.** When the tail a fold will actually keep lands above the cap, the wiring logs `jack-fold: #333 live-turn-kept sid=… tail_tokens=… cap=…` (`crates/jack-core/src/agent.rs:2328-2337 @ c7bd7326`), computed with `kept_tail_tokens` — the same cut and trim `fold_history` performs, measured after them (`crates/jack-dynmem/src/virtualize.rs:878 @ c7bd7326`). An over-cap request is thus visibly attributable to the live turn rather than silently indistinguishable from a cap that was applied. | The unit `a_fold_never_drops_a_read_the_live_turn_has_not_acted_on` asserts the reported overtake (`kept_tail_tokens(..) > limits.tail_token_cap`, `crates/jack-dynmem/src/virtualize.rs:1493 @ c7bd7326`). The log line itself has no execution witness in a test yet — it is emitted on the production path only. | — (no reference behaviour reproduced; Jack design) | — |

**Non-coverage / declared limits.** (1) **The cap is not scaled with the context window.** Issue #333
offered either remedy ("the most recent tool results … survive the fold …, or the fold cap scales
with the context window"); this slice takes the first. `DEFAULT_TOKEN_CAP` stays `8_000`
(`crates/jack-dynmem/src/virtualize.rs`) and no model window is plumbed into `FoldLimits` — the
`Thresholds` derivation in `jack-context` still has no production caller. (2) **A live turn is now
unbounded.** A pathologically long single turn is bounded by the model's context window, not by the
fold; the fold resumes bounding history as soon as the turn ends. The old behaviour avoided that
growth only by dropping the model's own evidence, which is the defect. (3) **The #220 bounded-request
gate changed driver, not assertion.** `the_fold_bounds_the_sent_request_as_the_transcript_grows`
(`crates/jack-core/src/agent.rs:6469 @ c7bd7326`) now drives ten successive user turns instead of one
48-round turn: its old single-turn shape is precisely the live turn a fold may no longer trim, so it
would have asserted the defect. Its three properties — the fold engages at least twice, folded
requests stay under the budget, the stable prefix is reused verbatim — are unchanged. (4) Covered
branches only: no live `--debug` session replay is recorded at this rev.
