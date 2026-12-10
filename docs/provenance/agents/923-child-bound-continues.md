# Provenance — agents / a bound is a checkpoint, not a stop (#923)

Observation-backed provenance for the lead-side handling of a child that stopped at the progress
bound (`docs/spec/agents/child-progress-bound.md`). **Jack's own design, not an observation.** No
reference execution was performed for any row below: the bound and the lead's report fold are Jack's
mechanisms, and the reference exposes no equivalent counter set to capture. What the fixture column
names instead is the seam the observation *was* taken at — the fold and the run loop in
`crates/jack-core/src/agent.rs`.

The rule these rows implement is the operator's (2026-12-06): **a budget never stops the job.** A
child that hit a bound stopped mid-task; the lead that folded its PARTIAL report still owes the
rest of it, and must not end its turn on the partial report as though the job were done.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-06 | **A bound-stopped report no longer ends the lead's turn.** `fold_background_reports` now answers `Option<(String, bool)>` — the batch text plus whether any report in it carried a `bound_note` — read before the notifications are dropped (`agent.rs:14685`). The drain's caller latches that into a run-scope `bound_report_folded` (`agent.rs:6090`), and after the existing report-back gate the end-of-turn path spends it on ONE continuation: a user-role, `is_meta` nudge whose text is `BOUND_CONTINUE_NUDGE` (`agent.rs:738`), plus a tool clause only when the run still holds advertised definitions (`bound_continuation_nudge`, `agent.rs:745` — a lead whose definitions were all folded away cannot resume anything, so the offer would be a lie there). Both latches — `bound_report_folded` and the once-per-run `bound_continued` — are taken **before** the `continue`, so a model that ignores the nudge gets no second one and the loop cannot spin. **Deliberately not judged:** the report-back gate already asks "did you tell the user?", which a lead can satisfy about a partial report and still be half-done; routing this through the judge would have made the continuation depend on a model opinion (and on a judge being armed at all). | `a_bound_stopped_report_does_not_end_the_turn` — the reproduction: a bound-carrying report, a lead that answers it with text and no tool call, **no judge armed**; asserts 2 turns, `EndTurn`, the `[child-bound]` nudge in the continuing request, and the PARTIAL note still above it. `the_continuation_is_offered_once` — a lead that answers twice with plain text gets exactly one nudge (2 turns, 2 requests). `a_report_without_a_bound_note_is_not_continued` — the guard: a child stopped by the *stall* arm (looped, never bound) produces a report with no bound note and ends the turn as before (1 turn, no nudge). All three in `crates/jack-core/src/agent.rs`. | `docs/spec/agents/child-progress-bound.md` §4–§4.1 | — (`crates/jack-core/src/agent.rs`) |
| 2026-12-06 | **The folded status word says "unfinished: continuing", not `completed`.** `CompletionNotification::folded` picks its status in order: not terminal → `update`, error → `failed`, **has a bound note → `unfinished: continuing`**, else `completed` (`agent.rs:1062`). The single status word is what a lead skimming the fold files the report under, so a bound-stopped report reading `completed` was the fold's own half of the bug the continuation fixes. | `a_bound_stopped_report_is_statused_unfinished` — the folded block contains `unfinished: continuing` and does not contain `completed`; the control arm (identical notification, `bound_note: None`) still reads `completed`, so the new word cannot have eaten the old one. | `docs/spec/agents/child-progress-bound.md` §4 | — (`crates/jack-core/src/agent.rs`) |

**Not implemented, and why — #923's item 2.** The brief offers an alternative: instead of continuing
the lead, give a *progressing* child one continuation with a fresh budget seeded with its findings.
That is not built here; the two are independent and either satisfies the issue. The latch as written
continues the lead, and the child is resumed by *it* — which keeps the spawn plumbing (a second
budgeted run of the same spec, seeded with the partial) inside the agent rather than in the bound
code. A child that is still making progress is therefore continued; a looping one is not, because the
stall arm stops it before the bound is ever reached and its report carries no note.
