# Provenance — agents / a child's bound continues the job instead of ending it (#106)

Observation-backed provenance for the child progress bound's **continuation** rule
(`docs/spec/agents/child-progress-bound.md` §2, §3.0–§3.2). **Jack's own design, not an
observation** — the fault is an observation from a live fleet child; the bound it corrects was itself
Jack's own (#441, `docs/provenance/agents/441-child-progress-bound.md`). **No reference execution was
performed for any row below.**

The rule these rows implement is the operator's standing rule (restated 2026-11-19 when #441
shipped, and again in this issue): **a budget must never stop the job.** Jack must not fail because
of its own limits.

The fault as observed: a child tripped the model-request bound mid-task, was asked for a write-up,
produced a bare partial report, and stopped. The lead then stopped on that PARTIAL report — the
supervisor picked the work back up 18 minutes later. #441's stop-and-report was correct in shape but
had made every bound final: a capped child could only ever produce a partial, so the cap itself
became a task failure.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-19 | **A trip continues the child; it does not end the run.** The boundary reads a trip as a checkpoint first: while renewals remain and the child is still changing the workspace, the caps double, the advertised tools are handed back, a numbered `<child-bound>` continuation notice is pushed, and the loop `continue`s with no `ChildBound` outcome and no note. | the live child's partial report and the lead's stop on it; the trip boundary in `crates/jack-core/src/agent.rs` | `docs/spec/agents/child-progress-bound.md` §3.0 | `a_child_continued_past_its_bound_finishes_the_job_instead_of_stopping` |
| 2026-11-19 | **A renewal raises the window in force, not the shipped default.** `Caps::renewed` doubles the cap the run is actually using, so an override or a tightened budget sets both the window and the ceiling. Taking the default instead made a 3-call cap renew to 600 and never trip again — the run was effectively unbounded. | `Caps::renewed` in `crates/jack-core/src/child_bound.rs`; the demo test's cap-3 window reaching the trip at 6 only after the fix | `docs/spec/agents/child-progress-bound.md` §3.0 | `a_child_continued_past_its_bound_finishes_the_job_instead_of_stopping` |
| 2026-11-19 | **The run stays finite: `MAX_RENEWALS` (2) caps continuations, and a stalled child is not continued at all.** With the renewals spent — or with the no-progress stall ruler already fired — the trip takes the #441 stop-and-report path unchanged (`ChildBound` outcome, tagged PARTIAL note). | the trip branch in `crates/jack-core/src/agent.rs`; the unchanged #441 gate tests still passing | `docs/spec/agents/child-progress-bound.md` §3.1–§3.2 | `a_read_only_child_that_never_edits_is_stopped_by_the_child_bound`, `a_child_reading_through_the_shell_is_stopped_by_the_child_bound` |
| 2026-11-19 | **A continuation is distinguishable from a stop by the tag alone no longer being enough.** A continuation carries `<child-bound>` but hands the tools back, so the empty tool list is the discriminator; and because earlier continuations stay in the transcript, a first-match lookup on the tag finds a stale one. Both #441 stubs had to take the LAST tag and fall through when tools are present. | the two #441 gate stubs failing on the changed boundary, and passing again once keyed on the last tag plus the empty tool list | `docs/spec/agents/child-progress-bound.md` §3.0, §3.3 | the two #441 gate tests above |

**Counters, not resets.** A raised cap is compared against the same run-long totals, so the next
boundary is a real distance away rather than instantly re-tripable. The wall clock keeps the run's
own spawn instant as its floor, so a renewal bounds the child's TOTAL lifetime instead of granting a
fresh one from the trip.

**Why the ceiling is proportional.** Two doublings of a 600-call window ends a run at 2400 calls and
of a 45-min clock at 3 h. A fixed whole-run ceiling would have to be guessed against every possible
cap a caller sets; doubling the caller's own value inherits their intent.
