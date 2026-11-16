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
| 2026-10-27 | **A centred jump-to-live pill announces NEW output, not merely a scrolled view.** While the view is scrolled up and further output arrives, `back to live` is drawn above the composer; `ctrl+End` returns to the live tail and the pill disappears. The pill is **not** drawn merely because the user scrolled — the condition is new output arriving while pinned, so a reader with nothing new sees no pill | `gate61_a_jump_to_live_pill_appears_for_output_while_scrolled_up` (`crates/jack-cli/tests/tui_pty.rs @ a37e8c30`): two real turns over a pty; scrolls 45 rows up to `SCROLL_00` and asserts `!grid.contains("back to live")` **while no new output exists** (the negative arm — without it the gate could pass on "scrolled ⇒ pill"); then sends the second turn, waits for `back to live`, asserts the new marker `PILL_SECOND_ZZZ` is **not** on screen (the view did not yank), then sends `ctrl+End` and asserts `PILL_SECOND_ZZZ` visible **and** the pill gone in one predicate. The gate matches the substring `back to live`; the pill's full wording, glyph and centring are **not** pinned by it | `docs/spec/tui/scrollback.md` §3 — page at `e9d95f57`, its cites @ `a37e8c30` | `crates/jack-cli/tests/tui_pty.rs::gate61_a_jump_to_live_pill_appears_for_output_while_scrolled_up` |
| 2026-11-16 | **The §4 mouse-reporting switch-on is `interactive.rs:252`, not `:253`.** §4 cited `:253` for the write that turns on `1000h`/`1002h`/`1006h`. At this page's anchor `:253` is `out.flush()?;`; the write is on the line **above** it, `:252`. The paired cite, `:271` for the restore, was correct all along — which is what makes this an off-by-one rather than a whole-paragraph drift | **Re-read in the tree at `a37e8c30`**, not inferred: `git show a37e8c30:crates/jack-cli/src/interactive.rs` puts `out.write_all(b"\x1b[?1000h\x1b[?1002h\x1b[?1006h")?;` at `:252` and `out.flush()?;` at `:253`, with the off-write `let _ = out.write_all(b"\x1b[?1006l\x1b[?1002l\x1b[?1000l");` at `:271`. The rest of the page's `path:line` cites were re-verified at the same anchor and resolve (11 checked, 0 blank or past-EOF) | `docs/spec/tui/scrollback.md` §4 | — none: no fixture records a `path:line` |
| 2026-10-27 | **Output arriving during a mouse selection does not move the view.** With a drag held, the selected row is byte-identical before and after the new output, the row's own marker is still at its column, and the new text is never drawn into the pinned frame | `gate62_output_during_a_selection_does_not_move_the_view` (`crates/jack-cli/tests/tui_pty.rs @ a37e8c30`): picks a transcript row in the upper half, presses (button 0), extends the drag 10 cells with the button still down, injects a second turn **mid-drag**, asserts the pill rose, then asserts `after[row_idx] == before[row_idx]`, that the row still contains its `SCROLL_` marker, and that `SEL_SECOND_ZZZ` is absent — i.e. it measures position, content and absence, not just "no panic". Mouse operability rests on `gate17_mouse_reporting_is_the_selection_mode_set`, which asserts the terminal is in mouse-reporting mode first | `docs/spec/tui/scrollback.md` §4 — page at `e9d95f57`, its cites @ `a37e8c30` | `crates/jack-cli/tests/tui_pty.rs::gate62_output_during_a_selection_does_not_move_the_view` |
| 2026-10-27 | **A completed selection copies its text as ONE line via OSC 52, and the footer names the count.** Releasing the drag emits `ESC ] 52 ; c ; <base64> BEL` carrying the selected text with the screen's soft-wrap removed — a line wrapped by the pane comes back joined — and the composer footer shows `copied N chars`. Footer and status rows are not part of the payload | `gate63_a_completed_selection_copies_its_text_with_osc52` (`crates/jack-cli/tests/tui_pty.rs @ a37e8c30`): renders a 179-character whitespace-free token (`COPYTOKEN` + 170 `Q` — the gate's own comment says 175, the literal is 179), **asserts `last > first`** so the two-row soft-wrap actually happened (the join arm cannot pass vacuously), selects exactly its first to last character, and waits for the byte-exact `\x1b]52;c;<base64(token)>\x07`; the helper is itself calibrated against RFC 4648's `Man`→`TWFu` vector; then waits for `copied 179 chars` (the count is asserted as `token.chars().count()`, so the literal follows the token rather than being typed). The selector is `c` (clipboard), not the primary selection | `docs/spec/tui/scrollback.md` §5 — page at `e9d95f57`, its cites @ `a37e8c30` | `crates/jack-cli/tests/tui_pty.rs::gate63_a_completed_selection_copies_its_text_with_osc52` |

