# Provenance — core — the stop gate's axis (D) declared-unmet block is withdrawn as noop (#606)

Observed 2026-12-19, on `origin/main` `60665606a` (session `4aaa007d`), from security's 05:43Z
review of PR #593. PR #593 gave the axis (C) "stated-but-not-done" block `cites_check: true`
(`crates/jack-core/src/agent.rs:16885-16886`, installed at `:16909`) so the #680 lever-2(1)
evidence-free waiver no longer withdraws it as `noop`. Axis (D) "declared unmet" sits in the same
hole and was not touched.

Cause: `cites_check` for every judge-verdict block was one expression, `stated_but_not_done`,
which is true only for axis `AXIS_STATED` (`"C"`). For an axis (D) verdict it is `false`, and
`refusal_evidence` is ON by default (`crates/jack-core/src/verify.rs:406` `install_default()` — the
install shape). So the waiver at `agent.rs:16931` (`if settings.refusal_evidence && !cites_check`)
emitted `noop`, set `code_unjudged`, and returned `None`. The caller's (D) continuation arm at
`agent.rs:10233` (`if decision.axis == AXIS_DECLARED_UNMET`) could never be reached in a shipped
install: the #132 defect it exists for was still live. Axis (D) is asked at `verify.rs:6183`,
gated on `allow_d` (`agent.rs:16806` `declared_unmet_armed`: `settings.declared_unmet` +
`dispatch.headless` + `budget_remains`), so the gate spent the judge round and then discarded the
block.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-19 | `crates/jack-core/src/narration.rs:344` adds `pub fn declares_unmet(text: &str) -> bool` + `const UNMET_PHRASES` — a deterministic, judge-free detector over the turn's own final text, in the house style of `promised_resume`/`decide`: `states_completion` vetoes, otherwise any unmet phrase matches. `crates/jack-core/src/agent.rs:16897-16898` computes `let declared_unmet_stated = verdict.axis == crate::verify::AXIS_DECLARED_UNMET && crate::narration::declares_unmet(&final_message);` and `agent.rs:16929` passes `cites_check: stated_but_not_done \|\| declared_unmet_stated`. Axes (A)/(B) keep `cites_check: false` by design (#680 lever-2(1)); (C) is byte-identical | NOT RUN LOCALLY (no-local-builds). Verified read-only against `origin/main` `60665606a`: every cited file:line confirmed with `git show`, and `git diff 60665606a 73b267d95` reviewed to be exactly the three files (`agent.rs` +22/−2, `narration.rs` +80, `stop_gate.rs` +100). RED→GREEN is argued from the code path (`cites_check: false` → waiver emits `noop` and returns `None` at `agent.rs:16931`, ending the run after turn 1), not from a test run — the test itself is in CI | `docs/spec/core/task-acceptance-surface.md`, `docs/AGENTIC_HARNESS_SPEC.md:314` | `crates/jack-core/tests/stop_gate.rs:2113` `a_declared_unmet_block_is_not_waived_when_refusal_evidence_is_on` |
| 2026-12-19 | The regression row scripts a headless agent with budget (`cfg.dispatch.headless = true`, `cfg.run_budget = Some(Duration::from_secs(1800))`), `refusal_evidence: true` + `declared_unmet: true`, a turn-1 judge voting `(A,0.95)(B,0.95)(C,0.95)(D,0.02)` with confirm `0.95`, and a reply that states a requirement is still unmet without announcing future work (`"line 43 still says \`Admitted.\`…"`). It asserts `observed == [("D","block"),("D","confirmed"),("-","ok")]`, no `noop` entry, `turns == 2`, `requests == 2`, `EndTurn` — and fails before the fix (turn 1 would emit `("D","block"),("D","noop")` and end after one turn) | NOT RUN LOCALLY (no-local-builds); the test body and its assertions were read in the committed diff. The `declares_unmet` unit row (`narration.rs:890`, admission true / completion veto false / empty false) is likewise unrun here | `docs/spec/core/task-acceptance-surface.md` | `crates/jack-core/tests/stop_gate.rs:2080`, `crates/jack-core/src/narration.rs:890` |
