# 788 gaps — scrollback numbering collapsed, and the OSC 52 wrapper proven against ESC/BEL

**Provenance class: `observed` — Jack's own tree, no reference behaviour claimed.**

## Observation

Two of the acceptance points in #788 are not covered by the shipped implementation (`8b2d24646`).

**(a) Scrollback.** The issue requires the control to work "in scrollback, not just for the last
answer". `copy_code_block` resolves a copy **by number** against `code_blocks`, but the frame numbered
its blocks `blocks.len() + 1` — restarting at 1 in every answer (`render_markdown_blocks`). Two answers
in the transcript therefore both carry `[1]`, and the resolve `find(|b| b.number == 1)` takes the
FIRST match: a click (or a typed `1`) on the newest block copies the OLDEST one. Everything but the
oldest answer was unreachable, and the wrong text landed on the clipboard silently.

The stored `start`/`len` were already absolute, transcript-space values, so only the NUMBER was
collapsed — the rows were never the problem.

**(b) OSC 52 escape safety.** The issue says #559's payload rules apply unchanged: block content must
not inject an escape. `osc52` base64s the bytes, so this ought to hold — but nothing asserted it, and
the interesting case is a block whose own text *contains* an ESC (`\033`) or BEL (`\007`), exactly
what a shell snippet pastes. If the encoding were ever dropped or applied to the drawn rows rather
than the source, the block could terminate the sequence early and write the terminal.

## The fix

- `render_markdown_blocks` takes a `base` and numbers `base + blocks.len() + 1`; the caller passes
  the count of blocks already registered ABOVE the message being rendered (`b.start < start`). That
  base is stable while the message streams, so a re-rendered delta keeps its numbers instead of
  renumbering on every token.
- `RenderedBlock` carries its `number` through to registration, which no longer re-derives it with
  `enumerate()`.
- `pending_block_copy` now stores the highest number rather than the block count: `take_block_digit`
  compares against it to decide whether a typed digit can still be a prefix, and the two diverge once
  an early block is dropped. The picker prompt names the same maximum.
- `hoist`/`hoist_paged` translate `code_blocks` starts with every other row anchor. They were
  untranslated, so a page of scrollback landing above a registered block left its `start` stale and
  the next rewrite's `retain(start < from)` could keep or drop the wrong rows.

## Evidence

| Date | What was observed | Where | Files | How verified |
|---|---|---|---|---|
| 2026-12-22 | Two answers each carrying one block registered as `[1, 1]`; the newest block was unresolvable by number and `[1]` found the oldest | `render_markdown_blocks`, `copy_code_block` | `crates/jack-tui/src/tui.rs` | the RED run below: `left: [1, 1]  right: [1, 2]` |
| 2026-12-22 | The OSC 52 wrapper is `ESC ] 52 ; c ; <b64> BEL`, and the encoding of the payload is the only thing keeping a body's own ESC/BEL from closing it early | `osc52`, `base64_encode` | `crates/jack-tui/src/tui.rs` | read of both; the mutation below proves the test fails without the encoding |
| 2026-12-22 | `hoist`/`hoist_paged` shifted every other row anchor (thinking blocks, tool runs, notices, assistant/thinking starts) but not `code_blocks` | `hoist`, `hoist_paged` | `crates/jack-tui/src/tui.rs` | read of both loops |
| 2026-12-22 | The two shipped acceptance gates still pass on transcript-wide numbers, so the change did not break the click or the chord | `gate788_the_copy_label_…`, `gate789_the_chord_…` | `crates/jack-cli/tests/tui_pty.rs` | `cargo test -p jack-cli --features tui --test tui_pty -- gate788 gate789` → `2 passed` |

## Gates

`a_second_answers_block_gets_its_own_number_and_copies_its_own_source_788` — two answers, each one
fenced block; asserts the registered numbers are `[1, 2]` and that block 1 still resolves and copies,
at the row level where the numbering is decided.

`an_esc_or_bel_in_the_block_cannot_break_out_of_the_osc52_wrapper_788` — an `osc52` call over a body
containing a literal `\033…\007`; asserts the prefix and the single terminating BEL, that the interior
is Base64 only, that exactly one ESC and one BEL exist in the whole sequence, and that the interior
decodes back to the source.

## RED/GREEN

```
RED   (numbers restart per message)
test ...a_second_answers_block_gets_its_own_number... FAILED
  left: [1, 1]   right: [1, 2]
test result: FAILED. 1 passed; 1 failed
GREEN test result: ok. 2 passed; 0 failed
```

The OSC 52 test is GREEN in both phases because it PROVES an existing property rather than fixing one;
it was given teeth separately by replacing `base64_encode(text.as_bytes())` with `text.to_owned()`:

```
MUTATED: OSC 52 payload is raw text, not base64
RED   test result: FAILED. 0 passed; 1 failed
GREEN test result: ok. 1 passed; 0 failed
```
