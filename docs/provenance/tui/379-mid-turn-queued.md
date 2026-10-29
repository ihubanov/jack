# Provenance — tui — #379 a mid-turn prompt is announced as queued, and reaches the next request

**Reproduced** in the issue: on bundle `c2d09542` the supervisor submitted a review message into
the pane while Jack worked; the composer cleared, the pane showed nothing queued, the text never
appeared in the transcript, and Jack kept working without acting on it. The delivery seam existed
(#252 / #332: the running turn peeks the queue at the top of every tool round), so the operator had
no way to tell "queued and waiting for the next tool call" from "lost".

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-29 | **A prompt submitted while a turn runs is announced on the pane at the instant of submit.** The interactive runner enqueues it on the #252 channel and emits `UiEvent::Notice` (`queued — the model sees it at the next tool call`), which the TUI renders as a persistent `[note]` row. The note names no prompt text: the steer gets its single user row when it lands, so echoing would only duplicate it (and would break #332's "the steer appears exactly once" acceptance count). The queue itself is unchanged: the running turn folds the text into its next request, and a prompt it never peeked becomes its own turn after this one settles. | The end-to-end path is graded by the pty row `a_prompt_typed_mid_turn_is_shown_queued_and_reaches_the_next_request` (`crates/jack-cli/tests/tui_pty.rs`): a slow `Bash` call holds the turn open, the test types the message mid-turn, asserts the `queued` row, asserts the text is present in a captured request that is NOT the first, and asserts the finished grid still carries the steer exactly once (the note does not echo it). The delivery half is the #332 seam (`Agent::peek_queued_prompts`), already pinned by the core tests; this row adds the pane line and the wire-level witness | — | — (pty) |
| 2026-10-29 | **NOT measured here:** the same behaviour at turn end for a prompt the running turn never peeked (no tool round after the submit). That arm is the pre-existing `take_one` path in the outer loop and is not changed by this MR. | Declared gap | — | — |
