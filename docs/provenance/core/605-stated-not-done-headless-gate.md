# Provenance — core — #605 `stop_verify` calls `narration::decide` without the headless gate the spec requires

**The observation.** The #596 construction (`docs/spec/core/task-acceptance-surface.md:501`) is
stated outright: `narration::decide` is consulted ONLY on a headless run (`dispatch.headless`),
because an interactive run has a reader who can say "you did not finish". The #590 fix for
"a stated-but-not-done block is evidence" read the reply with the same detector but omitted the
`dispatch.headless` clause:

```rust
let stated_but_not_done = verdict.axis == crate::verify::AXIS_STATED
    && crate::narration::decide(&final_message) == crate::narration::Decision::Continue;
```

so an INTERACTIVE session whose axis (C) block rested on a narrating sentence got
`cites_check: true`, the block stood, and the model was bought a correction turn — interactive
behaviour the spec says must not move.

**The change.** One clause: `&& self.config.dispatch.headless`. An interactive (C) block keeps
`cites_check: false` exactly like (A) and (B), so the evidence-free waiver withdraws it as `noop`
and the run ends unverified (never a silent pass — the waived reason carries
`EVIDENCE_WAIVED_MARKER`). A headless (C) block on a narrating turn still refuses, exactly as
#590 made it.

**The stale pointers in the same spec section.** The A.4 section's line references were checked
against this tree and corrected: `agent.rs:7103→9935`, `agent.rs:4554→11040`,
`verify.rs:2541→6271`, `agent.rs:4449→9995`, `turn.rs:2421→4459`, `agent.rs:1597→2748`,
`verify.rs:1658,1696→4424,4386`.

**Test note.** On the headless path the `#596` narration arm (`agent.rs:9995`) answers a narrating
tool-free turn before `stop_verify` runs while `narration_continues < MAX_CONTINUATIONS` (= 2), so
the #590 fixture (which is now on `headless_agent`) spends that budget first: three narrating
turns, and only the third reaches the gate (`result.turns == 4`).

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-19 | `stated_but_not_done` is gated on `self.config.dispatch.headless`: an interactive (C) block on a narrating reply keeps `cites_check: false`, is withdrawn `noop` by the `refusal_evidence` waiver and ends unverified (`EVIDENCE_WAIVED_MARKER`); a headless one still refuses and buys the correction turn | GREEN on `jetson-agx-orin` via `one-at-a-time` (`~/Documents/tmp/605-queue.log`): `cargo test -p jack-core --test stop_gate` → `23 passed; 0 failed; 0 ignored` (including `an_interactive_stated_but_not_done_block_is_waived_when_refusal_evidence_is_on` and `a_stated_but_not_done_block_is_not_waived_when_refusal_evidence_is_on`), `GREEN_RC=0`; `cargo clippy -p jack-core --all-targets -- -D warnings` → `CLIPPY_RC=0`; `rustfmt --edition 2021 --check crates/jack-core/src/agent.rs crates/jack-core/tests/stop_gate.rs` → `FMT_RC=0`. RED (the same tree with `&& self.config.dispatch.headless` removed at `agent.rs:16890`): `cargo test -p jack-core --test stop_gate an_interactive_stated_but_not_done` → `0 passed; 1 failed`, `RED_RC=101`, panicked at `crates/jack-core/tests/stop_gate.rs:2170` — `assertion left == right failed: an interactive (C) block is not evidence: the waiver withdraws it`, `left: [("C", "block"), ("C", "confirmed"), ("-", "skipped")]`, `right: [("C", "block"), ("C", "noop")]`; the tree was restored after the run (`agent.rs` md5 `b8c26d69e38103a18c830980041ce269`) | `docs/spec/core/task-acceptance-surface.md:501` (§A.4) | `crates/jack-core/tests/stop_gate.rs` |
