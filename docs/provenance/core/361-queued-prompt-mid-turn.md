# Provenance — core / a queued user prompt is delivered at the next round boundary (#361)

Observation-backed provenance for mid-turn delivery of queued operator prompts. The observation is
issue #361's field episode: one turn ran 540+ rounds while operator briefs sat in the prompt queue
until the turn ended. **No reference source was read.** The change delivers a queued prompt as its
own user message at a round boundary so the next request sees it as the operator's new ask.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-16 | **The observed fault: a queued brief waits for the turn to end.** Issue #361 reports a long turn running 540+ rounds while prompts submitted to the session stayed in `PromptQueue`; the queue was only read at the top of a turn (`take_queued_turn`, `crates/jack-cli/src/interactive.rs`) and by `peek_queued_prompts`, which merged the prompt into the trailing user message — a results-bearing tool round at that boundary | Issue #361 description | — (issue report) | — |
| 2026-12-16 | **The fix: deliver as its own user message at the round boundary.** `peek_queued_prompts` (`crates/jack-core/src/agent.rs:16681`) now pushes a fresh `Message { role: User, is_meta: false }` instead of appending to the trailing user message, so `live_ask_index` (#360) resolves to the queued prompt and it is not buried inside the tool round it arrived on; `mark_delivered` keeps the REPL's next-turn `take_queued_turn` from replaying it | `crates/jack-core/src/agent.rs:16681-16720`; test `a_queued_prompt_lands_mid_turn_as_its_own_user_message` (`crates/jack-core/src/agent.rs:33253`) enqueues a prompt from inside a tool callback during round one and asserts the second request of the same turn carries it as its own user message, that `live_ask_index` resolves to it, and that `has_delivered()` is set; the same test fails when the hunk is reverted | — | `crates/jack-core/src/agent.rs` (`a_queued_prompt_lands_mid_turn_as_its_own_user_message`) |
