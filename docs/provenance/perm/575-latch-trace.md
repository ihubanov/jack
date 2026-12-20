# Provenance — perm / a refused named path left no trace of the recalled item, the path or the arm (#575)

**Jack's own design, not a reference observation.** The observation is the fleet's own #575 debug
log and the resumed-session report; the fix has no reference counterpart.

## The observation

Report on #575 (§3 open item 1), from the resumed-session refusal on 0.2.4603: a `#419` refusal
read `Refused (#419): this turn was prompted by untrusted input (recalled memory), which cannot
authorise touching ... (the untrusted input named this path)`, but nothing in `--debug` said WHICH
recalled item carried the path, WHICH spelling of the named path matched, or WHICH arm
(`raw`, `same_path`, `basename`, `glob`) caught it. The operator could not read the refusal back to
the memory row that caused it.

The trace, from the code:

1. `UntrustedText::collect` (`crates/jack-perm/src/peer_origin.rs`) built `NamedPath { raw,
   expanded, basename }` with no identity, so a named path could not name the recalled item it
   came from.
2. `named_matches` returned only `bool`, discarding which of its four arms matched.
3. `refuses` emitted no debug line on the refusal path.

## The fix

`NamedPath` gains `id: Option<String>`; `UntrustedText::from_recall_text_with_id(text, item_id)`
tags every named path with its `RecalledItem.id`, and `recall_text_of`
(`crates/jack-core/src/agent.rs`) calls it for each recalled item. `named_matches` returns
`Option<&'static str>` naming the matching arm (`raw`, `same_path`, `basename`, `glob`), and
`refuses` logs, through `jack_provider::debug::log`:

```
jack-perm: named-path match refused: item=<id> arm=<arm> raw=<redacted-raw> expanded=<redacted-expanded> token=[REDACTED]
```

`item=-` when the named path carries no id (the non-recall untrusted channels); `expanded=-` when
the token does not expand. Behaviour is unchanged: the same refusals fire, now with a trace.

