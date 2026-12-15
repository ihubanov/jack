# Provenance — core — the stop refusal and its swap half (#318)

#318 ports the "fix E" stop rules behind one switch, `JACK_REASONING_STOPS`, with the proven-fix
swap behind its own sub-flag `JACK_REASONING_STOPS_SWAP`. Both are off by default, so an ordinary
launch is byte-identical and the A/B is armable by environment alone.

Two things are recorded here because they are measurable facts about Jack's own code, not because
any behaviour of a reference source was reproduced.

**The leave-one-out posterior.** The swap picks the best alternative by
`(ok_c + 1) * (n_i + 2) > (ok_i + 1) * (n_c + 2)` — a smoothed success rate, so a 1-of-1 candidate
cannot outrank a 9-of-10 one on its single lucky try alone. Candidates are filtered to
`clears >= MIN_FIXABLE_PROOFS` (2) before that comparison, and the pick itself is swapped away from
only at `tries >= MIN_SWAP_TRIES` (3) with `clears == 0`.

**A switch whose only caller is a test proves nothing.** The three earlier reasoning switches
(`JACK_REASONING_AGENT`/`_PARTS`/`_FIXED_RULE`) had no production caller — `ReasoningSettings::from_env`
was reached only from tests and `Agent::new` set `reasoning: None` — so they were readable and
unread. This branch wires the switch through the one production seam (`reasoning_window`,
`crates/jack-cli/src/turn.rs`), which is what makes the gate testable from a real launch rather
than from a unit test.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-15 | The rule never ends the turn: a refusal appends a directive to the steer that already exists, and the model decides | reading the injection site in `crates/jack-core/src/agent.rs` (`append_directive` beside `recovery_line`) | `docs/spec/dynmem/reasoning-agent.md` | — |
| 2026-12-15 | `MIN_SWAP_TRIES = 3`, `MIN_FIXABLE_PROOFS = 2`, alternatives ranked by `(ok+1)/(n+2)` | constants and `better()` read in `crates/jack-core/src/reasoning_stops.rs`; asserted by the 22 unit tests on the decision | — | — |
| 2026-12-15 | An exploration pick is not a swap target — code chose it, so it has no record to swap away from | guard added in `decide()`, one-line `RECOVERY_KINDS.contains` early return | — | — |
| 2026-12-15 | Both switches resolve through `from_env` and default off; the evidence sidecar sits in the RESOLVED lessons directory, not the config home | `ReasoningSettings::from_env` arm + `reasoning_window`'s `with_stop_evidence(lessons.dir.join(...))` | — | — |
