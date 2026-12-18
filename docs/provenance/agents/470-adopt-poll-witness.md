# Provenance — agents — #470 the adopt seam's poll witness

**Provenance class: `own design` (no reference source).** The finding is about the debug-log
surface of Jack's own foreground→background promotion seam
(`crates/jack-cli/src/subagents.rs::RuntimeDispatcher::adopt`, `crates/jack-cli/src/adopt_probe.rs`) —
this tree's own code and this tree's own log format, so there is no reference capture to cite. It
extends `470-adopted-helper-next-round.md`, `470-ctrl-k-aborts-adopted-helper.md`,
`470-cancel-before-abort.md` and `470-flip-entry-background-at-promotion.md`, all of which left the
same gap open: the adopt seam wrote exactly ONE `--debug` line (`subagent-bg-start … adopted`), so
the operator's 28-minute silence could be read two ways.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-18 | **An adopted helper's log stopped at `adopted`, so "never polled" and "polled and parked" read identically.** `RuntimeDispatcher::adopt` (`crates/jack-cli/src/subagents.rs`) logged `subagent-bg-start spawn_id=… adopted` and then handed the future to `self.0.spawn(…)`. From that row on, an adopted run that the runtime never polled at all produced byte-for-byte the same log as one that was polled and parked in an await that never fired — the two facts are what the issue's evidence could not tell apart. **Fix:** `crates/jack-cli/src/adopt_probe.rs` (new) wraps the spawned task future in `AdoptProbe`, which logs `subagent-bg-poll spawn_id=… outcome=pending\|ready` on the FIRST poll and `subagent-bg-drop spawn_id=… polled=yes\|no landed=yes\|no` on drop. The probe wraps the WHOLE spawned task (`crates/jack-cli/src/subagents.rs`), not the inner `job.run`, because only a witness outside the async block can observe a future that is dropped unpolled. The projection is an ordinary `Pin<Box<_>>`, so there is no `unsafe`. Neither line carries prompt text, a tool argument or a report content (#501), and both are keyed on the spawn id so one `grep <spawn_id>` answers the question. | `adopt_probe::tests::the_first_poll_of_an_adopted_task_is_logged_with_its_spawn_id`, `adopt_probe::tests::a_dropped_never_polled_task_is_logged_as_not_polled` and `adopt_probe::tests::a_landed_run_is_logged_as_polled_and_landed` (`crates/jack-cli/src/adopt_probe.rs`): pin the first poll as `outcome=pending` with a real `Context`, the unpolled drop as `polled=no landed=no`, and a run that finishes on its first poll as `outcome=ready` plus `polled=yes landed=yes`. Run on `jetson-agx-orin`, tree `~/Documents/jack-check/j470-src`, via `~/Documents/tmp/one-at-a-time`: `cargo +1.86.0 test -p jack-cli --features live-transport --bin jack -- adopt_probe::` → `test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 1100 filtered out; finished in 0.00s`. The `--features live-transport` flag is required: `mod adopt_probe` is gated with `mod subagents` (`crates/jack-cli/src/main.rs`). Neighbours in the same run: `deferred::` `20 passed; 0 failed` and `subagents::` `71 passed; 0 failed`. `cargo +1.86.0 fmt -- --check` `FMT_RC=0`; `cargo +1.86.0 clippy -p jack-cli --features tui -- -D warnings` `CLIPPY_CI_RC=0`. **Not established:** no RED run against `origin/main` is claimed — the module is new, so the assertion is that the three lines are emitted, not that a pre-existing test fails. | `docs/AGENTIC_HARNESS_SPEC.md` §11.3 (a sync run auto-promotes; the run continues detached) | — (in-tree gate; no reference fixture is owed) |

**Stated as a limit.** The witness is a log surface, not a fix: it does not make an adopted helper
keep running, and it does not explain the operator's 28-minute silence. What it does is make the
two candidate causes distinguishable from `--debug` alone — a `polled=no` drop on the spawn id is
proof the task never ran, while a `polled=yes landed=no` drop names a cancellation and a silent gap
after `outcome=pending` points at the await. No run was made against the operator's own
`~/.jack` debug log.

**Observed vs unobserved.** *Observed*: `FMT_RC=0`; `CLIPPY_CI_RC=0`; the three probe tests, plus
`deferred::` and `subagents::`, green on `jetson-agx-orin`; the in-tree blob and diff of the four
touched files. *Unobserved*: public CI on this branch (the account's GitHub Actions is
billing-blocked — every job fails in ~2s with no logs, so no job here has run the suite); the full
`jack-cli` suite; and an end-to-end reproduction of the operator's hang.

**Clean-room note.** No reference source was consulted: every claim is traced to this tree
(`crates/jack-cli/src/adopt_probe.rs`, `subagents.rs`, `deferred.rs`, `main.rs`) and the Jetson
run above.
