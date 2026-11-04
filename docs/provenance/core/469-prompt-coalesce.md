# Provenance — core — #469 coalescing a burst of user prompts into one turn

**Provenance class: `ours`.** The burst-delivery mechanism below is Jack's own; no reference source
was read and no reference CLI was launched.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-30 | **A burst of operator prompts is delivered as ONE turn.** Prompts submitted while a turn runs are queued; at the top of the next turn the REPL drains the whole queue and hands it to a single turn instead of one turn per submit. Order is preserved (push order) and each message is prefixed with a visible `--- message i/n ---` marker, so the model knows they arrived as separate messages. A single prompt is returned verbatim, so the ordinary solo path and headless `-p` are unchanged. | `crates/jack-core/src/agent.rs` (`PromptQueue::take_all`, `coalesce_user_prompts`, the `peek_queued_prompts` fold), `crates/jack-cli/src/interactive.rs` (`take_queued_turn`, the outer-loop pick); graded by `agent::tests::a_burst_drains_as_one_ordered_marked_batch`, `agent::tests::a_single_prompt_is_not_reframed`, `agent::tests::a_coalesced_burst_is_one_user_block_in_the_first_request`, `interactive::tests::a_queued_burst_becomes_one_turn_string`, `interactive::tests::a_single_queued_prompt_is_verbatim` | `docs/spec/core/turn-brief-survives-fold.md` | — |
| 2026-10-30 | **A `/slash` or `!shell` prompt is never coalesced.** A batch that contains a command line is delivered oldest-first, one prompt per turn, so the submit-site intercept still sees the command on its own; only an all-plain batch becomes one brief. | `crates/jack-cli/src/interactive.rs` (`take_queued_turn`, the `is_plain` gate); graded by `interactive::tests::a_command_batch_is_delivered_one_per_turn` | `docs/spec/tui/interactive.md` | — |

**Declared divergence — no debounce window.** The background-report relay coalesces behind a 250 ms
quiet window; a user prompt is instead delivered at the *next turn* (drain-at-turn-start), which adds
no latency to a normal single submit. A mid-turn arrival is coalesced either by the running turn's
fold (`peek_queued_prompts`) or, if the turn ended first, by the next turn's drain.
