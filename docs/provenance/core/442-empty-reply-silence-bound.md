# Provenance — core — #442 the empty-reply silence bound must not end a turn on an unspent refusal budget

**The observation.** A debug log from 2026-12-16 (session db8bf6cc) showed a turn ending with
the operator facing the footer `the run spent its refusal budget; it stopped without proving
unverified: 3 acceptance criteria were still not proved…` while the refusal budget was **not**
spent:

| line | timestamp | what it said |
|---|---|---|
| `stop-gate-refusal: axis=A refusal=3 of=5` | 18:24:04.819Z | 3 of 5 refusals handed back |
| rounds 12-14, `action=escape-empty` | 18:25:xx | transport-empty replies, `retries=3/3 escape=3/3` |
| `action=end-verify-steer refusals=3 of=5 empty_refusals=6 of=3` | 18:25:38.100Z | the turn ended here |
| `done-check: task=… cannot-verify unverified: 3 acceptance criteria…` | same second | the footer names the unspent refusal budget |

The ending came from the empty-reply arm in the turn loop: `silence_spent = empty_refusals >=
EMPTY_REPLY_SILENCES` (3), folded into `gate_silence_spent = silence_spent || (steer &&
empty_retries >= EMPTY_REPLY_RETRY_MAX && refusals >= budget)`. The first disjunct let three
transport-empty replies end the turn regardless of the refusal budget, and the ending then
reported `TurnOutcome::BudgetExhausted { budget: "refusal budget", … }`. The refusal budget
bounds how often the gate may refuse; it says nothing about the provider dropping a stream, so
an empty reply with refusals left was ending the job on a budget that had two refusals of
allowance still in hand.

**What changed.**

- `gate_silence_spent` is now `silence_bound && refusals >= budget`, where `silence_bound =
  silence_spent || (steer && empty_retries >= EMPTY_REPLY_RETRY_MAX)`. While the refusal budget
  is unspent, an empty reply falls through to the gate, which refuses and steers again (advancing
  `refusals`), instead of ending the turn.
- An evidence refusal handed back by the loop now also advances the run's shared `refusals`
  counter (`refusals = refusals.saturating_add(1)` at the `decision.evidence_refusal` arm), so
  empty replies count against ONE refusal bound (plus the separate execution-evidence cap)
  instead of two stacked ones — evidence refusals and judge refusals no longer each get a full
  `max_refusals` allowance on the same ladder (14 calls against the 10-call ceiling of
  `agent::tests::empty_replies_to_a_verify_refusal_end_the_turn_within_the_budget`).
- The unarmed-gate `unarmed_spent` arm is untouched, so a run with no gate keeps its existing
  bound.
- The ending still names `refusal budget` only after the budget is actually spent.

**Established by** `the_silence_bound_does_not_end_a_turn_while_the_refusal_budget_is_unspent` in
`crates/jack-core/tests/refusal_budget_442.rs` (added in PR #461): a stub provider scripted with
one tool turn followed by empty turns asserts the run produces 5 stop-gate blocks (the full
`max_refusals = 5` budget) before ending `BudgetExhausted("refusal budget")`. On the parent
commit the same run ends after 3 blocks with the budget unspent.

Observation only — no reference source read.
