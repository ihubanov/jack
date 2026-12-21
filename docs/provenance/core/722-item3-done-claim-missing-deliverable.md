# Provenance — core / a "done" claim on a deliverable that does not exist (#722 item 3)

Observation-backed provenance for the #722 item-3 fix. The observation is issue #722 (as hit in the
3T sandbox) and the two fixtures written for it in this change. **No reference source was read.**

The defect, in two shapes the issue names:

- **(a)** the final reply names a path (`saved the spreadsheet to /tmp/x.csv`) and nothing exists at
  that path. `TaskDeliverables` is built from the **opening prompt only**
  (`with_deliverable_check`), so a path that first appears in the closing reply was never a
  deliverable and the stop gate answered `ok`.
- **(b)** a write tool errors (`Read-only file system`) and the same turn still claims success. Check
  (1) of `execution_evidence` read only the **last** call, so a trailing successful read hid the
  failed write and the claim went out unrefused.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-21 | **Both shapes were RED on `origin/main` at the fix base.** (b) panicked at `crates/jack-core/src/verify.rs:8382` with `a failed state-changing call is not excused by a trailing read`; (a) ended the run `outcome=EndTurn verified=true turns=1 ok_verdicts=1 e_blocks=0 file_exists=false` — the gate's only verdict was `axis: "-", verdict: "ok", reason: "no confident failure"`. Run on jetson-agx-orin (jack-core `--lib` filter + `--test deliverable_check_509`) at the RED commit | the two panics and the `WITNESS #722-3a` line from that run; the RED commit `42fc00b58` | `docs/spec/core/task-acceptance-surface.md` | `a_failed_write_is_not_excused_by_a_trailing_read`, `a_path_named_only_in_the_final_reply_is_not_left_unchecked` |
| 2026-12-21 | **Fix (b): a failed write is not excused by a later call that changed nothing.** `terminal_error` (`crates/jack-core/src/verify.rs:5270`) now checks the last call first (unchanged), and then scans back for the last call with `wrote` set and refuses when *that* one failed. A later state-changing call that SUCCEEDED leaves the last such call successful, so a repaired run is still accepted (`an_earlier_failure_that_was_then_resolved_does_not_refuse` keeps passing) | the `terminal_error` body at `crates/jack-core/src/verify.rs:5270` and its two arms; the `wrote` flag stamped once at the call-record site (`crates/jack-core/src/agent.rs:9169`) | `docs/spec/core/task-acceptance-surface.md` | `a_failed_write_is_not_excused_by_a_trailing_read` |
| 2026-12-21 | **The refusal wording no longer claims the error was the last result.** `EvidenceRefusal::TerminalError::reason` said "the last tool result in this run was an ERROR (from `{tool}`)" — untrue once a failed write is followed by a successful read. It now says "a tool result in this run was an ERROR (from `{tool}`) and nothing later repaired it". No test asserted the old wording; `jack-core` grep for the old phrase returned only comments | `crates/jack-core/src/verify.rs:5023` | `docs/spec/core/task-acceptance-surface.md` | — (the constant's own text is the observation) |
| 2026-12-21 | **Fix (a): the reply's named files are checked too.** New `TaskDeliverables::unmet_with_reply(root, reply)` (`crates/jack-core/src/deliverable_check.rs`, next to `unmet` at `:314`) extracts `Deliverable::File` items from the final reply text with the SAME extractor the prompt uses (`from_text`), merges them with the prompt's items, and skips any whose resolved path the prompt already named — so a reply saying `out.txt` for a prompt that said `/work/out.txt` is one item, not two. Only `File` items are taken from the reply: its cleanliness/numeric prose is not a promise about the disk the way a named path is | the new method body in `crates/jack-core/src/deliverable_check.rs`; `from_text` at `:240`; `resolve` at `:436` | `docs/spec/core/task-acceptance-surface.md` | `a_path_named_only_in_the_final_reply_is_not_left_unchecked` |
| 2026-12-21 | **Both call sites pass the reply, so the two arms cannot disagree.** `deliverable_check_reentry` (`crates/jack-core/src/agent.rs:13444`) and the stop gate's axis (E) arm (`crates/jack-core/src/agent.rs:16887`) both call `unmet_with_reply` with `self.last_assistant_text(messages)`. The re-entry bound and the axis-(E) `prevented` end read the same disk fact | the two call sites at `crates/jack-core/src/agent.rs:13444` and `:16887` | `docs/spec/core/task-acceptance-surface.md` | `an_unmet_deliverable_after_the_one_reentry_does_not_end_on_stop_gate_ok` (unchanged, still GREEN) |
| 2026-12-21 | **The pre-existing #509 rows were not broken by the reply-aware check.** All 2 earlier rows of `crates/jack-core/tests/deliverable_check_509.rs` still pass — the met-deliverable row still ends `EndTurn verified=true`, the unmet row still ends `BudgetExhausted` with 8 axis-(E) blocks | that file's own run in the same jetson invocation | `docs/spec/core/task-acceptance-surface.md` | `a_met_deliverable_still_ends_on_stop_gate_ok`, `an_unmet_deliverable_after_the_one_reentry_does_not_end_on_stop_gate_ok` |

## What is NOT established here

- **No sandbox re-run.** The 3T sandbox incident is the issue's report; the fix is verified by the
  two fixtures above on the Jetson only.
- **(a) is limited to paths with an extension the extractor accepts.** A reply naming a bare
  directory or a path with an unknown extension draws no item — the reply is prose, and widening the
  extractor for it would make ordinary mentions deliverables. The `File`-only rule is deliberate.
- **(b)'s scan is over the whole run's call log, not per turn.** A failed write earlier in the run
  that a later successful write superseded is accepted (the last `wrote` call is the successful one);
  a failed write that nothing repaired refuses even if many non-writing calls followed.
