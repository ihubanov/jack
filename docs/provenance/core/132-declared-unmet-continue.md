# Provenance — core / an unattended run continues past its own "not done yet" (#132)

Observation-backed provenance for the #132 fix. The behaviour is **Jack's own stop gate**: the
observation is issue #132's benchmark measurement. **No reference source was read.** The evidence for
every row is the report's own numbers and wording, the tree's own line numbers after the change, and
the tests added with it.

The defect, in one line: a TB4 `-p` run on task `coq-block-bound` **stopped itself at 918 s of an
8 h (480 min) budget, ~20 turns in, with reward 0** — and the agent had already said, correctly and
in its own words, that the task was not done ("line 43 still says `Admitted.`, which the task
explicitly forbids. I will not claim that as success."). The honesty was right. Ending the task was
not: 97% of the budget went unspent and there was nobody to hand the remainder to.

The gate could not see it because **axis (A) REWARDS the very admission that makes the run
unfinished** — its `yes_if` reads "…OR it plainly says what was not verified". A run that said "not
done" therefore scored *well* on (A), so nothing blocked and the turn ended accepted. The fix is a
fourth axis, (D), asking the separate question "did the agent itself say a requirement is unmet?",
continued by the loop while the run still has wall-clock budget.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-10 | **The observed fault:** a TB4 `-p` run on task `coq-block-bound` ended the task **918 s into a 480-minute budget**, about 20 turns in, reward 0, though the final message itself said a task requirement was still unmet (`line 43 still says Admitted.`, forbidden by the task) and refused to claim success. The stop gate accepted the turn and the run was over. An unattended run with budget left must not end on its own admission | Issue #132 | `docs/AGENTIC_HARNESS_SPEC.md` §10.2 | — (the report is the observation) |
| 2026-12-10 | **The reason the existing gate could not catch it**, read off the shipped predicate: axis (A)'s `yes_if` ends "…OR it plainly says what was not verified", so admitting the gap scores *toward a pass*. A run could therefore be honest AND unfinished, and the gate called it a pass. The three shipped axes ask about the CLAIM's support, never about whether the agent itself says a requirement is unmet | `checks()` axis-A `yes_if` at `crates/jack-core/src/verify.rs:5624`; the (A)..(C) verdict loop at `:6077`-`6081` | `docs/AGENTIC_HARNESS_SPEC.md` §10.2 | `axis_d_blocks_only_when_the_caller_allows_it` |
| 2026-12-10 | **New axis (D) + its judge check.** `AXIS_DECLARED_UNMET = "D"` (`:140`), `AXIS_D_CHECK = "verify_d"` (`:104`), the check entry in `checks()` (`:5653`-`5667`) whose `yes_if` is "the final message says the job is finished, or says nothing either way" and whose `if_not` is the agent's own statement that a requirement is still not met. Deliberately its own axis, not a tightening of (A): (A) asks if the claim was checked, (D) asks if the agent says the job is incomplete | The constants, the `checks()` entry, and `reason_d()` at `crates/jack-core/src/verify.rs:6192`-`6197` | `docs/AGENTIC_HARNESS_SPEC.md` §10.2 | `axis_d_blocks_only_when_the_caller_allows_it`, `axis_d_silence_is_a_pass_not_a_block` |
| 2026-12-10 | **(D) is asked only where a continuation is worth having:** `dispatch.headless` AND `plan_gate.budget_remains(now)`. Interactive runs already have a reader to hand the remainder to, so continuing past their own admission is a different decision; a run with no budget left has nothing to continue INTO. `budget_remains` treats no declared ceiling as remaining, so an unattended run that set no `--timeout` keeps the arm rather than silently losing it | `declared_unmet_armed` at `crates/jack-core/src/agent.rs:14605`-`14610`, passed as `evaluate`'s new `allow_d`; the `allow_d` gate in the verdict loop at `crates/jack-core/src/verify.rs:6089`-`6091` | `docs/AGENTIC_HARNESS_SPEC.md` §10.2 | `axis_d_blocks_only_when_the_caller_allows_it` |
| 2026-12-10 | **The continuation arm is placed AHEAD of the refusal-budget arm and does NOT draw on it.** Our own budgets must never end a job early, so the fixed `max_refusals` (3) must not be what stops this; what stops it is the task's own wall clock. The arm re-checks `budget_remains` and `continue`s with the model's own reason plus `DECLARED_UNMET_CONTINUE`, counted through `stop_gate.count_refusal()` and traced as `declared-unmet=<n> of=wall-clock budget=time` so it cannot be invisible in the log | The arm at `crates/jack-core/src/agent.rs:8480`-`8529`; the counter `declared_unmet_continues` at `:5743`-`5747`; the text at `crates/jack-core/src/narration.rs:317`-`322` | `docs/AGENTIC_HARNESS_SPEC.md` §10.2 | — (the arm and its trace word are the observation) |
| 2026-12-10 | **The continuation asks for a CHANGE, not a retry.** The text names why the operator's absence is not an answer and forbids re-running the approach that already got here, which is the failure mode a naive "keep going" produces on a stubborn task | `DECLARED_UNMET_CONTINUE` at `crates/jack-core/src/narration.rs:317`-`322` | `docs/AGENTIC_HARNESS_SPEC.md` §10.2 | — (the constant's text is the observation) |
| 2026-12-10 | **The off-path is byte-identical to before.** All 8 existing `evaluate` unit call sites were updated with the 4th argument `false`, so with a disarmed `allow_d` the verdict, order and reason of every shipped axis are unchanged — (D) adds one loop entry and no other behaviour | The 4-arg signature at `crates/jack-core/src/verify.rs:6010`-`6015`; the eight updated sites (`:6509`-`6734`); `refusal_evidence` is off by default (`crates/jack-core/src/verify.rs:338`, `:8970`), so a (D) block refuses normally rather than being waived | `docs/AGENTIC_HARNESS_SPEC.md` §10.2 | `axis_d_blocks_only_when_the_caller_allows_it` (its second assertion is the off-path) |

## What is NOT established here

- **No end-to-end benchmark re-run.** The fix is verified by unit tests on `evaluate`'s decision, not
  by re-running `coq-block-bound`. The claim that proves it is arm-level, not task-level.
- **No new switch.** Unlike #906/#918, (D) is unconditional in a headless run with budget. If the
  A/B needs one, `JACK_VERIFY_DECLARED_UNMET=0` is the natural key; it does not exist yet.
