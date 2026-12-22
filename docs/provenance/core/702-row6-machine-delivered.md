# Provenance — core — machine delivery read from the ask's opening bytes (#702 row 6)

Security's review on #702 found that `dispatch::is_machine_delivered` recognised a machine turn
only by a **prefix** over the ask's first text block (`text.trim_start()` against
`<peer-message`, `<cross-session-message`, `<task-notification`, `<teammate-message`,
`<agent-report`, `<background-report`), and `turn_request_text` OR-ed that with `is_meta`. Untrusted
text therefore decided its own provenance in both directions: an operator turn opening by quoting
one of those envelopes was read as machine-delivered (no auto-dispatch arming on one arm, an early
return on the `#431` route arm), and a folded background report — which opens with
`[background subagent …]`, none of the markers — was read as the operator's ask. The defect is in
Jack's own provenance predicate; no reference behaviour is claimed.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-22 | **R6 (LOW, trust boundary): machine delivery is typed state the PRODUCER set, never a prefix on the ask's text.** `is_machine_delivered(message, ask_block)` now returns `message.is_meta \|\| agent::is_harness_report_block(message, ask_block)` — the `#702` row 3 boundary, whose claim is **positional** (a block directly followed by a `TranscriptEvent::Reported` record is the harness's), so an operator ask beside a folded report in the same message stays the operator's. `turn_request_text` records the ask block's index instead of matching text. The positive control (`is_meta` true → machine; ordinary prose → operator) is unchanged in behaviour. RED on `dad84e8de`+tests (prefix still in place): `cargo test -p jack-core --lib machine_delivered_tests` → 2 failed / 1 passed, `RED_RC=101` — `an_operator_turn_that_quotes_a_peer_envelope_is_the_operators` panicked at `agent.rs:21752` and `a_folded_report_on_a_tool_result_turn_is_machine_delivered` at `agent.rs:21785`, each for the intended reason. Those two numbers are **pre-fix** tree lines, not live ones: at `origin/main` (`ac281e5d8`) the same two asserts sit at `agent.rs:21947` and `agent.rs:21982`, under the test fns at `agent.rs:21936` and `agent.rs:21958`. GREEN with the fix: same command → `test result: ok. 4 passed; 0 failed` (`GREEN_AGENT_RC=0`); the dispatch unit test `cargo test -p jack-core --lib machine_delivery_is_typed_not_read_from_the_text` → `1 passed; 0 failed` (`GREEN_DISPATCH_RC=0`); the whole `dispatch::tests::` suite → `29 passed; 0 failed` (`GREEN_DISPATCH_SUITE_RC=0`); `cargo fmt --all -- --check` → `FMT_RC=0`. | `crates/jack-core/src/dispatch.rs` (`is_machine_delivered`), `crates/jack-core/src/agent.rs` (`turn_request_text`, `is_harness_report_block` now `pub(crate)`); tests `dispatch::tests::machine_delivery_is_typed_not_read_from_the_text` and `agent::machine_delivered_tests::*`. | `docs/AGENTIC_HARNESS_SPEC.md` §11.5 (auto-dispatch, :419) | `crates/jack-core/src/dispatch.rs` |
