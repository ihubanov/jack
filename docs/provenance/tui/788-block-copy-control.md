# 788 — a framed code block could be copied by drag but its payload was the drawn row, not the source

**Provenance class: `observed` — Jack's own tree, no reference behaviour claimed.**

## Observation

Before the frame, a fenced block was drawn as bare indented rows (`CODE_INDENT` and nothing else,
`render_markdown_blocks`). The only way to copy one was a **drag over the cells**, and
`selection_text` returned exactly what was on screen — after #785's mapping fix, that is the block's
own two lines with the closing quote kept and the indent and pad stripped. On an unframed block the
drawn cells and the fence source are the same bytes, so a screen copy was a source copy by
construction.

Framing the block (`#788`) breaks that equality. The frame draws a top rule, a bottom rule and a `│`
cell on every body row (`FRAME_SIDE`, `frame_code_block`). A drag still copies correctly because
#785's mapping strips the gutter — but three things the frame adds are outside the block's line
range and cannot be a drag:

1. the `[copy]` control itself, which must be *clickable* (a press on it must not start a selection);
2. the top and bottom rules, which a drag from above or below picks up;
3. on a terminal with no mouse, any way at all to reach the block — the transcript has no keyboard
   text selection.

So the block needs a **source payload it can hand to `copy_to_clipboard` directly**, captured where
the fence is parsed rather than recovered from the cells. The drawn row and the source differ in
exactly the ways the payload must survive: the gutter, the rules and the pad are chrome; the fence's
trailing empty line (a fence whose body ends in a newline) is source and the drawn rows only show it
as pad.

## The fix

- `RenderedBlock` gains `source` and its byte range (`rows`, `top`), filled at the fence arm of
  `render_markdown_blocks` with `format!("{body}\n")` — the fence's own lines plus a terminating
  newline, so a paste re-creates the file instead of gluing text onto its last line. An empty body
  stores an empty string rather than a bare newline.
- `copy_code_block(n)` copies that stored `source` through the existing OSC 52 path (#559), and
  `copyable_blocks()` lists the blocks with their language for the picker.
- The frame publishes one `CopyLabel` per block (`copy_labels`), refreshed from the spans the last
  frame **actually drew** — the same measure-the-row-you-draw rule the `run:` chip uses (#913), so a
  rule the width clipped sheds its label instead of leaving a click target with nothing under it. The
  mouse `Down` arm hit-tests a label before the row/selection logic and returns, so a press on
  `[copy]` is a click.
- The keyboard path: `ctrl+shift+c` (`ComposerKey::CopySource`, the #550 chord) calls
  `begin_block_copy()` first, and only falls through to the whole-answer copy when the frame holds no
  block — so the chord is never dead while an answer exists. It answers with a `copy which code
  block? 1-N (esc cancels)` prompt, and the following digit chooses. `block_copy_pending()` keeps the
  digits out of the composer while the picker is open.
- `ctrl+shift+c` is a SHIFTED chord deliberately: a legacy terminal reports it as a bare `0x03`, so on
  such a terminal the binding simply never matches and `Ctrl-C` keeps its interrupt meaning — the
  chord can never steal the policy key.

## Evidence

| Date | What was observed | Where | Files | How verified |
|---|---|---|---|---|
| 2026-12-22 | A framed block's drawn cells and its fence source differ: `│` on every body row, a rule above and below, pad at the right, and the source's trailing newline only ever drawn as pad | `frame_code_block`, `render_markdown_blocks` | `crates/jack-tui/src/tui.rs` | read of both; the difference is why the payload is stored at parse time |
| 2026-12-22 | `selection_text` is not a usable source for a whole block: it takes the cells between two view points and knows nothing outside the block's line range | `selection_text` | `crates/jack-tui/src/tui.rs` | read of the function |
| 2026-12-22 | The label click and the chord are two independent routes to the SAME stored `source`, so the byte-for-byte assertion covers the renderer once for both | `gate788_the_copy_label_…`, `gate789_the_chord_…` | `crates/jack-cli/tests/tui_pty.rs` | the two gates below assert `copied == GATE788_BODY` |
| 2026-12-22 | Naming all six #788 functions `gate788_*` made `source_gate_numbers_are_unique` RED: the scan takes the digits after `fn gate`, so the four helpers collapsed onto 788 with the two real gates (`[("788", [six names])]` in the panic). The helpers must NOT carry a gate number — they are now `copy_block_reply`, `copy_block_boot`, `copy_label_cell`, `await_copy_text` — and the first gate stays `gate788`, so the second had to move out to the free `gate789` | `source_gate_numbers_are_unique` | `crates/jack-cli/tests/tui_pty.rs` | the CI `feature-tui` job failed on it at `714ea2e9d` with all 265 other rows green |
| 2026-12-22 | `tui_pty.rs` is `#![cfg(all(feature = "tui", unix))]`, so a bare `cargo test --test tui_pty <filter>` compiles the file and runs **0 tests** — a green `0 passed` on the take-1 run was vacuous until `--features tui` was added | `crates/jack-cli/Cargo.toml` (`tui` feature), head of `tui_pty.rs` | `crates/jack-cli/tests/tui_pty.rs` | the take-1 run printed `running 0 tests`; take 2 adds the flag and runs both gates |
| 2026-12-22 | The frame broke the #785 drag path in TWO places, so "#785's mapping strips the gutter" above is only true once this row's work lands: (1) `leading_chrome` assumed the bar was cell 0, but a list body row draws the list's indent FIRST and the frame bar after it (`│       /opt/…`), so the bar survived the copy; (2) the trailing strip keyed on the release column reaching `cells.len()`, but a release ON the last character leaves the closing bar and its pad *after* the copy end, so the bar survived at the right edge too | `leading_chrome`, the `ends_row` tail strip in `join_rows` | `crates/jack-tui/src/tui.rs` | the #785 row failed with a leading AND trailing `│` (`left: "…\n│       /opt/… tailscale │"`); take 5 fixes both and the row passes |
| 2026-12-22 | The frame also moved the body line for `a_fenced_code_body_is_highlighted_against_the_active_theme`: it read `render_markdown(..).first()`/`[0]`, which is now the frame's own top rule, so the `let` span was no longer found | `a_fenced_code_body_is_highlighted_against_the_active_theme` | `crates/jack-tui/src/tui.rs` | the row FAILED once the frame was drawn; taking `get(1)`/`alt[1]` passes it again |

## Gates

`gate788_the_copy_label_copies_the_fenced_source_byte_for_byte` — boots a reply whose only block is a
fenced `sh` script, finds the drawn `[copy]` cell **in chars** (a frame row is all `─`, multi-byte, so
a byte offset is the wrong column), presses and releases there, and asserts the OSC 52 payload equals
the fence source byte for byte.

`gate789_the_chord_then_the_number_copies_the_same_bytes` — same boot, sends `ctrl+shift+c` as the
`99;6` CSI-u sequence, asserts the picker prompt is drawn, sends `1`, and asserts the same payload.

Both assert the whole string rather than a substring, so the gutter, the rules and a lost trailing
newline all fail.
