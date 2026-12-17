# Provenance — sage — #412: the dead `judge.unavailable` sentinel arm in `check_managed_judge`

The #368 row (2026-12-15, `docs/provenance/sage/368-gate-off-regression.md`) claimed the sentinel
carries the unreachable judge reason "either as `judge.unavailable` or as the `judge.runtime`
prefix `judge unavailable: <reason>`" and that both trip the FAIL. Post-merge review (#412) found
only the prefix has a writer: `judge_report_record` (`crates/jack-cli/src/sage_node.rs`) emits
`mode/model/enabled/device/placement/reason/url/report/runtime` and no `unavailable` field, and
`reconcile_judge` passes `outcome.runtime` alone into `write_judge_report` — so the `judge.unavailable`
half of the reader was dead in production while the unit test drove it with a synthetic object.
This fragment corrects that row; the #368 FAIL behaviour itself is unchanged and still graded.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-17 | **`check_managed_judge`'s FAIL arm keys on ONE sentinel shape: the `judge.runtime` prefix `judge unavailable: <reason>`.** The unreachable `judge.unavailable` read is removed; the prefix string is a single shared const `judge_server::JUDGE_UNAVAILABLE_RUNTIME_PREFIX`, written by `judge_outcome`'s unavailable arm and stripped by the reader, so the two ends cannot drift apart (the failure mode #412 named: a reworded prefix would silently stop the FAIL from firing while a test accepting a shape production never writes stays green). A sentinel carrying a bare `judge.unavailable` key and no prefixed `runtime` is no longer treated as unavailable and falls through to the endpoint SKIP. | Code read of the writer (`judge_report_record`, `crates/jack-cli/src/sage_node.rs`) and producer (`judge_outcome`, `crates/jack-sage/src/judge_server.rs`); graded by `vitals::tests::a_configured_gate_with_an_unavailable_judge_fails_the_row`, which now drives only the reachable `judge.runtime` prefix and adds a negative arm proving the removed `judge.unavailable` field is not a second writer shape. | `docs/spec/sage/sage-memory-gate.md` §2 | `crates/jack-cli/src/vitals.rs` |
| 2026-12-17 | **Stated limit: not compiled or run locally.** `cargo`/`rustc`/`rustfmt` are denied on this laptop (#412), so the unit test and the shared const are asserted by CI on the pushed sha, not measured here. | Declared gap. | `docs/spec/sage/sage-memory-gate.md` §2 | — |
