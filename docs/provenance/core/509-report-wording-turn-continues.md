# Provenance — core — the subtask-failure report still said the turn was ending (#509 finding 6)

The observation that motivated this change: the graph-subtask ladder's failure report
(`Agent::subtask_failure_report`, `crates/jack-core/src/agent.rs`) printed the sentence
"graph subtasks: {} failed and nothing else is ready — ending the turn." That was true when the
report was written (#782 item 3), but #489 (commit `5225070f8`, landed via PR #499) made the
escalation arm report once and **fall through** instead of returning
`TurnOutcome::StopCondition(SubtaskExhausted)`, so the main agent keeps control and continues the
turn. The sentence therefore told the operator and the model the turn had ended when it had not.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2027-01-08 | **The report now says what really happens: the turn continues and the failed subtask's unfinished work is reported for the main agent to finish inline.** Wording changed at `crates/jack-core/src/agent.rs` (`subtask_failure_report`: "nothing else is ready — the turn continues" and "Their unfinished work is reported here for you to finish inline"), with the doc comment updated to record the #489 fall-through. The #782 replay test gained two clauses pinning the new wording: the report must contain "the turn continues" and must NOT contain "ending the turn". No assertion on the old sentence existed anywhere else (`grep -rn 'ending the turn\\|is what is left for you' crates/ --include='*.rs'` found only the report itself) | Jetson run of `cargo test -p jack-core --test 782_subtask_escalation_replay` and `--test 489_subtask_escalation_inline` on the copied tree at `759c54a3f` + the wording change; the new #509 clauses were confirmed load-bearing by reverting the wording in the remote copy only and re-running 782 (it goes RED on the new assertion). rustfmt `--check` clean on the two touched files | `docs/spec/core/cli-surface.md` | `crates/jack-core/src/agent.rs`; `crates/jack-core/tests/782_subtask_escalation_replay.rs` |
