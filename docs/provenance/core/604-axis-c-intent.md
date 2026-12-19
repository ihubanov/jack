# Provenance — core — #604 axis (C)'s `cites_check` rested on an English keyword list

**The observation.** `docs/AGENTIC_HARNESS_SPEC.md:314` states the axis-(C) question outright:

> (C) Stated-but-not-done (memory tier) — does the final message announce an imminent action the
> agent was about to take *itself* while the turn ends with no corresponding tool call (judged by
> intent, in any language — not by keywords)?

`stop_verify`'s reply half was built the other way: `cites_check` stood on `narration::decide`, a
hardcoded English substring list (`FUTURE_WORK_PHRASES`, 20 strings; `COMPLETION_PHRASES`, 11
strings, vetoing first) matched against the LAST sentence only. So a non-English reply, a rephrased
English announcement, an announcement outside the last sentence, or any reply carrying a completion
word anywhere all read as `Decision::End` → `cites_check: false` → the confirmed axis-(C) block was
withdrawn as `noop` by the default-ON `refusal_evidence` waiver, and the turn ended having announced
work it never did. That is the fail-open #593 set out to close.

**The change.** The keyword list becomes a FAST PATH, not the verdict.

- `crates/jack-core/src/verify.rs`: `INTENT_TIMEOUT_MS` (5 000 ms), `intent_check()` (the spec's
  question as a `YesNoCheck`, `no_if` copied from the spec's own list) and
  `announces_unmade_action(transport, final_message)` — synchronous, mirrors `confirm_block`, asks
  the SAME `Arc<dyn JudgeTransport>` the axes and the confirm pass just used, at `Effort::Low`, and
  logs through `exit_stage::log_judge("stop-intent", …)` on #661's terms.
- `crates/jack-core/src/agent.rs`: `stated_but_not_done` keeps the `narration::decide` fast path and,
  when that misses, asks `verify::announces_unmade_action` on its own OS thread (`std::thread::scope`,
  as `evaluate`/`confirm_block` already do) — only when the axis is (C) and the run is headless.

**Fail direction.** Every way the call can go wrong lands on `false` — no answer (unreachable,
timeout, non-2xx), a malformed answer, or a probability below `crate::dispatch::JUDGE_BAR`. `false`
is the OLD conservative `cites_check`, so an absent or broken judge degrades to the pre-#604
behaviour and never invents a citation; a fabricated `cites_check` would turn an evidence-free judge
opinion into a refusal the model cannot act on.

**Cost.** Zero on the common path: the call is made only when the axis is (C), the run is headless,
the confirm pass upheld the block, and the English fast path missed — one short `Effort::Low` call
at the end of a turn, capped at `INTENT_TIMEOUT_MS`.

**Callers left intact (out of scope).** `narration::decide` still drives the #596 headless arm
(`agent.rs:9998`); `narration::announces_future_work` / `states_completion` still drive
`is_conversational_reply` (`narration.rs:215`) and `decide_interactive`; the interactive
forward-intent arm (`agent.rs:10061`) is untouched. No list was removed.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-19 | axis (C)'s `cites_check` is judged by intent in any language: the English keyword list is only a fast path, and a miss asks the verify judge `verify::announces_unmade_action`. A Spanish announcement ("Ahora voy a editar la función y ejecutar las pruebas.") that `narration::decide` cannot match keeps the confirmed (C) block standing (no `noop` waiver) and buys the correction turn; a silent or below-bar intent answer falls back to the old conservative `cites_check: false` and the block is waived `noop` | GREEN on `jetson-agx-orin` via `one-at-a-time` (log `~/Documents/tmp/604-green.log`): `cargo test -p jack-core --test stop_gate` → `test result: ok. 25 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 4.83s`, `TEST_RC=0` (including `a_non_english_announcement_still_cites_a_check_through_the_intent_judge` and `a_doubtful_intent_answer_keeps_axis_c_evidence_free`, witness `WITNESS #604 lang=es intent=0.95 axis=C block=confirmed noop=false turns=3`); `cargo clippy -p jack-core --all-targets -- -D warnings` → `CLIPPY_RC=0`; `rustfmt --edition 2021 --check crates/jack-core/src/agent.rs crates/jack-core/src/verify.rs crates/jack-core/tests/stop_gate.rs` → `FMT_RC=0` (a first pass was `FMT_RC=1` with two `Diff in …stop_gate.rs` hunks, applied by hand and re-checked). RED (the same tree with the intent clause removed at `agent.rs:16905-16907`, i.e. the pre-#604 keyword-only `cites_check`; log `~/Documents/tmp/604-red.log`): `cargo test -p jack-core --test stop_gate` → `test result: FAILED. 24 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 4.83s`, `RED_TEST_RC=101`, panicked at `crates/jack-core/tests/stop_gate.rs:2320:5` — `assertion left == right failed: the announced Spanish step is evidence: the (C) block stands and buys the correction turn`, `left: [("C", "block"), ("C", "noop")]`, `right: [("C", "block"), ("C", "confirmed"), ("-", "ok")]`. The tree was restored after the RED run and the restored tree is the GREEN one above | `docs/AGENTIC_HARNESS_SPEC.md:314` | `crates/jack-core/tests/stop_gate.rs` |
