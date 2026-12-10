# Provenance — agents / a verification budget renews instead of ending (#118)

Observation-backed provenance for the verifier's tool budget
(`docs/spec/agents/child-progress-bound.md` §5, the #390 row). **Jack's own design, not an
observation** — the fault is an observation from a TB4 job's debug log; the fix has no reference
counterpart. **No reference execution was performed for any row below.**

The rule these rows implement is the operator's (2026-12-06): **a budget never stops the job**, and
Jack must not fail because of its own limits.

The fault as observed: on TB4 (`bun-sourcemap-leak`, Jack 0.2.3008, `agent=subagent-0`) the verifier
was hard-stopped by `jack-verification-budget: refused call … uses=40`, given the
`<verification-budget> The tool budget is spent` prompt, and answered "Budget exhausted mid-run"
twice. The 40 calls had brought it to the exact check that would have caught the task's five failing
assertions; the run ended there and the lead finished without the verification it had asked for. The
budget therefore cut verification off **where it was converging**.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-08 | **A spend now renews a fresh window instead of ending the run.** `MAX_VERIFICATION_RENEWALS` bounds the renewals (2, so three windows); the loop's exhaustion branch hands the allowance back, pushes a user-role `is_meta` renewal notice saying the calls already made are "the starting point, not a verdict", and `continue`s. Only a spend with no renewal left asks for the report and settles `BudgetExhausted`. | the TB4 debug log's `uses=40` refusal and the two "Budget exhausted mid-run" replies; the exhaustion branch in `crates/jack-core/src/agent.rs` | `docs/spec/agents/child-progress-bound.md` §5 | `a_verifier_that_converges_past_the_budget_completes_instead_of_ending` |
| 2026-12-08 | **Spend is a per-window countdown, not arithmetic on the transcript.** `verification_window_left` is decremented per allowed call and refilled by a renewal. A refused call keeps its `ToolUse` block and a renewal lands after it, so "uses minus window start" measures rounds rather than allowances and drifts off a budget by one per renewal. | `verification_refusal` in `crates/jack-core/src/agent.rs` (countdown read/decrement); `verification_window_left` field comment | `docs/spec/agents/child-progress-bound.md` §5 | `a_verification_child_that_hits_the_tool_budget_ends_budget_exhausted` |
| 2026-12-08 | **The bound still holds, and still ends `BudgetExhausted`.** Every window executes exactly `VERIFICATION_BUDGET` calls and refuses the next; the run settles `BudgetExhausted` at the end of the last window, never `EndTurn`, so the lead never reads a bounded run as "all clear". The #390 test was updated to pin continuation across every window rather than a single stop. | `a_verification_child_that_hits_the_tool_budget_ends_budget_exhausted` — asserts `VERIFICATION_BUDGET × windows` executions and a `BudgetExhausted` outcome | `docs/spec/agents/child-progress-bound.md` §5 | `a_verification_child_that_hits_the_tool_budget_ends_budget_exhausted` |

**A test-only lever, and why.** Three windows plus their refusals is more model requests than the
shipped 120 allows, so the request cap would trip first and mask the budget. Both tests raise
`MAX_MODEL_REQUESTS_ENV` for their duration — a per-node budget can only tighten a cap, never lift
it, so the process environment is the only lever a test has.

**Not implemented, and why.** The issue offers an alternative to continuing in place: hand back to
the lead with "unfinished: continue". The in-place renewal is what is built; the lead hand-back path
is the #923 fold/continuation mechanism and is independent of this change.
