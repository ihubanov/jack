# Spec: transcript pane repaint — no cell survives a shrinking row (#395)

**Area:** `area::tui` · **Issue:** #395 · **Status:** contract + guard. The reported artifact was
**not reproduced** in this lane; the render model below is measured against the pinned dependency,
and the fix is defense-in-depth. See §4.
**Companion pages:** `T-44-transcript-screen.md` (the full-screen scrollback view), `scrollback.md`
(the windowed viewport this pane draws).

**Observed** (dogfood lane J2, 2026-10-30 09:27Z, from a pane read): rows printed after a
`[note] read budget reached` line were overdrawn with leftovers of the previous line — `state:
budgope`, a result line ending `resultsult`. Expected: every row repaints cleanly; no characters
from an earlier row remain.

---

## 1. The contract

**Every cell of the transcript pane belongs to the current frame.** If the current frame's row at
a column has no grapheme, that cell is blank — never a character left by a previous row.

## 2. How the pane is drawn

- The transcript body is a `Paragraph` over the windowed rows (`tui.rs`, `draw`): only the logical
  lines the viewport shows are handed to it, with a row scroll into the first line.
- **The pane region is cleared before the body is painted** — `f.render_widget(Clear, chunks[2])`
  immediately before the `Paragraph`. `Clear` resets every cell of the rect to the default blank
  (pinned `ratatui` `widgets/clear.rs`, `WidgetRef::render_ref`).
- The pane's only other writers within a frame are the jump-to-live pill and the slash-command
  dropdown; both already `Clear` their own rect first (`tui.rs`), and the mouse-selection pass only
  changes cell STYLE, never the symbol.

## 3. What the pinned renderer does (measured, not assumed)

Read from the pinned `ratatui` 0.29.0 in the cargo registry (a dependency, not a reference product
source):

- `Terminal::try_draw` renders into the current buffer and flushes a DIFF against the previous
  buffer, then calls `swap_buffers`, which **resets the buffer that becomes current** for the next
  frame (`terminal/terminal.rs`, `swap_buffers`: `buffers[1-current].reset(); current = 1-current`).
- `Paragraph::render_text` writes only the graphemes of each wrapped line (`widgets/paragraph.rs`).

Consequence: on the stock `Terminal`, each frame's render buffer **starts blank**, so a cell that
the current frame does not paint is blank and the diff emits a space over the previous content. The
cross-frame "stale cell" hypothesis is therefore **not a property of the stock backend** — see §4.

The `Clear` before painting then costs nothing on that backend and guarantees the invariant on any
render path that reuses a buffer without resetting.

## 4. Not reproduced / not established here

- **The live artifact was not reproduced.** No capture of the `state: budgope` / `…resultsult` frame
  exists in the tree; the report is a pane read. The exact terminal, locale, and pane width are not
  recorded, and the artifact is consistent with a *physical* width desync (ambiguous-width glyphs
  counted 1 by the buffer model and 2 by the terminal, or vice versa), which a `TestBackend` at a
  fixed cell grid cannot exercise.
- **The cross-frame stale-buffer reading is FALSIFIED for the stock backend** by §3. Treating the
  `Clear` as the root-cause fix would be a claim this lane did not measure.
- **The regression test** (`a_shrunk_transcript_row_leaves_no_stale_cells`) pins the invariant "a
  shrunk row leaves no tail of the longer previous row" against the real `TestBackend` frame. On the
  stock backend it is a **guard** — a renderer that does not clear would fail it, but `Terminal`'s
  reset means the pre-fix tree also passes it. Whether it fails on the pre-fix commit is
  **UNMEASURED** until a backend that does not reset, or a live pane capture, is available.

A real reproduction (a herdr/tmux capture of the bytes, or the locale/terminal under which the
merge occurs) is the next measurement, not this change.
