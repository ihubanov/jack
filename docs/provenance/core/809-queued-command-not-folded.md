# Provenance — core — a queued slash command must not be folded into the running turn (#809)

The mid-turn fold is what delivers a prompt typed into a BUSY session. It is right for prose and
wrong for a command: the intercept that *runs* a command sits at the submit site, which a fold never
reaches. So `/model` typed mid-turn went to the model as a user message (the model then hunted for
config files instead of switching the model), and the settled turn's `discard_delivered` dropped the
queued entry — so it did not run either. The mark is set by the REPL, which owns the command
registry; core only has to honour it.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-22 | A queued prompt carrying `is_command` is skipped by the mid-turn fold, stays queued and undelivered, and is taken as its OWN turn where the submit-site intercept runs it. An unknown `/word` is not marked and is still sent to the model. | Skipped the guard (`continue` on `prompt.is_command`) from the production enqueue path and re-ran against the fixture model: the second request's messages carry `text: "--- message 1/2 ---\n/model\n\n--- message 2/2 ---\n/notacommand\n"` — the command was handed to the model, test FAILED at `agent.rs:38076`. With the guard back, the same test passes: `/model` absent from the request and still pending in the queue. | — | `crates/jack-core/src/agent.rs` (`an_809_queued_slash_command_is_not_folded_into_the_running_turn`) |
