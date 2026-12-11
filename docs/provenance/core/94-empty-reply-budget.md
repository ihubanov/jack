# Provenance — core — #94 an empty reply must count toward the stop logic

**The observation.** A gated run could refuse and get an empty reply forever without ever ending.
Reproduced in the report as **80 stop-gate blocks in 16 minutes** with the pane showing `Working`
throughout and no budget firing.

The loop, as traced in the trace lines:

| step | what the loop did | why it could not exit |
|---|---|---|
| 1 | the model claimed done | the derived criteria cite nothing, so the goal cannot be proved from the log |
| 2 | the gate refused and pushed a verify steer | the refusal budget has correction turns left, so it extends |
| 3 | the provider answered **`input_tokens=0 output_tokens=0`**, HTTP 200, no blocks | — |
| 4 | `turn.blocks.is_empty()` → the #686/#892 empty arm | the turn ends here only if it is a **steer** or the refusal budget is spent |
| 5 | the gate saw a fresh turn with nothing to judge | it has no goal to refuse from a zero-block turn, so it did not extend |
| 6 | no steer was pushed, so back to step 3 | and around again |

The load-bearing detail is step 5/6: `is_verify_steer` matches a **meta turn carrying
`VERIFY_STEER_TAIL`**, and the ending condition was `steer && empty_refusals >= budget`. It was
written on the theory that the gate refuses every empty before it, so the last empty of any run is
necessarily a steer. That holds while the provider answers something. It fails in exactly the case
the bound exists for — a provider that has stopped answering at all — because the gate cannot
refuse a turn it cannot judge, and the extension the run needs is itself a call that comes back
empty. The counter (`empty_refusals`) climbed past the budget with no reader.

Two facts measured off the trace, both of which the fix had to respect:

- the refusals re-fired about every **3 s for 16 minutes**, roughly the length of the blip, so the
  same burst was re-entered rather than waited out — the #813 wait is spent by the first empty and
  this path had no wait of its own;
- `refusals` never moves while replies stay empty, because the count is taken at the gate's
  **hand-back**, which an empty turn never reaches — so any condition gated on `refusals >= budget`
  is unreachable here.

**What changed.**

- the end condition is `empty_refusals >= budget`, with the `steer` guard dropped: the count is fed
  by the fact (an empty reply) instead of by a decision, so the arms it is meant to rescue cannot
  starve it. The #804 arm is kept beside it unchanged, so nothing that ended before ends later.
- the empty arm returns to the gate on the **count** rather than on the kind of turn, so an armed
  gate always gets its extension call and an unarmed one keeps #813's `action=end` untouched.
- a jittered doubling wait (`EMPTY_REPLY_SILENCE_BASE_MS`) is taken before the next round, so the
  loop is no longer a tight burst. A cancel still ends the turn: it uses the transport's own
  sleeper.
- a **transport-failed** call is counted by the same budget and recovered in place, then surfaced
  as itself once the bound is reached — it never lands on the gate as though it were an answer.

**Established by** the `an_empty_reply_loop_ends_inside_the_bound` row in
`crates/jack-core/tests/stale_goals_804.rs`: a stub provider that answers every call with nothing,
asserting the run terminates inside `budget + 8` turns and ends unverified. Before the fix the run
needed an external turn cap to stop; the bounded `turns` assertion is what makes a regression fail
loudly instead of hanging.

Observation only — no reference source read.
