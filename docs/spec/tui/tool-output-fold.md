# Spec: the tool-output fold (#295/U6)

**Area:** `area::tui` · **Issue:** #295 (row U6) · **Status:** Jack design, witnessed by a committed
160×40 grid of a folded row, a CI grid check, renderer units, and the harness `fold` step
**Observed build:** — none. The reference CLI was not launched for this row; every claim is an
observation of Jack's own renderer, its tests, or a recorded grid.
**Anchor:** every `path:line` is declared at **`6da435eb`** (`origin/main` when this page was written).
**Companion pages:** `tool-result-truncation.md` (a **different** surface — the CLI's persisted-output
block and its refusal; it does not state this fold), `reasoning-collapse.md` (the sibling fold that
shares `ROW_WRAP`), `answer-block.md` (the answer row, which folds at the same budget).

> Clean-room reference material. No reference source was read and no reference binary was run.

---

## 1. The defect: a wide result reads as another answer line

A tool result is the densest transcript material. A one-line JSON blob used to arrive as a long
row that the pane's word-wrap broke **flush at column 0** — under `Wrap { trim: false }` a
continuation restarts at the left margin, where it is indistinguishable from an answer or a prompt
line. The result appeared to be the assistant speaking again.

## 2. The fold: a hanging indent, then a truncation

`crate::tool_render::visual_rows` (`crates/jack-tui/src/tool_render.rs:183`) shapes each dispatcher
row into the physical rows the transcript draws. It is `fold_rows(text, TOOL_RESULT_CONT, Some(ROW_SHOW))`:

| element | value / behaviour | anchor |
|---|---|---|
| continuation indent | **five spaces** (`TOOL_RESULT_CONT`) | `:32` |
| the `⎿` detail lead-in | `  ⎿  ` — the first row keeps it | `:29` |
| wrap column | `ROW_WRAP` = **96** | `:45` |
| show budget | `ROW_SHOW` = `ROW_WRAP * 2` = **192** | `:49` |
| past-budget tail | `… +N chars` | `:231` |

Three properties follow, and each is deliberate:

1. **The first row keeps the dispatcher's own prefix** — `  ⎿  ` for a detail, `     ` for a
   continuation — so the fold never invents a lead-in.
2. **Every fold is re-indented by `TOOL_RESULT_CONT`** (`:225-227`), so a wrapped result sits *under
   the call* rather than at column 0. A fold also never opens on the space it landed on (`:214-216`),
   so a wrapped row does not begin with a stray gap.
3. **A row past `ROW_SHOW` columns is truncated, not wrapped forever** (`:228-233`) — a single-line
   JSON result is cut with `… +N chars`, so it cannot swallow the pane.

**A row inside the budget comes back byte-identical** (`:211-218`, appended `:219-221`), so summaries,
diff rows and checklist items keep exactly their dispatcher shape.

