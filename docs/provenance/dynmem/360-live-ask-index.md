# Provenance — dynmem / the live ask is not a tool round (#360, part 1)

Observation-backed provenance for the `live_ask_index` predicate fix. The observation is issue #360's
field report on a long resumed session (`8c5a2fc5`, 784 `#434 ask-reseat-skipped reason=results-bearing`
vs 31 `ask-reseated`): the `[recovery]` steer block is appended to a tool_result message with
`is_meta: false`, so the round became the newest text-carrying non-meta user turn and the operator brief
underneath was lost. **No reference source was read.** The scope below is the predicate in
`crates/jack-dynmem/src/virtualize.rs`, shared by the cue, the pin and the re-seat (#337).

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-15 | **The observed fault: a harness notice in a tool_result message wins the live-ask slot.** Issue #360 records one long tool loop in which Jack appended 9 `[recovery] The last call failed…` notices into tool_result user messages, none marked meta. `live_ask_index` picks the newest non-meta user turn with text, so the first notice became the live ask; `reseat_live_ask` then skipped it as results-bearing (784 skipped vs 31 re-seated) and the brief that opened the turn was folded away with no carry-forward — the lane re-reported START five times in a day | Issue #360 body and the supervisor's transcript follow-up (read via `gh issue view 360`) | — (issue report) | — (the report is the observation) |
| 2026-12-15 | **The fix is one predicate: a turn carrying `tool_result` blocks is a tool round, never the ask.** `live_ask_index` (`crates/jack-dynmem/src/virtualize.rs:915`) now requires `tool_result_ids().is_empty()` in addition to `is_user_turn()`, `!is_meta()` and non-empty `user_text()`. A tool-result user message that also carries a `Text` block (the #640 recovery steer / #680 stall warning) is skipped, so the scan finds the real brief underneath — the cue, the pin and the re-seat agree because they share the predicate (#337) | `crates/jack-dynmem/src/virtualize.rs:915`; the #360 failing test at `crates/jack-core/src/agent.rs:23196` (`a_recovery_notice_in_a_tool_result_message_never_evicts_the_brief`) fails before the change and passes after | — | `crates/jack-core/src/agent.rs` (`a_recovery_notice_in_a_tool_result_message_never_evicts_the_brief`) |
