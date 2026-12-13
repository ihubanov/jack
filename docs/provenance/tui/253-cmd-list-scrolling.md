# Provenance — tui — #253 the slash menu must scroll, and every row must say what it does

**The observation.** Operator, twice, on issue #253. First: with the list open, typing `/` and
pressing Down past the last visible row moved the highlight off the bottom of the screen — the
selection kept working but could no longer be seen. Second: *no command in the `/` list says what it
is for or how to use it.*

**The mechanism.** `TuiUi::render` (the completion-overlay block, `crates/jack-tui/src/tui.rs`)
sliced `matches.iter().take(h)`: no offset at all. `h` was the whole band, so once the registry
outgrew the band the drawn rows were always the FIRST `h` and the cursor walked out of them.
`MenuKey` carried only `Up`/`Down`/`Accept`/`Complete`/`Dismiss`, so there was no way to move by a
screenful or to reach either end; the selection clamp in `slash_select` bounded the index but
nothing bounded the window. The registry's `Command` rows already carried a `description`, which the
overlay never drew — the text existed and the render ignored it.

**What changed.**

1. **One viewport rule** (`crates/jack-tui/src/viewport.rs`, new). `window_expanded` returns the
   row band from the current selection, the previous offset and the highlighted row's HEIGHT, with
   the above/below hints derived from the same slice. The highlighted row expands, so it is
   measured in real rows — counting it as one line would clip the very text the expansion exists to
   show — and the expansion is capped at a third of the band so a short terminal never loses the
   list to it.
2. **Lazy expansion.** Rows draw the command and its description dimmed beside it, truncated to a
   column; only the HIGHLIGHTED row unfolds into its full description and usage, and the rows under
   it shift down. The expansion is built before the window is chosen, because its height is an
   input to it.
3. **Jump keys.** `MenuKey` gains `PageUp`/`PageDown`/`First`/`Last`, bound to PgUp/PgDn and
   Home/End in `crates/jack-cli/src/interactive.rs`. The open menu takes all four before the
   transcript's own scroll, so the keys move the list the operator is reading. The page size is
   read back from the last painted band (`slash_menu_page`), not guessed.
4. **`/help <command>`** answers from the same registry row — usage, then description — and a bare
   `/help` lists each command with its usage. The `advertised_commands` parser now takes only the
   first token of an entry, since a usage entry is `/name <args>`.
5. **A registry gate** (`every_command_is_described_and_every_arg_taker_has_a_usage`) keeps a new
   command from shipping as a bare name, and enforces the pairing in BOTH directions.

**Failing-first.** `gate253a_the_menu_scrolls_to_keep_the_highlight_visible` presses Down 40 times
against a 20-row frame and asserts the last command (`/links`) is drawn with an above-hint;
pre-change the drawn rows never move, so the highlight leaves the screen.
`gate253b_the_highlighted_row_expands_and_collapses_on_move_away` and
`gate253c_every_row_carries_a_description_and_a_new_filter_expands_its_first_match` pin the text.

**Two reds this round, both caught by the check rather than by review.** Neither is a test
adjustment — each was a real defect:

1. **gate254 caught a clipped expansion.** The render set the overlay's `Rect.height` to the
   number of MATCHES in the window, but the highlighted row also emits its expansion lines, and
   ratatui drops whatever overflows the rect bottom. The result was the exact inverse of the
   feature: on a short terminal the row showed its name and its one-line summary, and the usage
   line that only exists for the selected row was the part cut off. The area is now sized in
   VISUAL LINES — match rows plus `fitted`, plus the above/below hints — so what the expansion
   adds is inside the rect it is drawn into.
2. **clippy `needless_range_loop`** on `for i in start..end`, indexing `matches` only to read it.
   Now `matches.iter().enumerate().take(end).skip(start)`; `i` still comes from the iterator, since
   the selection comparison needs the absolute index rather than the window-relative one.

Note that the first red was invisible in the initial report: the job printed one failing name and
no text, and the repro that showed the screen had to be run before the shape of the bug was
knowable — the row WAS drawn, so "the dropdown is closed" was the obvious and wrong reading.

**The third red, and the deepest — the row budget was in the wrong unit.**

`window_expanded` computed `total = 1 + sel_fitted + others` with `others = height - (1 +
sel_fitted)`, so `total` collapsed to exactly `height`, and `window()` was handed the whole band
as though it were a count of rows. The expansion lines were therefore ADDED to a full band rather
than taken out of it. At the end of the list that meant 19 rows + 6 expansion lines + a hint into
a 19-line band: the excess fell off the bottom of the rect, so scrolling to the end lost exactly
the row the operator had scrolled to reach. The budget is now `height - sel_fitted - 2`, i.e. ROWS,
with the two hint lines reserved too, since `above` and `below` can both hold at once.

**The gate was also over-fitted to one build.** It pressed a fixed 40 times and demanded the
literal command `/links`. The command set differs by feature flags — CI carries more registry
entries than a `--features tui` build — so 40 presses only just overshot locally and stopped in the
middle on CI, where `/links` need not be last. It now presses until the list stops moving (hard cap
120) and asserts the property rather than a name: the selection is on the last row, and because the
SELECTED row is the one that expands, an expansion line being drawn is the proof it is on screen.
The below-hint must be absent (nothing more is hidden) and the list must still hold at least three
rows rather than `visible - 2`, which had ignored the expansion's legitimate cost.

**gate253's review of the fix found a second, deeper bug in the viewport budget.** The run at CI's
size scrolled only a few rows and stopped with the selection still mid-list and `↓ 17 more` under
it. Two separate causes, one in the code and one in the gate:

- `window_expanded` built `total = height` and handed that to `window()` as if lines were rows, so
  at the end of the list it returned a FULL band of rows *and* the expansion lines on top — 19 rows
  plus 6 expansion lines plus a hint in a 19-line band. The overflow fell off the bottom and took
  the last rows with it, so scrolling to the end lost the very row it was scrolled to reach. The row
  budget is now the band minus the fitted expansion minus two hint lines.
- The gate's walk compared `menu_rows()` between presses to decide when it had reached the end.
  Those rows only change when the window SCROLLS, so moving the highlight inside the visible band
  looks like a stall and the walk stopped ~2 presses in. It now presses while a below-hint is on
  screen, which is exactly the end condition and is independent of how many commands the build
  carries — CI's set differs from a `--features tui` one, so the old fixed 40 presses was fitted to
  the local list.

The gate also could not have passed at any point: it asserted a `    /` expansion line through
`menu_rows()`, which filters to two-space `  /` prefixes, so expansion lines (four spaces) were
never in `rows`. That assertion now reads `grid_text` directly. `menu_rows`' docstring is corrected
to say expansion lines are excluded on purpose and why.
