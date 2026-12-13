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
