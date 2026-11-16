# Spec: model reasoning — collapsed to a pill, expanded on demand (#295/U1)

**Area:** `area::tui` · **Issue:** #295 (row U1) · **Status:** Jack design, witnessed by unit tests,
renderer tests and real-pty gates (no reference observation for this row)
**Observed build:** — none. The reference's shape (`✻ Thinking…`, full text on demand) is the issue's
own report (#295 U1); the reference CLI was not launched to pin this row, so every string below is
Jack's own.
**Anchor:** every `path:line` is declared at **`363db364`** (`origin/main` when this page was written).
**Companion pages:** `transcript-repaint.md` (row hygiene shared with every transcript row),
`tool-result-truncation.md` (the model-facing cap, which is a different seam from the *drawn* fold).

> Clean-room reference material. No reference source was read; every claim below is an observation of
> Jack's own renderer, its own tests, or a recorded pty grid.

---

## 1. Two states, and which one is the default

A reasoning block is drawn in exactly one of two shapes. The **collapsed** shape is a single dim row:

```
  ▸ thought 42s
```

The **expanded** shape is the reasoning text itself, one row per source line, each led by `⋯`:

```
  ⋯ CHECKING the request against the fixture, weighing which row the operator
    asked about, and deciding that the answer is the short token …
```

The block starts **collapsed**: `TuiUi::thinking_collapsed` is initialised to `true`
(`crates/jack-tui/src/tui.rs:1210`). A block commits under whatever the flag held at commit time, so
sealing a block does not silently re-expand it (`:2831` records the flag into the committed block,
`:2837` stores it).

**Why collapsed is the default.** The defect U1 exists to remove was a transcript where every
reasoning line was printed inline, prefixed `⋯`, pushing the actual answer off screen. One row that
names the block replaced a flood: the pill is what makes the answer the thing you read first.

## 2. The pill's shape

The row is built by the renderer's own format string, `format!("  {THINK_GLYPH} thought {span}")`
(`crates/jack-tui/src/tui.rs:6259`), where `THINK_GLYPH` is `▸` U+25B8 (`:641`). Three properties
follow, and each is a deliberate choice rather than an accident of the format:

- the row is **dim** — `Token::DimDetail` (`:6250`) — because reasoning is context, not the answer;
- it sits in a **2-space indent** with **no frame glyph**, so a drag-select copies only text (#173);
- the leading word is `thought`, not a line count: a count of lines the operator cannot see was not
  worth the columns.

The gate rule that judges a capture pins the same shape as a regular expression: `_THOUGHT_PILL`,
`^\s{2}▸ thought \S+\s*$` (`conformance/tools/tui_parity_gate.py:1438`). It is end-anchored on
purpose, so a pill row with extra content welded onto it — the pre-fold flood leaking back — fails
rather than passing on a prefix match.

### 2.1 The span form

`span` comes from `status::fmt_span` (`crates/jack-tui/src/status.rs:673`) over the block's own
elapsed time (`:6257`). A sub-minute block reads `42s`; a long one reads `2m03s`, not `123s` — the
same span form the status row and the tool cards beside it use, so the operator reads one vocabulary
of duration across the whole frame.

## 3. The key that shows it

`ctrl+r` is the reviewer's control: it is the **global** reasoning switch, the way `ctrl+o` is the
global tool switch. It maps to `ComposerKey::ToggleThinking`
(`crates/jack-tui/src/keymap.rs:711`) and reaches `TuiUi::toggle_thinking`
(`crates/jack-tui/src/tui.rs:2850`), which flips the flag, sets **every** committed block to the new
preference (`:2858`), re-renders the live block (`:2866`), and rewrites the committed ones in place
(`:2867`, `rerender_committed_thinking` at `:3083`).

Global-and-overriding is the point: a per-block click never leaves the session in a mixed state where
one block expands and the next does not.

A **per-block** toggle also exists for a single block, and it is the same renderer: `BlockKey::Toggle`
on a focused block (`block_key`, `:3041`) reaches `toggle_block` (`:2933`), whose `BlockRef::Think`
arm (`:2936`) re-renders that one block at the inverted setting.

## 4. The expanded rendering

Expanded rows take the `⋯` lead-in, `THINKING_PREFIX` = `  ⋯ ` (U+22EF) (`:87`), and are folded by
`tool_render::thought_rows` (`crates/jack-tui/src/tool_render.rs:196`).

Two rules differ from a tool result's fold, and both are deliberate:

- **A folded row never truncates.** `thought_rows` passes `show: None`
  (`tool_render.rs:197`), so a long reasoning line folds at `ROW_WRAP` = 96 columns
  (`tool_render.rs:45`) and continues on the next row rather than being cut. An expanded block exists
  to show the reasoning *whole*; a `… +N chars` tail would defeat the one view that exists to reveal
  it. (A tool result's `visual_rows` does the opposite — it carries `ROW_SHOW` = `ROW_WRAP * 2` and
  truncates. That asymmetry is the distinction between "reveal this" and "summarise this".)
- **The continuation indent is the caller's.** `THINKING_CONT` = four spaces (`tui.rs:92`) puts a
  fold under the `⋯`, so a wrapped thought reads as the same block. The defect this closes is the
  one `Wrap { trim: false }` produced: an unfolded row restarting at column 0, where it reads as
  another answer line.

## 5. Deliberate exceptions — where the text is shown even when collapsed

The pill is not a global gag order. Three paths draw the text regardless, and each has a reason:

1. **The `ctrl+o` transcript view.** It splices `run_full` (`tui.rs:6230`), which draws every result
   row uncapped. That view's promise is *everything*, and this page's default must not narrow it.
2. **An expanded tool run.** Reasoning absorbed into a run is drawn as text, not as a pill
   (`:6176`, `:6233`), because absorption **removes** the block from `thinking_blocks` — a pill
   there would have no `BlockRef` to toggle, so its text would be permanently unreachable.
3. **A sub-agent's child transcript.** No toggle reaches an absorbed block, so the child shows its
   own reasoning text rather than a pill nobody can open.

## 6. Coverage

| Property | Witness |
|---|---|
| Flag starts collapsed | `tui.rs::tests::thinking_renders_dimmed_and_can_be_collapsed` (`:11988`) |
| Answer draws below the committed block | `tui.rs::tests::the_answer_is_drawn_below_the_committed_thinking_block` (`:12064`) |
| Pill is exactly one row, byte-exact | `tui.rs::tests::thinking_fold_is_one_line_when_collapsed` (`:7410`) |
| `ctrl+r` → toggle action | `keymap.rs::tests::ctrl_r_toggles_the_thinking_block` (`:1228`) |
| Whole path through the shipped binary, incl. expand and collapse by `0x12` | `crates/jack-cli/tests/tui_pty.rs::gate48_thinking_streams_above_the_answer_and_ctrl_r_collapses_it` (`:5840`) |
| `ctrl+o` still shows everything | `tui_pty.rs::gate69_ctrl_o_expands_everything_once` (`:9104`) |
| One pill, no per-line flood, at 160 columns | pty grid `conformance/fixtures/tui/capture-160x40-u1/007-main-ga31ae1e4/`, judged by `check_reasoning_collapsed` (`tui_parity_gate.py:1560`) |

### 6.1 Non-coverage, stated plainly

- **The committed grid does not press `ctrl+r`.** It records the default collapsed state; the
  expand/collapse half of U1 is graded by `gate48` and the keymap test, not by that grid.
  `_THOUGHT_EXPANDED` (`tui_parity_gate.py:1441`) gives the judge the *negative* half — it can prove
  a block is not expanded, and does.
- **The pill's duration is not pinned in the grid.** The span comes from a live elapsed timer that no
  environment pin reaches, so `normalise()` masks the pill as `<THOUGHT>`; the grid reads `0s` only
  because a capture completes in well under a second. `fmt_span` is the authority on the value.
- **Dimming is not carried in a pty grid**, which is monochrome. It is asserted at the renderer seam
  (`:11988`), not in the capture.

## 7. What this page does not claim

Nothing here is an observation of the reference CLI: the reference's reasoning chrome was never
pinned for this row, and no attempt is made to infer it. The pill's wording, its glyph, its span
form and its key are Jack's own design, adopted because the issue records what the operator needed to
stop reading rather than what the reference draws.