**Measured, and which job carries it.** The three gates were executed and passed at `a37e8c30` in
pipeline **p6955** (`ref` `refs/merge-requests/799/head`, `status` `success`, terminal
2026-10-27T23:03:13Z), job **109073 `feature-tui`** (success, 175.048741 s), whose trace prints
`test gate61_a_jump_to_live_pill_appears_for_output_while_scrolled_up ... ok`,
`test gate62_output_during_a_selection_does_not_move_the_view ... ok`,
`test gate63_a_completed_selection_copies_its_text_with_osc52 ... ok`, then
`test result: ok. 77 passed; 0 failed; 4 ignored; 0 measured; 0 filtered out; finished in 82.93s`
and the non-vacuity line `tui_pty: 81 real-pty gates present` against its floor of 20. Job
**109069 `msrv-floor`** (success, 1472.948707 s) runs the same suite and prints the same three `ok`
lines (its own order is 61, 63, 62 — same gates, not a byte-identical log). **The green plain
`test` row on that head is not a witness for these rows:** `109068 test` compiles
`tests/tui_pty.rs` and prints `running 0 tests`, because the target is `#![cfg(feature = "tui")]`
and that job does not enable the feature — so the feature-gated `feature-tui`/`msrv-floor` pair is
what actually carries gate61/62/63. The blindness is the job's, not this file's: 25 of its 31
integration targets print `running 0 tests` on that head, including `background_relay_306`,
`debug_log_292`, `held_session`, `held_sigint_329`, `interactive_startup`, `sage_turn` and
`escape_suite`. The pipeline's only
non-success row is `109066 m8-gate-staleness` (`failed`, `allow_failure: true`), the designed
staleness red; every `allow_failure: false` row on it is green.

**Non-coverage / declared limits.** (1) **The spec page now exists, and the `Spec page` cell names
where each behaviour is described.** `docs/spec/tui/scrollback.md` (blob `baff639b`, on main at
`e9d95f57`) covers the pill at §3, the freeze at §4 and copy-on-release at §5, declares its own
`path:line` cites at `a37e8c30`, and carries its residual limits in §7. Until that page landed the
cell read `—` by measurement — a recorded absence, never an omitted cell. The page adds a
description, not a witness: these rows are still measured by the three pty gates alone, and the
neighbouring pages still say nothing about them — `docs/spec/tui/interactive.md` covers the
session/composer/keys and not scrollback, selection or copy;
`docs/spec/tui/tool-result-truncation.md` covers the fold rendering, not the scroll view; and
`docs/TUI_ARCHITECTURE_SPEC.md` mentions a transcript scrollback view at :606 but not the pill, the
freeze, or copy-on-select.
(2) **The system-clipboard fallback is not
covered.** The issue asks for OSC 52 *"falling back to the system clipboard tool if present"*; the
gate asserts only the OSC 52 path, so the fallback is **implemented but unwitnessed**:
`copy_to_clipboard` (`crates/jack-tui/src/tui.rs:1020 @ a37e8c30`) writes OSC 52 only when stdout is
a tty, then — when `DISPLAY` or `WAYLAND_DISPLAY` is set — pipes the same text into the first of
`wl-copy` / `xclip -selection clipboard` / `xsel --clipboard --input` found on `PATH` by
`clipboard_tool` (`crates/jack-tui/src/tui.rs:2702 @ a37e8c30`), best-effort in a spawned thread.
**Two conditions must both hold** before any tool runs — a display (`DISPLAY`/`WAYLAND_DISPLAY`) and
a tool on `PATH` — and a bare pty session has neither; the child's stdout/stderr go to
`Stdio::null()` and its exit status is dropped (`let _ = child.wait()`), so a failing tool is
unobservable by construction. `clipboard_tool` has exactly **two** references in the tree at this rev
— the call site (`:1031`) and its definition (`:2702`) — and **none in any test**. So this row
claims nothing about the path, and **no system-clipboard fallback is claimed anywhere in this
file**. (3) **The pill's wording is not pinned.** Both pill gates match the
substring `back to live`; a rewording that keeps that substring passes. (4) **Selection is
mouse-primary only:** no gate drives keyboard selection or a selection that starts below the fold.
(5) The copy payload's length and the footer count are asserted for a 179-character ASCII token;
multi-byte characters and a selection spanning non-adjacent rows are not exercised.
