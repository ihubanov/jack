# Provenance — tui — #343 scrollback: jump-to-live pill, frozen view during selection, copy on select

Operator request (#343, 2026-10-27), landed as `e59488c7` — a merge commit whose parents are
`9d347c60` and `a37e8c30`, with `e59488c7^{tree}` = `a37e8c30^{tree}` = `cd3e09d8`, so the head
green transfers to the merged tree. Every cite below is written `path @ a37e8c30` and resolves at
that rev. **Jack's own design; no reference source was read.** The issue records what the
predecessor CLI is observable doing (a centred `Jump to bottom (ctrl+End) ↓` pill, a still view while
scrolled up, copy-on-release) and explicitly leaves the wording to Jack's own look (#319), so the
strings pinned here are Jack's.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-27 | **A centred jump-to-live pill announces NEW output, not merely a scrolled view.** While the view is scrolled up and further output arrives, `back to live` is drawn above the composer; `ctrl+End` returns to the live tail and the pill disappears. The pill is **not** drawn merely because the user scrolled — the condition is new output arriving while pinned, so a reader with nothing new sees no pill | `gate61_a_jump_to_live_pill_appears_for_output_while_scrolled_up` (`crates/jack-cli/tests/tui_pty.rs @ a37e8c30`): two real turns over a pty; scrolls 45 rows up to `SCROLL_00` and asserts `!grid.contains("back to live")` **while no new output exists** (the negative arm — without it the gate could pass on "scrolled ⇒ pill"); then sends the second turn, waits for `back to live`, asserts the new marker `PILL_SECOND_ZZZ` is **not** on screen (the view did not yank), then sends `ctrl+End` and asserts `PILL_SECOND_ZZZ` visible **and** the pill gone in one predicate. The gate matches the substring `back to live`; the pill's full wording, glyph and centring are **not** pinned by it | — (no spec page; see Non-coverage) | `crates/jack-cli/tests/tui_pty.rs::gate61_a_jump_to_live_pill_appears_for_output_while_scrolled_up` |
| 2026-10-27 | **Output arriving during a mouse selection does not move the view.** With a drag held, the selected row is byte-identical before and after the new output, the row's own marker is still at its column, and the new text is never drawn into the pinned frame | `gate62_output_during_a_selection_does_not_move_the_view` (`crates/jack-cli/tests/tui_pty.rs @ a37e8c30`): picks a transcript row in the upper half, presses (button 0), extends the drag 10 cells with the button still down, injects a second turn **mid-drag**, asserts the pill rose, then asserts `after[row_idx] == before[row_idx]`, that the row still contains its `SCROLL_` marker, and that `SEL_SECOND_ZZZ` is absent — i.e. it measures position, content and absence, not just "no panic". Mouse operability rests on `gate17_mouse_reporting_is_the_selection_mode_set`, which asserts the terminal is in mouse-reporting mode first | — (no spec page; see Non-coverage) | `crates/jack-cli/tests/tui_pty.rs::gate62_output_during_a_selection_does_not_move_the_view` |
| 2026-10-27 | **A completed selection copies its text as ONE line via OSC 52, and the footer names the count.** Releasing the drag emits `ESC ] 52 ; c ; <base64> BEL` carrying the selected text with the screen's soft-wrap removed — a line wrapped by the pane comes back joined — and the composer footer shows `copied N chars`. Footer and status rows are not part of the payload | `gate63_a_completed_selection_copies_its_text_with_osc52` (`crates/jack-cli/tests/tui_pty.rs @ a37e8c30`): renders a 175-character whitespace-free token, **asserts `last > first`** so the two-row soft-wrap actually happened (the join arm cannot pass vacuously), selects exactly its first to last character, and waits for the byte-exact `\x1b]52;c;<base64(token)>\x07`; the helper is itself calibrated against RFC 4648's `Man`→`TWFu` vector; then waits for `copied 175 chars`. The selector is `c` (clipboard), not the primary selection | — (no spec page; see Non-coverage) | `crates/jack-cli/tests/tui_pty.rs::gate63_a_completed_selection_copies_its_text_with_osc52` |

**Non-coverage / declared limits.** (1) **There is no spec page for any of the three behaviours.**
`docs/spec/tui/interactive.md` describes the session/composer/keys and says nothing about scrollback,
selection or copy; `docs/spec/tui/tool-result-truncation.md` covers the fold rendering, not the
scroll view. `docs/TUI_ARCHITECTURE_SPEC.md` mentions a transcript scrollback view at :606 but not the
pill, the freeze, or copy-on-select. The `Spec page` column is therefore `—` by measurement, and this
gap is the reason these rows rest on pty gates alone. (2) **The system-clipboard fallback is not
covered.** The issue asks for OSC 52 *"falling back to the system clipboard tool if present"*; the
gate asserts only the OSC 52 path, so the fallback is **unimplemented-or-unwitnessed** — this row
claims nothing about it. (3) **The pill's wording is not pinned.** Both pill gates match the
substring `back to live`; a rewording that keeps that substring passes. (4) **Selection is
mouse-primary only:** no gate drives keyboard selection or a selection that starts below the fold.
(5) The copy payload's length and the footer count are asserted for a 175-character ASCII token;
multi-byte characters and a selection spanning non-adjacent rows are not exercised.
