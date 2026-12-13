# Provenance — agents — #216 a transport-failure empty reply is retried, even under the armed gate

**Provenance class: `observed`.** The trigger is a real trace: the operator's 6-hour autonomous
download loop (session `c449a5c8`, debug sink `~/.jack/debug/jack-3840158.txt` lines 5380-5390)
dropped its stream at round 751. The loop classified it correctly — the cause sentence ends "a
transport failure, not an empty answer: the turn can be continued" — logged `action=continue`, then
`action=wait wait=4067ms`, and **never re-sent**. `done-check: … answered=false` and the stop gate
(`axis=U decision=unreachable`) ended the turn ~7 s later; the run idled until a human typed
"continue".

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-13 | **An empty reply carrying no stop reason is re-sent under the verify gate instead of being sent back to the gate.** #892 (send an armed-gate empty home to the gate) is right for a reply the gate can JUDGE: it re-refuses in one call. A transport failure carries **zero content blocks**, so the gate has nothing to judge — it answers `axis=U unreachable` and the turn ends on the first blip. Nothing was refused, so re-sending is the whole answer; the latch (`EMPTY_REPLY_RETRY_MAX`) still bounds it. | The retry arm at `crates/jack-core/src/agent.rs:7233` is now conditioned on `last_turn.stop_reason.is_none() \|\| !self.config.verify.gate`; graded by `crates/jack-core/tests/transport_empty_216.rs` — `a_transport_empty_under_the_gate_is_retried_and_recovers` asserts the second call (the retry) EXISTS and the turn finishes on its text, and `a_persistent_transport_empty_still_ends_after_the_retries` pins the bound. | `docs/spec` §4.4 (degenerate output) | `crates/jack-core/tests/transport_empty_216.rs` |

## Third observation (#232 — the `!steer` half was the hole)

The `!steer` exclusion #217 introduced was the last hole in the same predicate, and it is the one an
INTERACTIVE turn actually hits. A turn under the gate spends most of its empties answering steers,
so the shape the operator kept losing was exactly the one the exclusion called a genuine empty: the
gate refused, the steer went out, the transport dropped the stream the answer would have arrived on
(`!steer` then skipped the ladder, spent `empty_refusals` and ended the turn), and the retry the
trace had just logged was never sent — spec lane pid 2606629, rounds 41 and 145, on a build that
already contained #217.

The stop reason is the WHOLE test: `transport_failure` is `last_turn.stop_reason.is_none()`, with no
steer term. A steer whose stream ends with no stop reason is the transport fault, not a model that
declined the steer — the model never spoke. The ladder is the bound that still terminates a steer
that is genuinely silent, so this is not a loop.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-13 | **A transport-failure empty is retried even when it answers a verify steer.** `transport_failure` drops the `!steer` term, so the route is decided by the stop reason alone and an interactive steer's dropped stream takes the retry ladder instead of ending the turn. An empty that CARRIES a stop reason keeps the #804/#892 budget-and-steer ending untouched. | `crates/jack-core/tests/transport_empty_216.rs`: `a_transport_empty_answering_a_steer_is_retried_and_recovers` (the second `stream()` call is the observable, and the turn finishes on its text) and `a_steered_transport_empty_still_ends_after_the_retries` (the ladder still bounds it at `1 + EMPTY_REPLY_RETRY_MAX` calls) | `docs/spec/core/post-stream-recovery-empty-burst-unattended.md` §3.1 | `crates/jack-core/tests/transport_empty_216.rs` |
| 2026-12-13 | **That retry is a FRESH logical call: the #292 tag restarts at `1`, and the row pins `[1, 1]`.** The ladder's `continue` sits in the turn loop, ABOVE the `stream_turn_with_retry` wrapper that owns the `attempt` counter, so the re-send re-enters that wrapper and counts from 1 again (`agent.rs:10616` hands whatever it is given to `Transport::send_with_attempt`). The first draft of this PR claimed `attempt=2` and CI reds it here — worth pinning because the tag is what an operator's own trace reads, and moving the ladder BELOW the wrapper would silently change it. The turn finishes on the retry's text, so the walk does not end where the old `!steer` classification ended it. | `crates/jack-core/tests/transport_empty_232.rs` — `a_steered_transport_empty_is_retried_and_finishes` asserts the tags are exactly `[1, 1]` and the call count 2, then that the turn ends `EndTurn` with a `Success` verdict on the retry's `"ok"`. The stub transport overrides `send_with_attempt` (the trait default forwards to `send` at `wire.rs:972` and would drop the tag), so a tag the loop failed to pass surfaces as `1` and reds the row | `docs/spec/core/post-stream-recovery-empty-burst-unattended.md` §3.1 | `crates/jack-core/tests/transport_empty_232.rs` |

**The two arms are deliberately asymmetric and must stay so.** The other `!self.config.verify.gate`
in the same block (`agent.rs:7362`) gates the bare `continue` that skips §4.4 and returns to the
gate; it is left alone. The gate's `unreachable` answer on a zero-block turn is exactly why the
retry arm now runs *before* it rather than the fall-through being changed.

**Non-coverage:** the wait before the retry is the shipped ladder's own (`EMPTY_REPLY_RETRY_BASE_MS`,
jittered). The reported 4067 ms `action=wait` comes from the `EMPTY_REPLY_SILENCE_BASE_MS` pair, which
that logged line still emits; that line is a trace record, not the retry decision, and it was the
misleading half of the report — it printed a wait and no retry followed it, which is the shape this
change removes. The unarmed-gate sibling shape (#725) is covered separately by
`tests/empty_stream_retry_725.rs` and is unaffected.

## Second observation (#217 — the gate-first regression)

The first cut keyed the retry on `!self.config.verify.gate` alone, which was too broad: with the
gate armed it retried EVERY empty, so `empty_refusals` climbed and `silence_spent` ended the turn
before the gate ever saw an empty to refuse. `agent::tests::empty_replies_to_a_verify_refusal_end_the_turn_within_the_budget`
went RED at its "the gate must have refused and steered at least once" assertion — an existing test,
not weakened here.

The discriminator is the FAULT, not the gate state:

- a stop-reason-less empty is a transport failure — retried, and it does NOT spend `empty_refusals`
  (the gate never judged it, so counting it is what ended the turn early). The retry latch bounds
  it, after which the turn falls through to the gate like any empty. Since #232 this holds whether
  or not the empty answers a steer; the `!steer` half below was the last hole.
- a genuine empty — one that carries a stop reason — keeps the #892 path: it counts against the
  refusal budget and the refusal/steer ladder runs.

Observed in the same run: with nothing ever claimed, a permanently empty stream ends `EndTurn` with
`verified=false`. That is correct, not a bug — the gate had zero blocks to judge, so it never refused
and nothing was left claimed-but-unproved. The bound that matters there is the CALL COUNT
(`1 + EMPTY_REPLY_RETRY_MAX`), which is what the second row now asserts instead of an outcome it
never had grounds to pin.
