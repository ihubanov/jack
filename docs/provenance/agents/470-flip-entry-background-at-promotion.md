# Provenance — agents — #470 flip the task entry to background at promotion

**Provenance class: `own design` (no reference source).** This records the second half of #470's
follow-up work: the task-registry row a **promoted** foreground child leaves behind. §11.3 pins the
promotion itself ("a sync run auto-promotes to background … the run continues detached"); the row
is naming that state in this tree's own registry vocabulary. It extends
`470-ctrl-k-aborts-adopted-helper.md` and `470-cancel-before-abort.md`; there is no reference
capture to cite.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-17 | **A promoted foreground child kept its `background: false` flag, so it was absent from the detached view.** `SubagentRunner::spawn` registers every foreground child with `background: false` (`register_task`, `crates/jack-core/src/agents.rs`), because the child holds the lead's turn and the working row already accounts for it. On promotion (§11.3, `crates/jack-core/src/promotion.rs`) the run leaves that turn and is adopted by the dispatcher — but nothing re-flagged the entry. Both `TaskRegistry::running_background` and `TaskRegistry::live_background` filter on `entry.background` (`crates/jack-core/src/tasks.rs`), so an adopted helper was counted by neither: the footer's background-task list omitted the very child that had just moved to the background, and the Ctrl-K sweep had no row to name. **Fix:** `TaskRegistry::set_background(id)` flips the flag in place for a live entry (unknown id and terminal entry are both no-ops — fail-open, and a promotion racing a finished run cannot revive a closed row), and the promotion branch calls it right after `dispatcher.adopt` succeeds. | `tasks::tests::a_promoted_foreground_child_becomes_a_background_row` (`crates/jack-core/src/tasks.rs`): registers a foreground entry, asserts `running_background() == 0`, calls `set_background`, and asserts the count is 1 and `live_background()` lists the row with `background == true` and status still `Running`. The `#576` acceptance `agents::tests::a_long_foreground_child_is_promoted_and_the_lead_keeps_its_turn` (`crates/jack-core/src/agents.rs`) now also asserts `running_background() == 1` and `live_background().len() == 1` immediately after the promoted spawn returns, i.e. while the child is still suspended on the dispatcher. **RED on main:** both assertions fail there — the promoted entry is Running but still foreground, so the count is 0 and the list is empty. | `docs/AGENTIC_HARNESS_SPEC.md` §11.3 (a sync run auto-promotes and the run continues detached) | — (in-tree gate; no reference fixture is owed) |

**Stated as a limit.** Flipping the flag does not fix the 28-minute silence in the issue body — it
was never reproduced (see `470-adopted-helper-next-round.md`, `470-cancel-before-abort.md`). What
this pins is narrower and provable: from the moment of promotion the row is in the detached half of
the registry, so the count, the row list and the footer can see a helper that is no longer on the
lead's turn.