**What is and is not redacted.** `token` is always the literal `[REDACTED]` — the token is never
logged at all. `raw` and `expanded` are the recalled paths, and recalled text can carry a
credential inside a path-shaped token (`https://user:PASSWORD@host/x`, a URL with
`?private_token=…`, or `/home/u/.jack/secrets/glpat-…`), so BOTH run through Jack's ONE log
redactor, `jack_core::redact::redact_for_log` (#575 security review, Finding 1, MEDIUM) — the same
helper the other `--debug` lines use, never a second copy of the rules. `jack-perm` cannot depend
on `jack-core` (`jack-core` depends on `jack-perm`), so the redactor is INJECTED as a function
pointer: `jack_perm::peer_origin::install_log_redactor`, called by `Agent::new`
(`crates/jack-core/src/agent.rs`). The path SHAPE stays readable, since the guard is useless
without it (the operator reads the refusal back to the memory row); only the credential inside it
is masked, in place. Fail-closed: if no redactor has been installed, `raw` and `expanded` are
emitted as `[REDACTED]` rather than unscrubbed. `item` and `arm` are ids, not credentials, and are
emitted as-is.

The `#[ignore]`d RED is anchored on the shape that was MEASURED to refuse: report §4's literal
spelling (`origin/eve/357-doctor-rpc:tools/bb84-init-mutation-proof.py` against a brief naming
`tools/bb84-init-mutation-proof.py`) is NOT refused on this tree — the operator's relative
in-workspace token is exempted. The form that DOES refuse is eve's L295 command
`cd tools && python3 bb84-init-mutation-proof.py`, where `&&` withdraws `relative_exemption_withdrawn`
and the basename arm matches the recalled path.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-20 | **A refused named path logs the recalled item id, the matched named path (raw and expanded) and the matching arm to `--debug` (#575, report §3 open item 1).** `NamedPath.id` is set by `UntrustedText::from_recall_text_with_id` (wired through `recall_text_of` in `crates/jack-core/src/agent.rs`); `named_matches` returns `Option<&'static str>` naming the arm; `refuses` logs `jack-perm: named-path match refused: item=… arm=… raw=… expanded=… token=…`. Observation-only instrumentation: no refusal changes | **Measured on the Jetson (`jetson-agx-orin`), worktree `by-jack/575-latch-trace` in the `jack-spec` lane (rebased on `origin/main` `8bc06c922`).** `cargo test -p jack-perm --lib peer_origin::` = `test result: ok. 55 passed; 0 failed; 1 ignored; 0 measured; 167 filtered out` (rc 0); the new test alone `peer_origin::tests::a_refused_named_path_logs_the_item_id_the_path_and_the_arm` = `ok. 1 passed; 0 failed` (rc 0); whole crate `cargo test -p jack-perm --lib` = `test result: ok. 222 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out` (rc 0); the `#[ignore]`d RED `peer_origin::tests::a_cd_prefixed_operator_command_is_not_refused_by_a_recalled_refspec_spelling` under `--ignored` = `FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 221 filtered out` (rc 101), panicking with `Some("Refused (#419): this turn was prompted by untrusted input (recalled memory), which cannot authorise touching `bb84-init-mutation-proof.py` (the untrusted input named this path). Ask the operator to confirm.")`; `cargo fmt --check -p jack-perm` rc 0 and `-p jack-core` rc 0. A temporary probe printed the eight candidate #575 shapes: the report §4 literal pair `refused=None`, the `cd tools && …` form `refused=Some(...)` — the RED is therefore anchored on the `cd` form | `docs/spec/perm/untrusted-origin.md` | `a_refused_named_path_logs_the_item_id_the_path_and_the_arm`, `a_cd_prefixed_operator_command_is_not_refused_by_a_recalled_refspec_spelling` in `crates/jack-perm/src/peer_origin.rs` |
| 2026-12-20 | **The refused-named-path `--debug` line does not write a recalled path-shaped token unscrubbed (#575 security review, PR #639 Finding 1, MEDIUM).** `raw` and `expanded` run through Jack's ONE log redactor, `jack_core::redact::redact_for_log`, injected as a function pointer via `jack_perm::peer_origin::install_log_redactor` (called by `Agent::new`); the `token` field is the constant literal `[REDACTED]` rather than the interpolated tool operand. Fail-closed: with no redactor installed the path fields are emitted as `[REDACTED]`. The path SHAPE stays readable, the credential inside it masked in place. Observation-only instrumentation: no refusal changes | **Measured on the Jetson (`jetson-agx-orin`), worktree `by-jack/575-latch-trace` in the `jack-spec` lane, from the logs the #639 verification left in `/tmp` on that host.** `/tmp/g575s.log` — `cargo test -p jack-perm --lib peer_origin::` = `test result: ok. 55 passed; 0 failed; 1 ignored; 0 measured; 167 filtered out; finished in 0.02s`, with `peer_origin::tests::a_refused_path_carrying_a_credential_emits_the_trace_with_the_credential_masked ... ok` among the 55; `/tmp/n575s.log` — that test alone = `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 222 filtered out; finished in 0.00s`; `/tmp/o575s.log` — the pre-existing `peer_origin::tests::a_refused_named_path_logs_the_item_id_the_path_and_the_arm` alone = `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 222 filtered out; finished in 0.00s`; `/tmp/d575s.log` — whole crate `cargo test -p jack-perm --lib` = `test result: ok. 222 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.14s`, with both `a_refused_named_path_logs_the_item_id_the_path_and_the_arm ... ok` and `a_refused_path_carrying_a_credential_emits_the_trace_with_the_credential_masked ... ok` present in its peer_origin block; `/tmp/c575s.log` — the new jack-core harness `cargo test -p jack-core --test refusal_trace_redacts_575` = `test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s`, the two tests being `the_recalled_token_is_actually_collected_as_a_named_path ... ok` and `a_refused_recalled_path_carrying_a_token_emits_the_trace_with_the_token_masked ... ok`. `/tmp/w575s.log` is the `--no-run` warm-up and carries no `test result:` line, as expected | `docs/spec/perm/untrusted-origin.md` | `a_refused_path_carrying_a_credential_emits_the_trace_with_the_credential_masked` in `crates/jack-perm/src/peer_origin.rs` (the seam assertion, with a fixture redactor installed by `trace_test_rig()`), and `a_refused_recalled_path_carrying_a_token_emits_the_trace_with_the_token_masked` plus its positive control `the_recalled_token_is_actually_collected_as_a_named_path` in `crates/jack-core/tests/refusal_trace_redacts_575.rs` (the real `redact_for_log` rules end-to-end) |
