# Provenance — core — #607 the `narration::decide` half of `stated_but_not_done` is pinned

**The observation.** The #590 fix made a headless axis (C) block that rests on a narrating reply
count as evidence (`cites_check: true`), so the #680 lever-2(1) evidence-free waiver cannot
withdraw it; #605 gated that on `dispatch.headless`. The condition at `agent.rs:16890` is:

```rust
let stated_but_not_done = verdict.axis == crate::verify::AXIS_STATED
    && self.config.dispatch.headless
    && crate::narration::decide(&final_message) == crate::narration::Decision::Continue;
```

Only the POSITIVE direction had a row: both the #590 and #605 rows scripted a reply that announces
future work, so `decide` answered `Continue` and the third clause was satisfied. Replacing the whole
condition with `verdict.axis == crate::verify::AXIS_STATED && self.config.dispatch.headless` (the
`decide` clause dropped) left the entire `stop_gate` suite green — a headless axis (C) block was
treated as evidence whether or not the reply announced anything at all. The #590 row also passed by
accident: its reply carried the phrase `i need to` (`narration.rs:70`).

**The change.** Three negative-direction rows added to `crates/jack-core/tests/stop_gate.rs`, each
headless and axis (C) with `refusal_evidence: true`, so the `dispatch.headless` clause is true and
only the `decide` half can withdraw the block as `noop`. Each reply is one `decide` answers `End` on
for a different reason: non-English text, a task-level completion statement (`states_completion`
vetoes first at `narration.rs:245`), and a plain report with no look-ahead. The rows pin the
BEHAVIOUR (a confident axis (C) vote whose reply does not announce work is waived `noop`; one whose
reply does announce it stands), not the English phrase list — #604 replaces that detector with an
intent-based judgement. The #590 and #605 fixtures were moved from `Continuing: I need to update that
function` to `I'll update that function and then run the gate`, an explicit first-person
announcement rather than an accidental substring match.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-19 | The `decide` half of `stated_but_not_done` is pinned: a headless axis (C) block with `refusal_evidence: true` whose reply announces no future work (non-English, a completion statement, or a plain report) is withdrawn `noop` and ends unverified after one turn; one whose reply announces future work still stands | GREEN on `jetson-agx-orin` via `one-at-a-time` (`~/Documents/jack-607-logs/607-queue.log`): `cargo test -p jack-core --test stop_gate` → `test result: ok. 26 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out`, `TEST_RC=0`; `cargo clippy -p jack-core --all-targets -- -D warnings` → `CLIPPY_RC=0`; `rustfmt --edition 2021 --check crates/jack-core/tests/stop_gate.rs` → `FMT_RC=0`. RED (the same tree with the `decide` clause dropped at `agent.rs:16890`, `agent.rs` md5 `b8c26d69e38103a18c830980041ce269` → `f3f40c821daef654252dc6aaff1540c6`, restored after the run): `cargo test -p jack-core --test stop_gate` → `test result: FAILED. 23 passed; 3 failed`, `RED_RC=101`; the three new rows panicked at `crates/jack-core/tests/stop_gate.rs:2251` — `assertion left == right failed: a headless (C) block whose reply announces NO future work is not evidence: the evidence-free waiver withdraws it`, `left: [("C", "block"), ("C", "confirmed"), ("-", "skipped")]`, `right: [("C", "block"), ("C", "noop")]`. Re-run on the exact committed tree (`stop_gate.rs` md5 `dd8d2c5b4e6981c58a2c24b10519a6e1`): `test result: ok. 26 passed; 0 failed`, `FINAL_TEST_RC=0`, `FINAL_CLIPPY_RC=0`, `FINAL_FMT_RC=0` | `docs/spec/core/task-acceptance-surface.md:501` (§A.4) | `crates/jack-core/tests/stop_gate.rs` |
