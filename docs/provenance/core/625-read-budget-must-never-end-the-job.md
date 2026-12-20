# Provenance — core — #625 A read-budget nudge must never end the job

**Design statement.** A budget may tell the model to stop READING. It must never be what ends the
job. Concretely, an armed lead turn that hits its read-only inspection budget may be told "you have
read enough, the brief is writable", but the turn still has to end in a hand-off (a spawn) or in the
model plainly saying the request is not work. A plain-text-only turn end that silently drops the
work is the defect: nothing was spawned, nothing was written, and the operator's request is gone.

**Where the nudge is emitted.** `crates/jack-core/src/agent.rs` — `append_lead_read_nudge` pushes
`crate::read_budget::armed_inspection_nudge_message(transcript)` and logs
`jack-read-budget: nudged armed lead to hand off`. The text is built by
`armed_inspection_nudge` in `crates/jack-core/src/read_budget.rs`.

**Observed shape (this session, on the fix's own branch tree).** The read budget is a real, live
counter: a session that hits the child/lead read budget has every further read-only tool call
refused with `<read-budget>Read budget spent: N read-only tool calls since your last edit ...</read-budget>`
and the ledger offers "make the change now with `Write`". That is the intended behaviour for a
child, and it is the boundary the armed-lead test drives.

**Behaviour claims.**

- The armed inspection nudge is a *reminder*, not a stop: `ARMED_INSPECTION_BUDGET` (6) is far
  below `LEAD_NUDGE_BUDGET` (60), and the armed path never refuses a call.
- **The text (pre-fix, observed):** it read "Stop surveying and spawn the teammate(s) with the
  Agent tool now, **then end the turn**." That clause is the defect: it told an armed lead that
  ending the turn was the completion of the instruction. Post-fix it reads "Spawn the teammate(s)
  with the Agent tool now; if you do not hand off, keep working on the request yourself." — the
  nudge may tell the lead to stop READING, never to end the turn. Pinned by
  `the_armed_inspection_budget_fires_well_before_the_lead_budget` (asserts the text contains no
  "end the turn" and no "stop", and does contain "keep working").
- **The measurement (#625, 2026-12-19, 167 `nudged armed lead to hand off` lines across 51 debug
  log files):** after the nudge, 129 (77.2%) took another non-Agent tool call, 26 (15.6%) made an
  Agent call (10 of which actually started a child), and **8 (4.8%) ended the turn with no tool
  call at all** — the silent drop. A wider mtime-today window (233 hits) gives 12/233 = 5.2%. The
  debug logs carry no assistant text on the answering call, so "no tool end" cannot be split into
  "replied in text" vs "empty reply" from them alone. The defect is therefore narrow, not the
  majority outcome.
- **No code path ends the turn on the nudge** (checked): `append_lead_read_nudge` only pushes the
  message and logs; it never returns an outcome. What ended the run was the model's own `EndTurn`,
  which after the fix is caught by the bounded `handoff_continues` arm in `agent.rs` (armed +
  `EndTurn` + no hand-off + not a plain-text "not work" → re-prompted with
  `read_budget::HAND_OFF_CONTINUE`, at most `narration::MAX_CONTINUATIONS` times).
- **The arm is SCOPED to the nudge, and to the tool the re-prompt names (PR #632 fix).** The first
  cut fired on *any* armed plain-text ending, on the reasoning that `is_armed()` stays true for the
  whole armed turn — which re-prompted every legitimate plain-text end of an armed turn and broke 20
  existing tests (an interactive question ending, an armed turn that reports its dispatch outcome,
  the folded-request tests, a multi-step turn writing no task, …). The scope is now the defect's own
  shape: `armed_nudge_rode_request` is set/cleared in `append_lead_read_nudge` per REQUEST, so the
  arm fires only when the reply now in hand came from the request that carried the nudge. An armed
  turn nudged three rounds earlier that kept working and finally answered in plain text is an
  ordinary ending and ends. "No tool call" is structural (`if !calls.is_empty()` ends in
  `continue`), not a clause. Pinned by the scoping witness in
  `an_armed_turn_may_not_end_on_plain_text_after_the_hand_off_nudge` (the re-prompt is the request
  immediately after the nudge-carrying one) and by `an_armed_turn_reports_its_dispatch_outcome`
  (un-nudged armed plain-text end still ends).
- **Observation that forced a second scoping clause (`can_hand_off`).** The per-request witness alone
  still over-fired on `crates/jack-core/tests/774_planner_replan_replay.rs`:
  `repeated_branch_events_stop_injecting_after_the_budget` builds an armed agent (default
  `DispatchSettings` = `DispatchMode::Always`, so `is_armed()` is true) with **one `Read` tool and no
  `Agent` tool**. It makes exactly `ARMED_INSPECTION_BUDGET` (6) reads, so the nudge rides request 7
  and the model's plain-text answer ("note 41394 says the gate rejects a stale lock") is the reply to
  that same request — every prior clause was true (`is_armed()`, `!handed_off()`,
  `armed_nudge_rode_request`, `handoff_continues == 0`, `!declares_not_work`). The re-prompt then
  demanded an 8th model turn the 7-script provider could not serve, and the run died
  `BudgetExhausted { transport failures }` instead of `EndTurn`. The decisive difference from the
  #625 RED test is that the RED agent is granted `agent_tool_definition()` (the `Agent` tool) while
  the 774 agent is not: the re-prompt's two exits are "call the `Agent` tool now" and "state plainly
  this is not work", and an agent with no `Agent` tool in its tool set can make neither. Clause (vi)
  `can_hand_off` (`self.tools().iter().any(|def| def.name == "Agent")`) gates the arm on the tool the
  re-prompt names actually being present — the narrow direction: with `Agent` in the set the arm is
  byte-identical to before, and the RED test (which holds it) still passes.
- **Jetson verification of the scoped arm** (`CARGO_TARGET_DIR=…/target-632`,
  `CARGO_PROFILE_DEV_DEBUG=0`): `jack-core` `read_budget` 25 passed / 0 failed;
  `an_armed_turn_may_not_end_on_plain_text_after_the_hand_off_nudge` 1 passed / 0 failed;
  `jack-core` `agent::tests::` 335 passed / 0 failed (the whole module, which contains every one of
  the 17 `agent::tests::*` names that PR #632's scoping broke). The remaining four tests in the
  failing list run under `--features tui` (they drive the real binary / the TUI); they matched zero
  tests without the feature and are re-run with it.
- On the pre-fix tree the loop had no check tying an armed turn's `EndTurn` to whether the turn
  actually handed off; a tool-free turn ended the run, and the `auto-dispatch-outcome` line
  reported `local` with no spawn. That is the silent drop.
