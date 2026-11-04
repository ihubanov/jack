# Provenance — core — #462 a settled teammate is done, never flagged stalled

**Provenance class: `own design` (no reference source).** The claim is about Jack's own task
registry and its own stall predicate — the harness's live-teammate model, not a reference
behaviour. Every cite below is written `path:line @ bc138e82` — the fix commit on this MR's
branch, based on `main` at `8b6b185c`.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-30 | **The registry records a child's model-loop stop, so the silence that follows is not read as a wedge.** `TaskStatus::Settled` (`crates/jack-core/src/tasks.rs:47`) is written by `TaskRegistry::settle` (`crates/jack-core/src/tasks.rs:837`) from the child's own `TurnObserver::turn_settled` — the same seam `Agent::run_with` fires before the synchronous §13 memory capture (#433), wired into the background dispatcher's progress observer through `TaskProgress::turn_settled` (`crates/jack-core/src/tasks.rs:1350`). `mark_stalled` only considers a `Running` entry (`crates/jack-core/src/tasks.rs:928`), so a settled child is never transitioned to `Stalled`. Settled stays **live** in `TaskStatus::is_live` (`crates/jack-core/src/tasks.rs:110`): it holds its slot and the `-p` driver must keep waiting for its report, but it is not making forward progress. Field symptom this fixes: a background teammate "finished and self-reported", yet the stall watcher printed `teammate <id> stalled [cause=wedged-mid-stream] … idle 304s` about it — 304s is the default `JACK_STALL_SECS` (300) plus one poll, reached entirely inside the winding-up window where the loop has stopped and emits nothing. | `a_settled_child_is_never_flagged_stalled` (`crates/jack-core/src/tasks.rs:1958 @ bc138e82`): pinned clocks (no sleep) put the entry 600s past its delta, a controlled `turn_settled(true)` arrives, and the later `mark_stalled` tick returns **empty**; the entry is `Settled` and still counts as live. Red on the pre-fix tree: `turn_settled` was the trait's default no-op, so `mark_stalled` returned the `WedgedMidStream` transition. **Measured in CI only** — this host never compiles. | `docs/spec/agents/orchestration.md` §6 | — |
| 2026-10-30 | **A stall flag does not outlive the settle, and terminal state wins.** `settle` moves a `Stalled` entry to `Settled`, so a flag raised while the child was still running stops reading `STALLED`; the lead's live block (`teammates_block`) renders a settled child as `wrapping up`. A terminal entry is never downgraded: `finish` still records the outcome, and a settle arriving after it is ignored. Activity after a settle revives the entry to `Running`, because the report nudge's second pass is work again. | `a_stall_flag_does_not_outlive_the_settle` (`crates/jack-core/src/tasks.rs:1988 @ bc138e82`) raises the flag at a pinned `now`, settles, and asserts the live block carries no `STALLED`; `a_late_settle_does_not_revive_a_finished_child` and `activity_after_a_settle_revives_the_child` (`crates/jack-core/src/tasks.rs:2036`) pin the terminal-wins and revive edges. Red on the pre-fix tree: the `STALLED` word survived the settle. **Measured in CI only** — this host never compiles. | `docs/spec/agents/orchestration.md` §6 | — |

**Scope, stated as a limit.** This fixes the *background* teammate path, where the dispatcher hands
the child a `TaskProgress` observer. The **foreground** spawn (`SubagentRunner::spawn`) still passes
no progress observer to its child, so a long foreground child has no activity clock in the registry
and is closed only at its inline join — a separate gap, not this change. As in #433, the §13 memory
capture itself is not bounded: `run_with` still returns only after the SAGE write, so the
dispatcher's `subagent_finished`/`finish` still wait for it; what changes is only the liveness
verdict the registry makes during that wait. `TeamToolRunner::live_members` also filters on
`Running`, so a settled teammate no longer blocks a `TeamDelete` — acceptable while it is winding
up, and noted here rather than left silent.
