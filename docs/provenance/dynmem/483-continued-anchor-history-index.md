# Provenance — dynmem — the continued-tail anchor is a history index (#483)

**Jack's own design; found by static review of PR #480 by the supervisor and measured on Jack's own
lane debug logs.** No reference implementation was consulted.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-17 | **Dedup and the continued-bounded trim commonly fire on the same request**, so the anchor defect is not a rare edge. Across the `~/.jack/debug/*.txt` logs, 65,124 `#834 continued-bounded` lines were parsed and 25,890 (**39.8%**) carried both `deduped>0` and `trimmed>0`. | Measurement script over `~/.jack/debug/*.txt` (`#834 continued-bounded` lines with `deduped=` and `trimmed=` fields); posted on #483. | `docs/spec/core/request-assembly.md` §6.1 | — (measurement record) |
| 2026-12-17 | **The continuation anchor is a history index, not a list position.** `plan.cut + trimmed` counts front evictions in the *post-dedup* tail; `dedup_tool_outputs` removes rounds from the settled region below that boundary and those removals are not in `trimmed`. Anchoring short by the deduped count made `history[cut..]` on the next request re-admit the round the trim had just released, so the head jittered — a prompt-cache miss. Fix: `dedup_tool_outputs_ranges` returns the removed ranges and `pre_dedup_index` maps the surviving head's post-dedup position back to the history index; both `fold_history` arms anchor there. | `virtualize::tests::the_continued_anchor_is_a_history_index_when_dedup_and_trim_both_fire` — holds on the fix, fails on the pre-fix head `75f9e70b1` (anchor 29 vs head index 31). Jetson run of `virtualize::tests`: see the result line on #483. | `docs/spec/core/request-assembly.md` §6.1 | `crates/jack-dynmem/src/virtualize.rs` unit fixture |
| 2026-12-18 | **The Folded arm anchors at a history index too** — its own fixture. `older.len()` is a pre-dedup position while `trimmed` counts post-dedup front evictions; with a settled repeat round below the trim boundary the two disagree by the deduped count. `virtualize::tests::the_folded_anchor_is_a_history_index_when_dedup_and_trim_both_fire` builds a re-cut fold (fresh cache, no anchor) where round 13 repeats round 12's payload, the cap releases two rounds, and asserts the anchor equals the emitted head's history index (31, not the short list position 29) and that the next fold's head stands still. | Jetson run of the new fixture (`cargo test -p jack-dynmem --lib virtualize::tests::the_folded_anchor_is_a_history_index_when_dedup_and_trim_both_fire`): green on the fix, red with the Folded arm reverted to `older.len() + trimmed`. | `docs/spec/core/request-assembly.md` §6.1 | `crates/jack-dynmem/src/virtualize.rs` unit fixture |

**Non-coverage.**

- The 39.8% figure counts lines where both counters are non-zero; it does not prove each line's
  anchor was wrong (only that the defect path was live on 39.8% of continued-bounded requests).
- Both arms now have an anchor fixture; neither measures the cache-hit effect end-to-end (the
  fixtures assert the anchor's value, not a provider prefix match).
