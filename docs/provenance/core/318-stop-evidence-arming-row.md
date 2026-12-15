# Provenance — core — a stop-evidence row that sees the store is armed (#318)

#318 wires the retrospective stop rule into the loop. The rule rests on accumulated counts: a
give-up is refused only where a shadow job proved the situation fixable, and only while nothing has
ever proven it dead. Those counts live in a sidecar the run appends to and replays — so the switch
being READ is not the same fact as the file being WRITTEN.

That distinction is the #640 shape exactly (a switch with no production caller): the decision can
run on every failed call while nothing accumulates, every failure then reads "no proof", and the
refusal silently never fires. A unit test cannot catch it, because the test arms the store by hand —
the very call the wiring would be missing. So the row reads the ARTIFACT at the path the run
resolves, through `turn`'s own filename constant rather than a second literal that could drift.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-15 | **`vitals` has a `stop-evidence-armed` row: PASS when the sidecar holds records, WARN when it is absent or empty, SKIP when `JACK_REASONING_STOPS` is off.** The row resolves `run_lessons_root(cwd, config_home)` and joins the now-`pub(crate)` `turn::STOP_EVIDENCE_FILE`, so it names the file the run itself would open. An absent file is WARN and not FAIL because the sidecar is created by the first failed call the rule decides, which a fresh arm legitimately has none of. The pure core `stop_evidence_row_at(dir, switch_on)` takes the directory rather than reading the environment, so every arm is testable. | **The gap, found by grepping the callers:** with the switch on, `record_stop_fixable` had exactly one production caller (agent.rs, success after a recovery pick) while `record_stop_dead_if_stuck` had NONE — so `dead` stayed 0 for every signature and the refusal's `dead == 0` guard could never block. `record_fixable` was confirmed to bump both `tries` and the per-action `clears` the swap ranks on, which is why the fix was the missing caller and not the store. **The row was then necessary because tests cannot see it:** each test arms the store with `with_stop_evidence`, which is the exact call the loop could omit, so a green test proves the store works and says nothing about whether the run reaches it. | — | — (`crates/jack-cli/src/vitals.rs`) |
