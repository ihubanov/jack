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
- The nudge's own text names three exits: "spawn the teammate(s) with the Agent tool now, then end
  the turn", "if this request is genuinely not work, say so in plain text", and nothing else.
- On the pre-fix tree the loop had no check tying an armed turn's `EndTurn` to whether the turn
  actually handed off; a tool-free turn ended the run, and the `auto-dispatch-outcome` line
  reported `local` with no spawn. That is the silent drop.
