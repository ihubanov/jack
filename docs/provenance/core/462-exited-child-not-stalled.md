# Provenance — core — #462 an exited teammate is closed at its true exit

**Provenance class: `own design` (no reference source).** The claim is about Jack's own task
registry and its own stall predicate — the harness's live-teammate model, not a reference
behaviour. Every cite below is written `path:line @ 46ce663b` — the fix commit on this MR's
branch, based on `main` at `b5758fcc`.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-04 | **A child whose executor ends without recording an outcome is closed at that true exit, so its silence is never read as a wedge.** `TaskExitGuard` (`crates/jack-core/src/tasks.rs:769`) is armed on the thread or task that actually runs the child and dropped when that executor ends; its `Drop` (`crates/jack-core/src/tasks.rs:786`) writes the terminal status through `finish_if_live` (`crates/jack-core/src/tasks.rs:867`), which never overwrites an outcome `finish` already recorded and wakes the drivers only on a real transition. A fired cancellation token closes `Cancelled` (the child was stopped); any other abrupt exit — a panic, an abort, a dropped future — closes `Failed` (it never reported). The stall predicate is unchanged: it still skips every non-`Running` entry (`crates/jack-core/src/tasks.rs:1001`), so the fix is the true-exit transition, not a second liveness source beside it. Wired into the background dispatcher's task (`crates/jack-cli/src/subagents.rs:108`) and the foreground spawn's await (`crates/jack-core/src/agents.rs:1663`). Field symptom: the reported notice named a worker that "had already finished and self-reported; it had exited", yet its entry stayed `Running` when its executor ended without reporting, and the watcher read the dead child's silence as `wedged-mid-stream`. | `an_exited_child_is_closed_and_never_flagged_stalled` (`crates/jack-core/src/tasks.rs:2173`): two pinned-clock entries sit 600s past their last activity; dropping the guard on one closes it `Failed` at explicit `now` with no sleep, and the same `mark_stalled` call returns **only** the still-`Running` control — so genuine stall detection is not weakened — while a cancelled entry closes `Cancelled`. `an_exit_guard_does_not_overwrite_a_recorded_outcome` (`crates/jack-core/src/tasks.rs:2218`) pins that a normal `finish(Completed)` survives the guard's later write, and the same first row drives a real panicking executor: a spawned thread arms the guard and panics, and the entry closes `Failed` although `finish` never ran. The behaviour is red on the pre-fix tree: with no guard, the ended executor leaves the entry `Running` and `mark_stalled` returns that id alongside the control. **Measured in CI only** — this host never compiles. | `docs/spec/agents/orchestration.md` §6 | — |

**Scope, stated as a limit.** The guard observes the executor's end, which is the true exit of an
in-process child (`jack-core` spawns no separate process for a teammate). A background **shell**
job's entry is closed by its watcher thread through `BackgroundShells::finished`
(`crates/jack-cli/src/shell_jobs.rs:100`); that watcher is outside the registry's reach, so a panic
of the watcher thread itself still would not be witnessed here — a separate seam, not this change.
The issue's original repro (the reported `idle 304s`, entirely inside the winding-up window after
the model loop stopped) was already fixed on `main` by the `Settled` transition (#433/!1101); this
change closes the remaining "executor ended without a terminal record" case, which is the literal
exited-worker shape the corrected issue describes.
