# Provenance — core — #226 the TUI driver never armed the reply-language guard

**Provenance class: `observed`.** The trigger is a real trace. In session `0dd552ef` (debug sink
`~/.jack/debug/jack-2606629.txt`) an entire assistant turn came back in Chinese — five tool rounds
of narration — with the `# Language` directive present AND correct on every request:
`jack-language: response-language directive appended language=English messages=97` (line 11111), and
the request body carrying `<response-language> English …` (line 11113). The turn was saved as-is.

The grep that isolated it: `language-guard` occurred **zero** times in that whole log, and zero times
in 11 of the other 11 most-recent session logs (`~/.jack/debug/jack-*.txt`). One log of twelve had
three. A guard that logs a `checked=` line on EVERY assistant text turn (`agent.rs:7644`) cannot be
running if its own line never appears — so the drift was not a mis-judgement, the guard never ran.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-13 | **The interactive (TUI) driver builds its agent through a second, separate builder chain that never called `with_language_guard`.** `language_judge` therefore stayed at its `None` default (`agent.rs:3972`) for the life of every TUI session, and the agent loop's `if let Some(judge) = self.language_judge.as_deref()` (`agent.rs:7579`) short-circuited on every turn — taking the whole guard body with it, including the `checked=`/`skipped=` trace at `agent.rs:7610-7644` and the #710 deterministic catch. Only the `-p` driver armed it (`turn.rs:4577`). The fix arms the same session Hunch transport on the interactive chain beside the consent judge, plus the #806 correction switch resolved from the same process env, so the two drivers arm identically. | Read: `interactive.rs:3389-3491` chain (no `with_language_guard`, no `with_language_correction`) against `turn.rs:4577-4583` (both present); zero-hit greps above. Pinned by `interactive::tests::both_drivers_arm_the_reply_language_guard_and_its_correction`, which `include_str!`s BOTH driver sources and asserts each contains both arms, so dropping either from either driver reds. Graded behaviorally by `interactive::tests::a_cjk_final_answer_under_an_english_directive_is_a_catch` — a CJK reply with a SILENT judge (the fleet case, Hunch unreachable) must still resolve `Mismatch` on the deterministic script share, and an English reply `Skipped`. | `docs/spec` §4.6 (reply language) | `crates/jack-cli/src/interactive.rs` (tests module) |

**Why a source assertion, and not only a behavioural one.** The defect is the ASYMMETRY between two
builders, and the guard logic itself was already correct and fully tested in `jack-core` the whole
time — which is why this survived. A behavioural test in `jack-core` cannot see the arming (it calls
`with_language_guard` by hand, reproducing the pre-fix shape and passing either way). Only the
builder sources distinguish them. Both directions are covered so the test is not one-way: unarmed
reproduces #226, and the silent-judge case proves the arm convicts rather than being a wired-up
no-op.

**Non-coverage.** The true end-to-end proof — a real TUI session emitting a Chinese answer and the
operator seeing it redone — needs a live PTY and a live model, so it is not in the unit suite. The
two tests here pin the arm and the verdict it produces; the round trip through the renderer's
`assistant_discarded` is pre-existing coverage from #515 (`crates/jack-cli/src/interactive.rs`
around line 7148) and is unchanged. Sub-agents still leave the guard off by design: only the main
lane is armed here, matching the `-p` chain's own comment.
