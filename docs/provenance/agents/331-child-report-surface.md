# Provenance — agents — #331 surfacing a child's report to the user

**Provenance class: `ours`.** Jack's own mechanism; no reference execution produced the row below.
The requirement is the operator's #306 note 15455 addition ("keeps the user posted on its
sub-agents' ongoing statuses"): meaningful milestones are posted to the user without a prompt, and
a child's content milestone — its own `SendMessage` — is relayed as-is.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-05 | **The interactive driver surfaces a finished/relayed background report on the user's pane, not only in the lead's model context.** When the idle loop moves reports from `reports_inbox` to the relay channel, each report is first rendered as `UiEvent::Notice` — one event per rendered line, because the renderer welds an embedded newline into one row (#186) — and only then handed to the lead's fold. Before this, the only copy was the meta user message `fold_background_reports` injected for the relay turn, so a child's `SendMessage` milestone (and its completion) was invisible unless the model happened to repeat it; `accept_306_milestone_is_posted_without_a_prompt` reproduced exactly that (lead requests were being made, the milestone never reached the pane). This narrows §4.2's "no raw teammate messages" for the operator-ruled milestone surface: the report is the folded, bounded block the lead reads, rendered one line per notice. | `crates/jack-cli/src/interactive.rs` (the idle relay arm renders each drained notification before `relay_reports.notify`); graded by `crates/jack-cli/tests/tui_pty.rs::accept_306_milestone_is_posted_without_a_prompt` (the child's `SendMessage` text is on the pane AND a later lead request body carries it) | `docs/spec/agents/orchestration.md` §4.1–§4.2; `#306` note 15455 | — (no reference behavior reproduced) |
