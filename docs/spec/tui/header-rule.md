# Spec: no title fuses into a rule (#295/U5)

**Area:** `area::tui` · **Issue:** #295 (row U5) · **Status:** Jack design, witnessed by a committed
160×40 grid, a CI grid check, a renderer unit, and an executed six-row pty gate
**Observed build:** — none. The reference CLI was not launched for this row; every claim is an
observation of Jack's own renderer, its layout, or a recorded grid.
**Anchor:** every `path:line` is declared at **`091df005`** (`origin/main` when this page was written).
**Companion pages:** `transcript-repaint.md` (how the transcript pane is painted),
`interactive.md` (the frame inventory).

> Clean-room reference material. No reference source was read and no reference binary was run.

---

## 1. The rule the row removes

The pre-fix shape was `jack──────…`: the transcript's own **top border** carried the session title,
so the title and a rule occupied **one row**. A reader saw a frame around the conversation instead of
the conversation.

The apparatus was **removed, not merely left unused**: `e194320c` (*fix(#295/U5): drop the transcript
frame, not just its title*) deleted the top-bordered `Block` after the title itself went in the
preceding U5 commit. Deleting the title alone would have left a bare rule where the fused row had
been — the same defect one row cleaner.

## 2. The header has its own row

The session header is its own one-row `Paragraph` in its own layout chunk: the spans are built at
`crates/jack-tui/src/tui.rs:4531-4540` and rendered at `:4541`. `chunks[1]` is `Constraint::Length(1)`
— exactly one row, never shared with a rule (`:4487`, layout `:4486-4496`).

The `folded` count is appended to the same spans only in `View::Main` (`:4527-4530`, `:4535-4539`): an
agent view draws its own header, so appending the lead's fold count there would attribute one
thread's fold to another (#346).

## 3. The transcript is frameless

The transcript chunk is painted by `paint_transcript_pane`
(`tui.rs:5036-5041`, called at `:4667`), whose whole body is `Clear` plus a `Paragraph` with
**no** `.block(...)`. With no block there is no border, and with no border there is no surface for a
title to fuse into.

That is why the fix is structural rather than cosmetic: the fusion was a property of the block, so
removing the block removes the class. The `ctrl+o` full-screen view paints the same way.

## 4. The layout keeps exactly two rules

The vertical layout (`tui.rs:4486-4496`) allocates `Constraint::Length(1)` for a rule **above** the
composer (`:4490`) and `Constraint::Length(1)` for a rule **below** it (`:4493`). Two rules, one on
each side of the composer — no third rule above the transcript, which is where the fused one lived.

## 5. Every remaining `.title(` belongs to a named panel

The surviving titled borders are panels, and none receives the session header
(`crates/jack-tui/src/tui.rs`):

| `.title(` site | what it labels |
|---|---|
| `:4269` | the `transcript` view |
| `:4331` | the card pager (`{} · output`) |
| `:4385` | `task list · {n}` |
| `:4435` | `background tasks · {n}` |
| `:5063` | a centered overlay (shared shape) |
| `:5170` | a centered overlay (shared shape) |

The last two are the shared overlay helpers — the permission dialog, the rewind picker, `/model`, the
mode-confirm and `AskUserQuestion` — so the inventory is finite and each entry is a named panel.

## 6. What is graded, and where

**The settled half, over a committed grid.**
`conformance/tools/tui_parity_gate.py::check_header_not_fused` (`:1524`) judges
`conformance/fixtures/tui/capture-160x40-u1/007-main-ga31ae1e4/` — the U1 chain, post-tip, reused
deliberately rather than adding a capture chain. It judges **three independent properties**, each with
its own message, so a failure names the shape that actually appeared:

1. a header row carrying rule glyphs — the fused row itself;
2. a rule row carrying header text — the same defect from the border's side;
3. a rule row **directly beneath** the header — the border replaced the blank gap, i.e. the fusion one
   row early even where the glyphs have not yet met.

**A grid with no header is REFUSED rather than passed** (`:1540-1542`): a capture that never drew the
header cannot witness U5, and a vacuous `True` would read as evidence. The rule is applied to the same
RAW `submit.raw.txt` the U1 and U4 witnesses already load, so one sidecar feeds three rules.

**At the pty seam, for the layout case that matters.**
`crates/jack-cli/tests/tui_pty.rs::gate101_a_header_never_fuses_into_a_rule_on_a_six_row_frame`
(`:13996`) draws the shipped binary at **six rows** and re-asserts all three properties. Six is the
floor, not an arbitrary choice: the fusion was a layout property, so a short terminal is precisely
where a header and a rule could be pushed together — and every capture is 40 rows, so no grid can
reach it.

## 7. Non-coverage

1. **The `ctrl+o` full-screen view and the dialogs are not in any grid.** Every slice capture runs the
   scripted transcript, so the surviving titled borders of §5 are covered by their widget tests
   (`toggling_the_transcript_screen_swaps_the_frame`, `both_overlay_close_hints_follow_the_live_binding`)
   and by the `.title(` inventory — not by a pty grid.
2. **A one-row window is still not exercised, and now cannot be.** The shortest *assertable* frame is
   six rows, so §6's gate is the floor of what can be witnessed rather than a sample of a range.
3. **Colour and styling are not carried.** A pty grid is monochrome, so the header's hint token is
   invisible here; only the words and the glyphs are judged.
4. **No compile or test run was performed on this host (#412).** The named check and gate are the
   specification; their CI status is the evidence.
