# Provenance — core — the swap's evidence and the armed-arm name (#318 phase 2)

Phase 1 landed the rule and its decision, and both are already proven by the module's own tests: the
swap fires only on a pick with [`MIN_SWAP_TRIES`] tries and no clears, only towards an action with
[`MIN_FIXABLE_PROOFS`] clears, ranked by the `(ok+1)/(n+2)` posterior mean with a name tie-break so
the choice is the same on every run, and an exploration pick is skipped because code chose it rather
than the model. What phase 2 adds is not more rule — it is that the rule's **evidence becomes
readable** once it fires, which is issue item 6.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-15 | `StopVerdict::Swap` carries `tries` and `clears`, so the `reasoning-stops: swapped stop` debug line states the evidence (`from=… tries=N to=… clears=M`) instead of naming two actions and leaving the reader to replay the store. The counts are the values `decide` actually ranked on, so the line cannot disagree with the decision. | The swap's tests assert the rule but the log site (`agent.rs`) formatted only `from`/`to`; `the_swap_fires_and_picks_the_higher_posterior_mean` now also asserts `tries == 4` and `clears == 3` from the `(retry,4,0)/(narrow,3,3)` record it seeds, which pins the carried values to the ranking inputs. | — | — (`crates/jack-core/src/reasoning_stops.rs`) |
| 2026-12-15 | The `stop-evidence-armed` vitals row names which arm is armed: "refusal and swap arms" with `JACK_REASONING_STOPS_SWAP` on, "refusal arm only (JACK_REASONING_STOPS_SWAP is off)" without it, in the WARN texts and the PASS count alike. | The refusal arm fills the same store, so a bare record count reported a swap-on and a swap-off install as the same thing — and that pair is exactly what the A/B varies. `the_stop_evidence_row_names_the_arm_the_swap_flag_arms` asserts both strings and that the refusal-only text does not contain "swap arms". | — | — (`crates/jack-cli/src/vitals.rs`) |
