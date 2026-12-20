# Provenance — core — #665 frame escape covers every renderer and the `&` entity breakout

Provenance class: **own design** (no reference source). Every item is a defect in Jack's own frame
renderers, found by security's review of #662 (`crates/jack-core/src/hooks.rs`, `agent.rs`) and
verified against Jack's own source and test output; nothing here cites or derives from a reference
tree.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-20 | **Every frame renderer in the tree escapes through the one shared helper.** `escape_frame_tags` is now called by `session::peer_message_text` (`from`/`text`/`reply_to`), `tasks::teammates_block` (the line, which lands in the lead's **system** prompt), `read_ledger::render` (path and summary), `findings_ledger::render` (text and refs), `progress_ledger::render` (tool name and quoted argument), and `agent::origin_tag` (the provenance-carried `workspace`, pushed inside the recall frame). Before: each was interpolated raw, so a `</peer-message>` / `</teammates>` / `</read-ledger>` / `</findings>` / `</progress-ledger>` / `</recalled-memory>` in the body closed the frame early and the tail read as ordinary message text (or as system prose). | RED then GREEN on `jetson-agx-orin`, `cargo test -p jack-core --lib`, tree synced to `~/Documents/tmp/jack665` (red copy `~/Documents/tmp/jack665-red`, shared target `target-jack549`): RED on the pre-fix helper (`text.replace('<',"&lt;").replace('>',"&gt;")`) `test result: FAILED. 2006 passed; 5 failed` — `hooks::tests::an_already_escaped_tag_in_the_body_cannot_decode_back_to_a_delimiter`, `session::tests::a_peer_message_cannot_close_its_frame_from_inside`, `read_ledger::tests::a_read_cannot_close_the_read_ledger_from_inside`, `findings_ledger::tests::a_finding_cannot_close_the_findings_record_from_inside`, `progress_ledger::tests::a_command_cannot_close_the_progress_ledger_from_inside`; GREEN on the fix `test result: ok. 2011 passed; 0 failed`. `cargo clippy -p jack-core --lib -- -D warnings` `CLIPPY_RC=0`. **Run on the remote Jetson executor, never this laptop (no-local-builds).** | `docs/spec/hooks/hook-events.md` §8.2 | `crates/jack-core/src/hooks.rs`; `session.rs`; `tasks.rs`; `read_ledger.rs`; `findings_ledger.rs`; `progress_ledger.rs`; `agent.rs` |
| 2026-12-20 | **`&` is escaped in the same single pass, so the entity lookalike cannot decode back.** `escape_frame_tags` replaced only `<` and `>`, so a body carrying the literal `&lt;/hook_context&gt;` passed through verbatim and a model that decodes entities read a forged closing tag — the class the in-tree `neutralise_tag_delimiters` (`jack-cli/src/interactive.rs`, #486 part 2) already fixed. It now maps `&`→`&amp;` first in one pass; the escaping stays visible. | The `hooks` test above asserts both `framed.contains("&amp;lt;/hook_context&amp;gt;")` and `!framed.contains("&lt;/hook_context&gt;")` and fails on the pre-fix two-replace helper (same RED/GREEN run). | `docs/spec/core/` §9.2 (T-42) | `crates/jack-core/src/hooks.rs` |

## The observation

All three findings came from security's review of #662's push (`86ab0b381`). The claim in
`escape_frame_tags`' doc comment — that "every renderer that wraps untrusted text is covered by the
same rule" — was false: only `hook_context_frame` and the recall attachment called it. The helper
was also incomplete against the in-tree precedent, which escapes `&` for exactly this reason.

## What is deliberately not in this change

The two "worth checking" frames from the same review are left alone because untrusted-ness was not
established: `available-deferred-tools` (`crates/jack-tools/src/deferred.rs`) renders MCP tool names
and descriptions from operator-configured servers, and `tool_use_error` (`crates/jack-cli/src/sage.rs`)
renders a local error string. Hook gate notices (`hooks.rs` `obs.notice`) have no model-visible sink
traced. They are #669's MEDIUM-1/MEDIUM-2 work, tracked separately.
