# Provenance — tui — #785 a framed list code block keeps both lines

Observation-backed provenance for issue #785's still-open shape. #785's own defect (an unframed
list code block lost its last character and the line after it) was fixed in #787 by `leading_chrome`
and is already green on main. #790 then framed every fence. This record covers the combination the
issue produces and neither of those two covered: a block that is BOTH inside a list AND framed.
Append-only, one row per behavior.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-22 | A drag-copy over a list code block that is also framed yields the block's own two lines — the last character kept, a newline between them, and no gutter, list indent, frame bar, `[copy]` label or pad cell in the text. `leading_chrome` already covers it: it takes the whole leading run of spaces and `│` and counts it as chrome only when a bar is in it, so the frame's opening rule rides the same path as the answer gutter it was written for, and `join_rows` strips the closing rule. No production change was needed; the test is a guard on the shape | rendered the issue's shape (a numbered item over a two-line fence) in a 140-column `TestBackend` and asserted the frame really drew (`[copy]`, two `│`) before copying, so the test cannot silently re-cover the unframed case. Both releases tried — on the last character and past it onto the pad — both GREEN on `bfbcfc120` with `--features tui` on the Jetson: `test result: ok. 3 passed; 0 failed; 597 filtered out`. That it binds to the fix was shown by neutering `leading_chrome` to return 0 on the same tree, which reddens it on the continuation row (`left: "…\n│ │       /opt/homebrew/…"`) and restoring it greens it again | — | — |

## Notes on the test itself

Two traps this test hit and pins down for the next author:

- **Columns are char indices into the RAW cell vector.** Searching the collected `String` returns
  *byte* offsets, and each `│` is 3 bytes, so `find` reported column 14 for text at cell 10 and the
  drag started 4 cells into the line, silently copying ` -fsSL …` — a self-inflicted RED that looked
  exactly like the product defect. A `CELL_CONTINUATION` cell still holds a screen column, so it is
  kept in the index rather than filtered out.
- **The frame must be asserted present before the copy is checked**, or a later render change could
  drop the frame and the test would keep passing while proving only what #787 already proved.
