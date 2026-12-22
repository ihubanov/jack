# Provenance — core — `floor_refused` is a typed flag, not a result-text prefix (#702 row 7)

Security's review on #702 found that the loop decided "the permission floor already refused this
call" by testing the tool RESULT TEXT:

```rust
let refused_here = out.content.starts_with(jack_perm::BUILTIN_REDIRECT_DENIAL_PREFIX);
```

and passing that bool to `poll_nudge.observe`. `BUILTIN_REDIRECT_DENIAL_PREFIX`
(`"builtin-redirect-guard"`) is a string a `Bash` command or a fetched page can PRINT, so
attacker-controlled output could claim a refusal the floor never wrote. This is the same
taint-bypass shape #375 removed for `harness_authored` two lines below that site. The fix carries
the answer as a typed producer-set field (`ToolOutput::floor_refused`) and never re-derives it from
the text. No reference behaviour is claimed.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-21 | **R7 (LOW): "the floor refused this call" is a producer's typed flag, not a prefix test on the result text.** `ToolOutput` gains `floor_refused: bool` (default `false`), set at the ONE producer that turns the floor's `Deny` into a `ToolOutput` — `jack_cli::turn::tool_output`'s `Outcome::Denied { reason }` arm, where the permission layer's own sentence is still in hand — and read at the loop as a field (`let floor_refused = out.floor_refused;`), never as `out.content`. `poll_nudge.observe(&name, &input, floor_refused)` now receives the typed verdict. The soft-note arms (`agent.rs` note-once fallback and the `NapAction::Convert` note arm) are both gated on `!floor_refused`, so a real floor refusal is not told twice and a forged prefix cannot silence the note. `redirect_tools_for_reason` in `crates/jack-perm/src/builtin_redirect.rs` still reads the reason text — it is not on this row's read path and is left unchanged (stated, not silently fixed). | `crates/jack-core/src/agent.rs` (`ToolOutput::floor_refused`, read site, note arms), `crates/jack-cli/src/turn.rs` (`tool_output`'s `Denied` arm sets it), and the ~30 `ToolOutput` literals that now name `floor_refused: false`. Tests: `agent::tests::a_result_that_only_opens_with_the_redirect_prefix_is_not_a_floor_refusal` (a `PrefixEchoRunner` whose result OPENS WITH the prefix but which the floor did not refuse must still earn the poll-nudge note) and `agent::tests::a_producer_flagged_floor_refusal_still_silences_the_note` (positive control: `RefusingRunner` with `floor_refused: true` is not told twice). RED on the pre-fix TEXT check (read site reverted to `out.content.starts_with(BUILTIN_REDIRECT_DENIAL_PREFIX)`): `1 failed, 1 passed`, exit 101, the failure naming the echoed prefix. GREEN: `test result: ok. 6 passed; 0 failed` (the 2 new tests + `wait_convert_*`), exit 0; `poll_nudge::tests` `31 passed; 0 failed`; `cargo fmt --all -- --check` exit 0; `cargo check -p jack-cli` exit 0. | `docs/spec/perm/permission-model.md` | `crates/jack-core/src/agent.rs` |

## What was NOT done on this row

- `crates/jack-perm/src/builtin_redirect.rs:567` `redirect_tools_for_reason` still classifies by
  `reason.starts_with(BUILTIN_REDIRECT_DENIAL_PREFIX)`. It runs at the `turn.rs` producer on the
  `Outcome::Denied { reason }` the permission layer itself produced, not on a model-facing result
  text, and it is outside this row's read path. Left as-is and recorded here rather than folded in.
- The `RefusingRunner` test fixture at `crates/jack-core/src/agent.rs` was given the typed
  `floor_refused: true` so the positive control exercises the flag; its content still opens with
  the prefix, which is what makes the old text check indistinguishable from the new flag.
