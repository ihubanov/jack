# Provenance — core — #153 a budget must never stop an unattended job

**The observation.** An unattended TB4 run (freecad-spring-clip) spent 23 minutes and 12 rounds in
hidden reasoning: the reply hit `max_tokens` inside the thinking, which produced no text, and the
empty cap turn ran the shipped escape ladder out. The ladder is two rungs, once per run (`raise`,
then effort `low`), so the third overflow took the `action=end` branch and the job died with a
beautiful plan and no artifact. Final text before the wall: *"Let me work out the profile geometry
numerically before writing the final script."*

**The mechanism.** `empty_capped` (`crates/jack-core/src/agent.rs`) is the predicate for "an empty
turn that stopped on the cap". Its escape rungs are both gated on `cap_escapes < CAP_ESCAPE_ROUNDS`
(= 2), so an empty cap turn past the second finds every rung unavailable and falls through to the
end. The budget never ran out; a two-rung counter did.

**What changed.** Two rungs above the shipped pair, plus a switch:

1. **Rung 3 — thinking OFF + act-now nudge.** Hidden reasoning is switched off for the rest of the
   run (`CallOptions.thinking = Some("disabled")`, the wire shape already measured for `adaptive` on
   both adapters), which removes the channel that overflowed rather than shrinking it, and the nudge
   asks for the artifact instead of more deliberation.
2. **Rung 4 — fresh context.** The transcript the model keeps re-reading (its own 250k characters
   of deliberation) is replaced with the original ask and a short progress note, so the next round
   starts from a small request. Guarded by the wall clock (`PlanGate::budget_remains`) because it
   discards context, and skipped twice — `cap_escape_thinking_off` already orders it after rung 3.
3. **`JACK_CAP_ESCAPE`** — ON unless explicitly falsy. Falsy restores the shipped two-rung/end
   behaviour for the A/B arm. Read once per run, like every other switch.

Rungs 3-4 are bounded by the wall clock, with `CAP_ESCAPE_CYCLES` (= 16) as the sanity ceiling for a
deployment that declared none. The ruling the issue states is followed literally: the only bound is
the budget. Scope is unchanged — `dispatch.headless` gates every rung, so an interactive session is
byte-identical and still ends after the two shipped rounds with the cause named to the reader.

**Failing-first.** `repeated_cap_overflow_escalates_instead_of_ending_the_unattended_run` scripts
five empty cap turns (enough to exhaust both shipped rungs and cycle 3 and 4) then a real answer. On
the pre-change tree the run ends at two rounds with `assistant_text == ""`; after the change it
reaches the answer and every round from the third overflow states `thinking = Some("disabled")`. The
interactive pair `an_interactive_cap_overflow_still_ends_after_the_two_shipped_rounds` pins the
scoping in the other direction. `cap_escape_is_on_unless_explicitly_falsy` pins the default.
