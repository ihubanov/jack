# Provenance — agents — #468 draining the lead's team inbox

**Provenance class: `ours`.** The file-inbox shape (`{from, text, summary, timestamp, read}`
under `teams/<team>/inboxes/<name>.json`) is the observed contract already recorded for §3.2; the
*consumer* below is Jack's own mechanism, not an observed reference behavior. No reference source
was read.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-30 | **`TeamInbox::take_unread` drains a teammate's unread entries, flips them to `read: true`, and bounds the file to the newest `MAX_INBOX_ENTRIES` (200).** The whole read → flip → trim → replace runs under the same team's cross-process lock and the same temp-and-rename helper `append` uses, so a concurrent sender never loses an entry. Already-read entries are trimmed first; an unread entry is dropped only when the unread set alone exceeds the cap (it is still delivered by that drain). An absent inbox drains empty and is not created. | `crates/jack-core/src/team.rs` (`take_unread`, `bound_inbox`); graded by `team::tests::take_unread_drains_once_and_marks_read`, `take_unread_bounds_the_file_and_keeps_the_newest`, `take_unread_on_an_absent_inbox_creates_nothing` | `docs/spec/agents/skills-subagents-teams.md` §3.2 | `conformance/fixtures/peer/team-inbox.json` |
| 2026-10-30 | **The lead consumes the inbox: drained text reaches its turn at the queued-prompt seam.** An idle interactive lead polls its own inbox every 500 ms (a different Jack process writes the file, so no in-process notify is authoritative) and enqueues the framed batch onto the `PromptQueue`; a headless `-p` lead drains the same file before declaring the run over and runs an autonomous turn. The frame marks the peer bodies UNTRUSTED. | `crates/jack-cli/src/interactive.rs` (`drain_team_inbox_into_queue`, the idle `inbox_tick` arm), `crates/jack-cli/src/turn.rs` (`-p` relay loop), `crates/jack-core/src/team.rs` (`render_inbox_for_turn`); graded by `agent::tests::a_drained_team_inbox_message_reaches_the_turn_input` (the model's first request carries the body) | `docs/spec/agents/skills-subagents-teams.md` §3.2 | `conformance/fixtures/peer/team-inbox.json` |

**Declared divergence — the cap size.** The captured contract has no truncation rule; 200 is Jack's
own bound, chosen so an undrained inbox cannot grow without limit. The poll interval (500 ms) is
likewise ours.
