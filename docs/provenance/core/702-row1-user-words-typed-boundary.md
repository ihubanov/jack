# Provenance — core — #702 row 1: the operator's own words are cut at a typed digest boundary, not at a text marker

**Observation.** `crates/jack-core/src/agent.rs` decided "the operator's own words" by scanning a
user turn's text for the first [`HARNESS_MARKERS`] opener at a **line start** (`user_words`,
~:3187) and cutting there. Its callers are the sites that grant the operator authority:
`latest_user_task` (~:3000, task identity and the `task_key` a budget is keyed on),
`operator_remembered_words` (~:3035, the `#575` own-session subtraction fed to
`without_paths_named_by(operator_brief)` at ~:18110 — the subtraction that removes the operator's
own paths from the `#419` untrusted-recall latch), `original_user_task` (~:3087), `pin_operator_words`
(~:3057) and `record_tier` (~:16633). The rule is a text heuristic, so the bytes decide authorship:
a forged `[monitor-digest "…"]`, `[background …]` or `<peer-message from=` line inside an operator
turn — typed, pasted, or recalled from a body that was folded into the turn — was read as a harness
header and truncated the operator's own words at it; conversely, a real digest written by
`bound_monitor_windows` into the middle of a text block was **not** cut at all, because
`Message::user_text()` joins blocks with a space, so the header no longer sits at a line start and
the whole attacker body became the operator's brief.

**Fix shape.** The boundary is now **typed at the write site**. `bound_monitor_windows`
(`crates/jack-core/src/agent.rs`, the only writer of a digest) no longer splices the digest into
the surrounding text with `replace_range`: it **splits** the text block around each evicted window
and writes the digest as its **own** `ContentBlock::Text` block immediately followed by a typed
`ContentBlock::Event(TranscriptEvent::MonitorDigest { description })` record
(`crates/jack-provider/src/event.rs`). `operator_words_of(message, digest_bound)` therefore cuts at
the **record**, and never scans a block's interior for an opener: an operator turn that merely
spells a digest opener is ordinary prose, and a real digest is cut without depending on its first
bytes. `typed_transcript(messages)` decides which format a transcript is in (the same rule
`spawn_report_state` applies for `#328`): with a typed record present the typed boundary is the only
rule, and `is_harness_block` stays a whole-block, typed question.

**Legacy-fallback residual (stated plainly, per the supervisor's condition (c)).** Transcripts
written **before** this change carry no `TranscriptEvent::MonitorDigest` record. For those — and
only those, i.e. a transcript with no typed `ContentBlock::Event` anywhere — the old
line-start `HARNESS_MARKERS` text scan in `user_words` **still runs** as a legacy fallback. That
means: on such a transcript, a forged marker at a line start inside an operator turn can still
truncate the operator's own words, exactly as before. This residual is deliberate (the fix must not
silently drop the cut for history already on disk), it is not the primary path (any transcript
carrying a typed record never scans text), and security rules on it in review.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-21 | **A forged marker inside an operator turn cannot cut the operator's own words.** Pre-fix `operator_words_of` cut a user turn at the first `HARNESS_MARKERS` opener at a line start (`user_words`), so an operator turn that spells a digest / report header truncated their own words and `without_paths_named_by(operator_brief)` lost the paths they named. RED on pre-fix `origin/main` sources (`152b8958d`; tree = `git archive origin/main` plus only the three new test rows) with the new tests: `cargo test -p jack-core --lib -- --nocapture a_forged_marker` — `a_forged_marker_inside_an_operator_turn_does_not_cut_the_operators_words` panicked at `agent.rs:46506` with `a forged marker inside the operator's own turn cut their words: "report the download and disk status"`, and `a_forged_marker_does_not_drop_the_operators_own_path_from_the_latch` panicked at `:46580` with `a forged marker dropped the operator's own path from their brief: "report the download and disk status\n"` — 0 passed; 2 failed, exit 101. GREEN on the branch (`70886c1f8`): `cargo test -p jack-core --lib agent::tests` — 351 passed; 0 failed, exit 0 (the two rows among them). | `crates/jack-core/src/agent.rs` (`a_forged_marker_inside_an_operator_turn_does_not_cut_the_operators_words`, `a_forged_marker_does_not_drop_the_operators_own_path_from_the_latch`); `operator_words_of`, `typed_transcript`, `is_harness_block` | `docs/spec/tools/monitor.md` | `crates/jack-core/src/agent.rs` (`mod tests`) |
| 2026-12-21 | **A real digest written by the write path still cuts, and the boundary is typed at the source.** `bound_monitor_windows` now writes each elided window as its own `ContentBlock::Text` block followed immediately by `ContentBlock::Event(TranscriptEvent::MonitorDigest { description })`, so `operator_words_of` cuts at the RECORD and never scans a block's interior for an opener. The positive row `a_digest_written_through_the_real_path_still_cuts_the_operators_words` builds its history by calling `bound_monitor_windows` itself and still recovers only the operator's words: it passed on BOTH trees (pre-fix: 1 passed; 0 failed, exit 0 — a positive control, not a RED), and passes GREEN on the branch (`70886c1f8`): 351 passed; 0 failed, exit 0. `cargo test -p jack-core --test stale_goals_804` — 4 passed; 0 failed, exit 0 — with the fixture now built through the same real write path (`testing::bound_monitor_windows`, `fold_a_long_session`), so it pins what production writes: a long folded session still resets on a new ask, `asked[0]` starts with `NEW_ASK` and carries no `monitor-digest`, and the goals are the new ask's. | `crates/jack-core/src/agent.rs` (`a_digest_written_through_the_real_path_still_cuts_the_operators_words`, `row1_digest_history`, `MODEL`); `crates/jack-core/src/testing.rs` (`bound_monitor_windows`); `crates/jack-core/tests/stale_goals_804.rs` (`fold_a_long_session`, the long-folded-session row) | `docs/spec/tools/monitor.md` | `crates/jack-core/src/agent.rs` (`mod tests`); `crates/jack-core/tests/stale_goals_804.rs` |
| 2026-12-21 | **The legacy-fallback residual on pre-existing transcripts — stated plainly.** The `typed_transcript` bit is `any ContentBlock::Event(_)` in the transcript. A transcript with **none** (everything written before this change) keeps the old line-start `HARNESS_MARKERS` text scan in `user_words` as the ONLY boundary, so on such a transcript a forged marker at a line start inside an operator turn can still truncate the operator's own words, exactly as before. This is deliberate (history already on disk must keep its cut), it is not the primary path (any transcript carrying a typed record never scans a block's interior — the `a_forged_marker_*` rows above run over a typed transcript and prove it), and it is the residual security rules on in review. `cargo clippy -p jack-core --all-targets` exit 0; `rustfmt --check` on the changed files exit 0. | `crates/jack-core/src/agent.rs` (`typed_transcript`, `operator_words_of`, `user_words`); `cargo test -p jack-core --lib agent::tests` (351 passed; 0 failed); `cargo clippy -p jack-core --all-targets` (exit 0); `rustfmt --check` (exit 0) | `docs/spec/tools/monitor.md` | `crates/jack-core/src/agent.rs` (`mod tests`) |