`ROW_WRAP` is a **content** budget, not a width measure — the same class as the line cap `CAP` (`:35`).
Every folded row is a real transcript line, so the pane's ratatui-measured heights stay authoritative
at any terminal width; a hand-rolled width wrap would have to mirror ratatui's own word-wrap and would
drift from it. `ROW_WRAP` is `pub` because the answer row folds at the same budget (#295/U8): a reply
and a tool result must break at the same column, or the transcript stops reading as one grid.

## 3. The fold applies to the EXPANDED row only

The shaper has exactly one production call site: `run_inline` (`crates/jack-tui/src/tui.rs:6210`) —
the inline expansion of a tool run that `toggle_run` splices in. So the fold applies to the
**expanded** row, never to the collapsed call header.

`run_full` (`:6230`, the `ctrl+o` view) reads `member.body` **uncapped on purpose** (`:6202-6204`).
The fold is applied at *draw* time in `run_inline`, deliberately **not** at construction, precisely
so the one view that exists to show everything is not truncated by it.

The style is carried across the fold explicitly: a body row is built as one styled span, so the fold
takes the span's text and re-applies `row.spans.first().style` — reading `Line::style` would leave it
at the default and silently drop the tone (`:6206-6209`).

The pure dispatcher (`result_rows`) and the one-line headless sink (`headless_summary`) are untouched,
so `-p` output does not change.

## 4. `ctrl+o` does not witness this, and the page does not claim it does

An earlier revision of this row said a script could press `ctrl+o` and thereby witness the fold. A
capture measured the opposite: `ctrl+o` paints the full-screen transcript view (`┌transcript · ctrl+o
to close`), which renders `run_full` — the deliberately uncapped twin. Its long row arrives flush-left
with no hanging indent and no tail, which is *precisely the pre-U6 shape*. Witnessing the fold through
`ctrl+o` would assert the one view guaranteed to stay unfolded.

## 5. The instrument that does witness it: the `fold` step

`conformance/tools/tui_parity_gate.py` gained a `fold` script step (`:731`, executed at `:1132`) that
writes **TAB then Enter** (`b"\t\r"`) to the PTY in one write and snapshots the painted frame. Those
are the bytes a user's terminal sends: TAB is `FocusNext` and Enter on an EMPTY composer is
`BlockKey::Toggle` (`crates/jack-cli/src/interactive.rs:4248-4250`, `:4427-4431`), which splices the
inline expansion.

It is a **separate step kind, not a wider `key` table**: `_KEY_RE` (`:688`) still accepts only a
control letter, so `key enter` and `key tab` stay refused at parse time — and stay pinned as refused
in the self-test. The step settles on the same quiet window `key` uses, because a toggle echoes
nothing into the composer.

## 6. What is graded, and where

**The settle half: no committed grid, so the rule stands on its self-test.**
`conformance/fixtures/tui/capture-160x40-u6-fold/` is now **README-only**. The grid that used to be
graded here — `005-main-g135ccc6c/`, main's own folded render from `tui-parity` job **236967**
(pipeline **10095**, sha **135ccc6c**) — was **removed** by #319's look work, because several of its
sidecars still draw the retired `⎿` lead-in (`fold.txt` line 4 reads `  ⎿  {"matches":…`) that
`crates/jack-tui/src/tool_render.rs` no longer emits since #319 replaced it with `↳`. A committed grid
showing a glyph the tree cannot produce is a false witness, and the rule's `_RAW_LEADS`
(`conformance/tools/tui_parity_gate.py:1410`) now accepts **both** `  ⎿` and `  ↳` so a re-recorded
grid either way still judges.

That leaves the accept arm of `check_folded_block` **derived** from the renderer's own constants
(`TOOL_RESULT`, `TOOL_RESULT_CONT`, `ROW_SHOW`) rather than observed on a captured grid, while its
four reject arms — including the MEASURED one over the committed collapsed
`../capture-160x40-u6/002-main-g3caea861/submit.raw.txt` — still pin what stops a `fold` step that
sent nothing from going green. The CI witness still calls `check_folded_block` on `fold.raw.txt`; it
simply has no committed grid to feed it until a `tui-parity` run records one to that shape.

**The rule.** `check_folded_block` (`tui_parity_gate.py:1511`) carries its own
`--self-test` arms. The CI witness imports the rule rather than re-inlining it, so the shape CI judges
is the one the self-test exercises — a copy would let the two drift apart while the job stayed green.
That drift is exactly what the sibling `check_tool_block` (`:1315`) had, and the fix was to call it.

**Why a separate chain directory.** `capture-160x40-u6-fold/` exists because `capture-160x40-u6/`'s
slice diff selects its newest entry **by name**, so a folded grid placed beside the collapsed
`002-main-g3caea861` would be picked as "the latest" and diffed against the wrong scenario.

**Renderer units.** `crates/jack-tui/src/tool_render.rs:1386-1407` asserts the fold's three
properties: the continuation indent, the `ROW_SHOW / ROW_WRAP` row count, and the
`… +N chars` tail with `total - ROW_SHOW` as its number.

## 7. Non-coverage

1. **Colour is not carried.** A pty grid is monochrome, so the tone the fold re-applies (§3) is
   invisible in the evidence; only its *presence* is graded, by the renderer unit.
2. **Only the fixed fixture's output is witnessed.** The grid shows the fold over the scripted `Read`
   of `long-tool-result.json`, not over a live model's tool output.
3. **The `… +N chars` count is asserted on one number.** The unit pins the arithmetic, but a grid
   records whatever that fixture produced (`+825`), so a change in the fixture would move the number
   without failing the page.
4. **`normalise()` masks the shape**, so this rule must be applied to the **RAW** sidecar: it rewrites
   a reply row to `<REPLY>` and drops wrapped continuation rows, so a normalised grid cannot carry an
   indent at all.
5. **No compile or test run was performed on this host (#412).** The named rule, units and `fold` step
   are the specification; their CI status is the evidence.
