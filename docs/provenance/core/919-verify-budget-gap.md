# Provenance — core — #919 a spent verify allowance is an evidence gap, not a failed run

**The observation.** When the verify allowance ran out, three separate surfaces filed the run as an
ERROR, and one of them disagrees with the exit code — so the same run was a failure on the wire and
a success to the shell, and every consumer had to pick which to believe:

| surface | pre-fix value | where on `origin/main` |
|---|---|---|
| `stop_reason` on the terminal `result` line | `"error"` | `crates/jack-cli/src/turn.rs:5417` — `BudgetExhausted` shared one arm with `MaxTurns`/`Degenerate`/`Waiting` → `StopReason::Error` at `:5430` |
| `subtype` | `"error"` | `crates/jack-core/src/agent.rs:2128`-area: `BudgetExhausted` is not `EndTurn`, so `verdict` falls to `NotEndTurn` and `subtype()` maps it to `"error"` |
| process exit code | `0` | `agent.rs` `TurnVerdict::exit_code`: `Success \| NotEndTurn => 0` |

The error word is load-bearing, not cosmetic: `ResultEvent::with_subtype` derives
`is_error = subtype != "success"` (`crates/jack-tui/src/stream_json.rs:1304`), so a `"error"` subtype
marks the whole run failed to anything reading the stream — including a benchmark harness, which
retries it. That is the operator's complaint inverted: *a budget never stops the job* — done, and
done right is the goal, so running out of the ability to prove the rest is a stated gap in the
evidence, not a defect in the run.

**What the ending actually means.** `BudgetExhausted` is reached only after the gate refused every
time it was allowed to and the model answered the last steer with nothing (the site at
`agent.rs:6725`, budget `"refusal budget"`), or a verification child spent its tool budget
(`:8025` and `:8079`, budget `"verification tool budget"`). The run did its work; the goal is what
could not be closed. `unproven` already carries the sentence naming what the run stopped being able
to prove (`stop.rs:128`), so the cause is never silent.

**The change.** `StopReason::BudgetExhausted` is its own variant
(`crates/jack-tui/src/lib.rs`), its own wire word `"budget_exhausted"`
(`stream_json.rs` `stop_reason_str`), and its own status-row sentence
`"stopped: evidence gap"` (`lib.rs:215` `footer`) rather than the generic `failed`. `terminal_subtype`
(`turn.rs:6584`) maps the pair (`BudgetExhausted`, not-success) to `"evidence_gap"`. Every other
ending keeps the verdict's own subtype — the arm is scoped to the one outcome. The mapping was
lifted out of `emit_result` into `stop_reason_of` so the test drives it without building a
`Prepared`.

**Deliberately unchanged.** The verdict stays `NotEndTurn` and the exit code stays `0` — the run did
not fail, and pre-existing callers are not re-broken by a new non-zero code. A turn that spent its
allowance AND produced no answer at all is still an error by the ordinary empty-turn rule (#193,
§4.4 #543): `evidence_gap` names the gap but does not paper over an empty reply.

**Not reproduced.** The reference binary is not exercised here; every row above is a read of
`origin/main` plus the compiled tests in `turn.rs` `engine_tests` (`a_spent_verify_budget_is_not_
filed_as_an_error`, `a_spent_verify_budget_reports_evidence_gap`,
`other_endings_keep_the_verdict_subtype`). Unmeasured: how a real harness reacts to
`evidence_gap` — no harness was run against this branch.

**The gate test this change breaks, and why the test was the obsolete half.** Dropping the branch
from batch 12 reddened `a_gate_switch_in_a_write_position_is_answered_and_counted_without_escaping_
the_gate` (`crates/jack-cli/tests/gate_attempts_646.rs`) at its "the two arms must block at the same
point" assertion, measured as `exporting=evidence_gap` vs `control=error`. That assertion read
`subtype` across the pair to mean "same point", and `subtype` was a fair proxy only while every
refusal mapped to the one word `error` — which is exactly what this change removes. The pair does
still block at the same point, and the remaining `num_turns` equality is what keeps measuring it;
what changed is that `subtype` now carries the same rung information `outcome` already carried
(#649). The test was therefore updated rather than the contract: `num_turns` equality stays, and the
subtypes are pinned PER ARM (`evidence_gap` for the spent refusal budget, `error` for the
unreachable judge), so a future collapse of the two rungs back onto one word reds again.
