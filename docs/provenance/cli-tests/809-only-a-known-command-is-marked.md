# Provenance — cli-tests — only a known command may be marked for the intercept (#809)

The mark that keeps a queued line out of the mid-turn fold must be drawn on exactly the lines the
submit-site intercept will act on. A false positive strands ordinary prose — the fold skips it, then
the next turn refuses it inline as an unknown command. A false negative is the reported bug itself.
The decision resolves through the same registry the intercept uses, so the pair cannot disagree.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-22 | `names_known_command` is true for a built-in, one of its IRC aliases (`#866`), and a namespaced `--plugin-dir` command (`#535`); false for plain prose, a lone `/`, and the escaped `//text` (`§3.3`). A skill-only name is not a command. | Drove the same lines the fold and the intercept see: with the guard absent the fixture-model test FAILED, the request's user message carrying `text: "--- message 1/2 ---\n/model\n\n--- message 2/2 ---\n/notacommand\n"` (the command reached the model); with it the test passes. The alias case is found by diffing `slash_menu::names()` against its own `canonical`, so it cannot go stale. | — | `crates/jack-cli/src/interactive.rs` (`only_a_known_command_is_marked_for_the_intercept`) |
