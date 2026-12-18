# Spec: the answer block — a `[jack]` header and a gutter the tool rows never share (#295/U8)

**Area:** `area::tui` · **Issue:** #295 (row U8) · **Status:** Jack design, witnessed by renderer
tests and four committed 160×40 captures (no reference observation for this row)
**Observed build:** — none. The reference's shape (`jack ▸` for the final answer) is the issue's own
report (#295 U8); the reference CLI was not launched to pin this row, so every string below is
Jack's own.
**Anchor:** every `path:line` is declared at **`363db364`** (`origin/main` when this page was written).
**Companion pages:** `transcript-repaint.md` (row hygiene shared with every transcript row),
`tool-result-truncation.md` (the tool fold, whose `ROW_WRAP` the answer borrows),
`task-list.md` (the other full-frame view).

> Clean-room reference material. No reference source was read and no reference binary was run; every
> claim below is an observation of Jack's own renderer, its own tests, or a recorded pty grid.

---

## 1. The defect this row removes

At `fe5e84aa`, `render_assistant` prefixed only the **first** line of the reply and left every
continuation at column 0. A multi-line answer therefore shared its left edge with tool activity, so
the thing the operator came for carried no more weight than the machinery around it. The fix is not
a bolder glyph; it is a **different left edge**.

## 2. The two shapes, and the separation between them

An answer is drawn as a block with two marks:

| | shape | left edge |
|---|---|---|
| the answer | `[jack] HH:MM:SSZ` header, then every body row behind `│ ` | the gutter |
| a tool call | `$ <command>` / `» read …` / `⌕ grep …` | column 0 |

`JACK_LABEL` is `"[jack]"` (`crates/jack-tui/src/tui.rs:65`) and `JACK_GUTTER` is `"│ "` — U+2502 and
a space, two cells (`:78`). The header carries the clock (`[jack] 00:00:00Z`), read **once** per block
so a streaming reply does not tick its header on every delta (`:2700`, `header_clock` at `:5864`).

**Every** body row carries the gutter, not just the first (`:2726-2733`): a continuation hangs under
the same lead-in instead of restarting at column 0, which is the whole property this row exists to
establish. The tool badge stays flush at column 0 (`crates/jack-tui/src/tool_render.rs:840`), so the
two shapes cannot be confused at a glance.

**Two renderers apply it, not one.** `TuiUi::render_assistant` (`tui.rs:2666`) and the agent view's
`render_assistant` (`:387`) both emit the label + gutter shape, so a sub-agent's reply is drawn like
the main transcript's rather than in a second, quieter style.

### 2.1 A blank line keeps its bar

A paragraph break is a **bar with no text after it**, not a hole in the mark (`:2721-2725`). The row
carries the gutter span and no whitespace-only *text* span, so a drag-select copies a bar rather than
a run of trailing spaces — the #173 rule, which this one mark deliberately supersedes for itself
(the gutter *is* copied; it is the only mark that is).

### 2.2 Folding hangs under the same bar

A reply row past the row budget is folded, and each fold is prefixed with the same gutter
(`:2781-2785`), using `fold_answer_spans` (`:6582`). Up to **#584** the budget was the bare
`tool_render::ROW_WRAP` = **96** (`crates/jack-tui/src/tool_render.rs:45`) and the fold cut at
exactly that column. Both are now different, and the two defects were independently visible:

- **The budget is the pane's content width, not the constant.** `TuiUi::answer_fold_budget`
  (`:4167`) returns `min(ROW_WRAP, answer_width - JACK_GUTTER_WIDTH)` (`:82`), clamped to `ROW_WRAP`
  — 96 at a 160-column pane, **78** at an 80-column one. `answer_width` is recorded once per frame
  by `note_answer_width` (`:4182`, called from the draw path at `:4645`). The narrow pane is the
  case the constant could not serve: a 96-cell fold row does not fit an 80-column window, so
  `Paragraph` soft-wrapped it again and cut the word at column 80 regardless — the very branch the
  fold exists to remove.

  **#549 splits the cap in two.** It is a READING preference for prose, not a law for a grid: a
  markdown **table** is laid out at the PANE's content width by `TuiUi::answer_layout_width`
  (the raw `answer_width - JACK_GUTTER_WIDTH`, falling back to `ROW_WRAP` before the first frame),
  and a table row is then EXEMPT from the prose fold (`is_table_row`, both a leading and a trailing
  box-drawing glyph required, so a blockquote's single `│` lead-in stays prose). Fitting a 120-cell
  grid to a 96-cell prose measure squeezed its columns into 3-line fragments while the right third
  of a wide terminal sat empty. An operator can lift the prose cap too with
  `JACK_TUI_READING_WIDTH=full` (or `0`); unset keeps the `ROW_WRAP` cap the committed tui-parity
  captures are recorded at.
- **The break lands on whitespace, not on the column.** The fold scans back from the budget for the
  last whitespace run and ends the row there; the next row opens past that run, so no continuation
  starts on the space the break consumed. Only a token wider than the whole budget has no boundary
  to break at, and that one is hard-split at the budget — a machine token has no words to respect,
  and the copy path must be able to reassemble it (#343). The spans are flattened to one
  `(char, style)` stream before the scan, so a span boundary cannot decide a break and styling
  cannot move one.

A **#584** fold therefore also records *which kind of break* produced each row — `FoldKind::Line`,
`Word` or `Hard` (`:709`, `:713`, `:716`, `:720`) — carried alongside the grid and read by the copy
path at `join_rows` (`:5609`): a word break rejoins with exactly one space (`:5658`), a hard break
with nothing (`:5657`). Getting that wrong welds `column zero.` onto `ing` on a drag-select.

The renderer still records which rows are fold continuations in lockstep with the grid
(`fold_rows`, `:762`; resized to the transcript's length at `:2798`), written in the same place and
to the same length as the transcript, so the two tables cannot drift. That bookkeeping is what lets
the answer be re-rendered in place while streaming without mistaking a wrapped continuation for a
new logical line.

**A continuation still hangs under the gutter.** The first row keeps its own leading indent; a
folded continuation never does (`:6564-6566`), and the caller prefixes the gutter to every row, so
nothing the fold produces starts at column 0.

## 3. What is graded, and where

- `crates/jack-tui/src/tui.rs::tests::the_answer_hangs_off_its_gutter_while_tool_rows_start_at_column_zero`
  (`:10817`) — drives a reply with **interior newlines** and a `Bash` call, then asserts: the first
  answer row starts with `JACK_GUTTER`, the **second** does too, a `[jack]` header exists, the tool
  row starts with `$ `, and — the negative arms, which are the point — the tool row does **not**
  start with the gutter and the answer row does **not** start with `$ `. A renderer that indented
  both would satisfy the presence asserts while destroying the separation, so both directions are
  red-tested.
- The same test asserts no transcript row has a whitespace-only span, pinning §2.1.

Two 160×40 captures speak for this row at real width:

- `conformance/fixtures/tui/capture-160x40-u8/003-main-gca393239/` — `--mock-reply long`
  (pipeline 9999, job 232048, main `ca393239`): a **211-character** reply against a 96-cell budget, so
  it occupies three `│ ` rows and each continuation hangs under the bar.
- `conformance/fixtures/tui/capture-160x40-u8-lines/006-main-g135ccc6c/` — `--mock-reply lines`
  (pipeline 10095, job 236967, `135ccc6c`): `MOCK_REPLY_LINES = "PARITYOK.\nSECONDROW.\nTHIRDROW."`,
  whose `submit` grid reads

```
[jack] 00:00:00Z
│ PARITYOK.
│ SECONDROW.
│ THIRDROW.
```

  — one gutter row per line of the message, no sentinel at column 0, and each line strictly under the
  budget so it cannot fold. That grid is the one that witnesses the **newline** indent specifically,
  which the fold capture cannot: `MOCK_REPLY_LONG` has no interior newline by construction, so its
  rows come from the budget fold.

## 4. Non-coverage

1. **Colour is not carried by the captures.** A pty grid is monochrome, so the label's bold and the
   gutter's `SpeakerJackDim` tone are graded at the renderer seam, not by a grid.
2. **Markdown-styled answers are covered only where a monochrome grid can carry the marker.**
   `--mock-reply marked` (`capture-160x40-u8-marked/009-main-g23503d3e/`) shows `## MARKHEAD`
   rendered as `MARKHEAD` and `- MARKBULLET` as `• MARKBULLET`, and `--mock-reply fence`
   (`capture-160x40-u8-fence/010-main-g23503d3e/`) shows `FENCEBODY` moved inward behind
   `CODE_INDENT` — both job 243102, pipeline 10233, sha `23503d3e`. What a grid still cannot carry is
   the **styling** those markers select: a language-named fence is syntax-highlighted and a heading's
   weight is tone, neither of which survives a pty capture (§4.1).

   Two further chains from that same job witness the other two markdown constructs the gutter must
   survive, and neither is reachable through the four above:

   - `--mock-reply quote` (`capture-160x40-u8-quote/011-main-g23503d3e/`) —
     `MOCK_REPLY_QUOTE = "PARITYOK.\n> QUOTEBODY"`, whose `submit` grid reads

```
[jack] 00:00:00Z
│ PARITYOK.
│ │ QUOTEBODY
```

     — the blockquote's own `>` becomes a **second** gutter column inside the answer's gutter, so the
     quote nests as `│ │ ` rather than being stripped or left at column 0. This is the only capture
     that grades nested gutter depth.
   - `--mock-reply para` (`capture-160x40-u8-para/012-main-g23503d3e/`) —
     `MOCK_REPLY_PARA = "PARITYOK.\n\nPARABREAK."`, whose `submit` grid reads

```
[jack] 00:00:00Z
│ PARITYOK.
│
│ PARABREAK.
```

     — the **blank** line between paragraphs still draws the bar (`│`, with no trailing space), so a
     paragraph break is a gutter row rather than a gap in the gutter. A renderer that emitted a truly
     empty row there would satisfy every presence assert above while breaking the visual column.

   Both are 160×40, four-step, job 243102 / pipeline 10233 / sha `23503d3e` — the same job as the
   `marked` and `fence` chains.
3. **The gutter IS now measured against a narrow pane, but only for prose.** `#584` added
   `capture-80x40-u8-words/014-main-geb38a632/`, the first non-160-column answer chain, which shows
   the same reply folded at budget **78** in an 80×40 window. What it does not reach is the
   interaction the old note asked about — a narrow pane where *most* rows wrap, or a narrow pane
   holding a marker row (fence body, nested quote, paragraph break). Those remain 160-column only.
4. **List continuation lines do not carry the item's own indent (#584 non-coverage).** The issue
   asks the fold to "keep the indent for list continuation lines", and it does not: `list_item`
   prepends `• ` at render time (`:6105-6107`) and `fold_answer_spans` has no list awareness, so a
   wrapped item's continuation resumes at the **gutter**, not under the text past the bullet. Every
   row still hangs under the bar (nothing at column 0), so the wide defect is fixed; the narrower
   typographic rule is not. No committed chain witnesses this, because `MOCK_REPLY_WORDS` is a
   single paragraph with no list marker — the guard the issue asks for is "a paragraph with long
   words **and a bullet list**", and only the first half is captured.
5. **No compile or test run was performed on this host (#412).** The CI status of the eight capture
   chains (`u8`, `u8-lines`, `u8-marked`, `u8-fence`, `u8-quote`, `u8-para`, `u8-words`,
   `u8-words` at 80 columns) is the evidence, not a local `cargo test`.
