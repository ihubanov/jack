# Provenance — agents — #470 the cancellation test raced its own barrier

**Provenance class: `own design` (no reference source).** This records why
`subagents::tests::cancel_reaches_the_token_before_the_abort_so_the_run_reports` failed on public
CI at `subagents.rs:4820` while passing on the Jetson. Extends `470-cancel-before-abort.md`; there
is no reference capture to cite.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-17 | **The flake was the test's `8 × yield_now()` barrier, not the 1500 ms grace and not a missing token.** Read from the code: the token the test registers is `Arc`-shared end to end — `TaskRegistry::register` inserts `CancelToken::new()` whose state is `Arc<CancelState>` (`crates/jack-core/src/tasks.rs:939`, `:724`), `TaskRegistry::cancellation` hands back a clone of that same `Arc` (`:1250`), `Agent::with_cancel` stores it (`crates/jack-core/src/agent.rs:5063`), `run_with`/`run_with_tree` thread it in, and `run_tool_cancellable` enters the ambient #480 scope around `ToolRunner::run` (`agent.rs:11261`). The stopper cancels that same token. So the token DOES reach the tool. What could not be reached is the tool *call*: the agent loop checks `token_is_cancelled(cancel)` BEFORE it dispatches a call (`agent.rs:8544`) and answers a cancelled call with a synthesized refusal, skipping the runner entirely. The test yielded a fixed 8 times to "let the adopted task reach its blocking first poll" — a count of yields is not a barrier, so on a slower runner `tasks.cancel(id)` landed first and the runner was never entered, `observed` could never be set, while `tasks.running()`, the `NotificationChannel` report and the single tree row all still settled exactly as the later asserts expect. **Fix:** the runner now sets an `entered` flag at the top of `run`, the test waits on a bounded deadline for that flag before cancelling (with an assert that the tool really started), and the settle wait also polls `observed` rather than reading it once the task has exited. No sleep was raised. | Read on the tree and reproduced on `jetson-agx-orin` (compile + run only there — `mod subagents` is `#[cfg(feature = "live-transport")]`, `crates/jack-cli/src/main.rs:233`): the test run 20× in a loop, one exact name, to prove the barrier holds under repetition and not only in a single green. | `docs/AGENTIC_HARNESS_SPEC.md` §11.3 (a sync run auto-promotes; the run continues detached) | — (in-tree gate; no reference fixture is owed) |

**Stated as a limit.** The barrier removes the cancel-vs-entry race; it cannot make a tool that
ignores the token observe it. Every assert still stands on its own where that matters: an abort
that skipped the tool fails on `entered`, an abort that raced the signal fails on `observed`, a
synthesized refusal that dropped the report fails on `channel`, and a deeper cancel fails on the
row count. The 1500 ms `ADOPT_ABORT_GRACE` is unchanged and still the bound for a tool that
neither polls nor returns.
