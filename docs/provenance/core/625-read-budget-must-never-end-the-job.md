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
- On the pre-fix tree the loop had no check tying an armed turn's `EndTurn` to whether the turn
  actually handed off; a tool-free turn ended the run, and the `auto-dispatch-outcome` line
  reported `local` with no spawn. That is the silent drop.
