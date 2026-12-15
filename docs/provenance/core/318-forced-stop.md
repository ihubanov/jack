# Provenance — core — the forced stop, rule (1) (#318)

#318 item 5, operator-approved: **rule (1), the forced stop.** A signature the evidence proves dead
— at least `MIN_DEAD_PROOFS` (2) dead proofs and NOT ONE fixable proof — ends the run when the
model picks a real action on it. It is gated on its own switch `JACK_REASONING_STOPS_FORCE`
(default off), so the refusal half keeps shipping alone and the arm can be A/B'd on its own; with
the switch off the verdict is a no-op.

The rule sits in `decide()` ahead of the give-up refusal and the swap, and `decide()` itself only
returns `StopVerdict::ForceStop` — the decision never ends anything. The caller (`agent.rs`) is
where the run ends: the verdict sets a pending forced stop that is held to the round boundary so
the transcript stays paired, and the run returns `TurnOutcome::StopCondition(StopCondition::ForcedStop)`.

Mixed evidence never forces: any fixable proof at all means the signature has been cleared, so it
is not proven dead. Neither the give-up kind nor an exploration pick is a real action, so neither
can force.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-15 | Rule (1) fires only on `dead >= MIN_DEAD_PROOFS` (2) with `fixable == 0` and a real-action pick; one dead proof, mixed evidence, the give-up kind and an exploration pick all return `Allow` | `decide()` in `crates/jack-core/src/reasoning_stops.rs`; the unit tests `a_forced_stop_needs_two_dead_proofs_and_no_fixable_proof`, `mixed_evidence_never_forces_a_stop` and `a_give_up_or_exploration_pick_is_never_forced_to_a_stop` | — | — (`crates/jack-core/src/reasoning_stops.rs`) |
| 2026-12-15 | `JACK_REASONING_STOPS_FORCE` defaults off and is resolved by `ReasoningSettings::from_env`; the force arm is read at the verdict site (`agent.rs`), so an off install ends nothing | `ReasoningSettings::from_env` arm and the `ForceStop` match arm in `crates/jack-core/src/agent.rs` | — | — (`crates/jack-core/src/reasoning.rs`, `crates/jack-core/src/agent.rs`) |
| 2026-12-15 | The run ends with `TurnOutcome::StopCondition(StopCondition::ForcedStop)`, whose `plain_english` names the forced stop; the condition is named `forced_stop` in the self-map | `stop.rs` variant and its render test; `condition_name` arm in `crates/jack-cli/src/selfmap.rs` (the emitted `conditions` array follows at the next regen, #412) | — | — (`crates/jack-core/src/stop.rs`) |
| 2026-12-15 | The task summary line always carries `stop_force=N` (0 on an OFF arm), separate from `stop_refused` and `stop_swapped` so the A/B reads one line | `DecisionCounters`/`DecisionTally` fields and `task_end_summary` tests in `crates/jack-cli/src/turn.rs` | — | — |
| 2026-12-15 | The `stop-evidence-armed` vitals row names the force arm among the armed arms (all four swap/force combinations) | `stop_evidence_row_at` in `crates/jack-cli/src/vitals.rs`; the test `the_stop_evidence_row_names_the_arm_the_force_flag_arms` | — | — |
| 2026-12-15 | The turn-summary wire field for the force count is spelled `stop_force=` (not `stop_forced=`): `stop_forced=` contains the substring `forced=`, which the #788 safety-case gate (`crates/jack-cli/tests/reasoning_count_fill_752.rs::an_interactive_session_with_explore_armed_never_forces`) greps as its "no forcing line at all" marker, so the always-present OFF-arm field failed the gate with no forced stop having fired | Failing gate on PR #367 (`!debug.contains("forced=")` red on feature-gates); the same test green on the Jetson after the rename (`an_interactive_session_with_explore_armed_never_forces ... ok`) | — | — (`crates/jack-cli/src/turn.rs`, `crates/jack-core/src/reasoning.rs`) |
