# `fixtures/tui/capture-160x40-u8-lines`: the #295/U8 newline-answer capture chain

Checked-in captures of Jack's rendered TUI at **160 columns × 40 rows** for a script whose turn
answers with a reply whose ROWS come from the message's own newlines, recorded through the same PTY
harness and the same scripted keystrokes as the greeting chain one directory up
(`../capture-160x40/`):

```
CLAUDE_LOCAL_NO_AUTO_UPDATE=1 /tmp/ptyenv/bin/python conformance/tools/tui_parity_gate.py \
  --record <outdir> --jack <absolute path to jack> \
  --script conformance/tools/tui_parity_newline_reply_script.txt --mock-reply lines \
  --cols 160 --rows 40 \
  --label "<binary provenance: version + CI job/pipeline/sha> u8-lines"
```

## Why this directory is separate

The `tui-parity` job's slice before/after selects the newest entry under `../capture-160x40/` with
`ls -d .../[0-9]*/ | sort | tail -1`. A `lines` capture committed there would become "the latest
fixture" and be diffed against that job's text-only capture — exit 2, a red with nothing wrong with
the product.

It must not live under `../capture-160x40-u8/` either. That chain is one scenario
(`mock_reply: "long"`), and one chain carries one scenario: `--diff` refuses a pair whose
`mock_reply` keys differ (`refuse()` → status 2), so a second scenario in a chain turns any
newest-entry selection into a red for the scenario rather than for the render. Three scenarios now
share the one `--mock-reply` axis, and the manifest key is the only thing distinguishing them.

The `[0-9]*` selector never reaches this directory, and no gate or test globs it. Nothing here is an
operand, it is evidence.

## The reply the mock serves

`--mock-reply lines` makes the mock gateway answer every model call with `MOCK_REPLY_LINES`
(`conformance/tools/tui_parity_gate.py`): three short plain-text lines, `PARITYOK.` / `SECONDROW.` /
`THIRDROW.`, separated by real `\n` characters in the reply text. Every line is shorter than
`MOCK_REPLY_LINE_MAX` (24), which is itself strictly below the `crate::tool_render::ROW_WRAP` budget
of 96, so **no line can be folded by the budget**: every row after the first is attributable to a
message newline and to nothing else.

That is the distinction the long reply cannot draw. `MOCK_REPLY_LONG` is one paragraph of 211
characters with no interior newline, so its second and third rows are budget-fold continuations and
a grid of it is silent about how the renderer treats the message's own line breaks. `PARITYOK` still
leads, so the `submit` step's settle detector, which waits for that token, fires unchanged. The
reply is plain text, so `has_markdown_syntax` takes the plain-text fast path.

## What the committed grid must show

In the `submit` step the grid carries one answer row per line of the message, each opening with the
`│ ` answer gutter rather than at column 0:

```
[jack] 00:00:00Z
│ PARITYOK.
│ SECONDROW.
│ THIRDROW.
```

A single row carrying all three sentinels is a renderer that dropped the message's newlines; a
continuation flush-left at column 0 is the defect the indent removes. Both are red, not a pass.

The CI witness asserts this on the **raw** sidecar (`submit.raw.txt`), and the reason is geometry,
not the gutter: `normalise()` drops every blank row, so the display geometry
`cols*rows + (rows-1)` and the row adjacency around blanks exist only in the raw grid, and it masks
banner, hint and art rows to markers, so the normalised file is a comparison projection rather than
the recorded screen. (`normalise()`'s `_REPLY` arm matches only the `● ` reply prefix, so a `│ `
gutter row does survive normalisation — measured on `../capture-160x40-u8/003-main-gca393239/submit.txt`,
which carries its folded rows verbatim.)

**Every committed 160×40 capture draws the answer block twice** — two `[jack]` speaker rows and two
identical answer blocks (`../capture-160x40/002`, `../capture-160x40-u6/002` and
`../capture-160x40-u8/003` all show this). A committed `submit.raw.txt` for this scenario will
therefore carry six gutter rows in two runs of three. The witness reads the **first contiguous
gutter run after the first `[jack]` row** and requires exactly one row per line of the message
there; a count of three across the whole file would red on a correct render.

## The entries

| directory | what it is |
|---|---|
| `006-main-g135ccc6c/` | main's own newline-answer render at CI job **236967** (pipeline **10095**, sha **135ccc6c**), captured 2026-11-15. File-for-file from that job's `artifacts/tui-capture-u8-lines/capture`: all nine sidecars, the two recordings differing only in the `manifest.json` label (`… u8-lines` vs `… u8-lines (re-record)`, each naming its own run), which `--diff` reports as `CAPTURE DIFF: IDENTICAL — all 4 step(s) match at 160x40`. |

The `006-` prefix follows the `005-` ordinal this capture round assigned to the sibling
`../capture-160x40-u6-fold/` chain. **That chain is now README-only:** its `005-main-g135ccc6c`
entry was removed by #319's look work, because several of its sidecars still drew the retired `⎿`
lead-in that `crates/jack-tui/src/tool_render.rs` no longer emits. The numbering is unchanged — an
ordinal, once used, is not reassigned — so `006-` is still the correct number here and this chain
points at a retired ordinal, not at a gap that needs renumbering. No greeting, U6, or `long`
capture exists for `135ccc6c`, so reusing an earlier number would name a grid that is not on the
tree.

The committed grid is what this README predicted: `submit.raw.txt` carries **six** gutter rows in
two runs of three — the answer block drawn twice — and each run opens `│ PARITYOK.` / `│ SECONDROW.`
/ `│ THIRDROW.` under its own `[jack]` row. Three distinct sentinels in three rows, none of them
flush-left, is the newline indent witnessed rather than inferred.

## Preconditions (inherited unchanged from the 120×40 gate)

- A fresh seeded `HOME` per side, a scratch `JACK_CONFIG_DIR` pre-answering workspace trust, and a
  fresh clean git repo as the driven cwd.
- The binary path is **absolute**; the deterministic mock gateway serves a fixed reply.
- Two captures of the same binary into different directories must be **byte-identical** before
  either is committed.
- `--diff` refuses a `mock_reply` mismatch at exit 2, so this chain cannot be silently compared
  against either a `long` capture or the default eight-character turn.

## Non-coverage

One script at one window on one binary. It does not cover: a reply that mixes short lines **with**
a line past the budget in one message (the two scenarios are deliberately kept apart so neither can
explain the other's rows); markdown-styled lines, since `has_markdown_syntax` takes the plain-text
fast path; blank interior lines, since a paragraph break renders as a bar with no text and is a
third shape again; the thought fold, which needs its own scenario because reasoning rows are not
model reply text; the task list; window resize; scrollback; wide/CJK cells; or a live model.

It witnesses the **newline indent**, not the budget fold — that is `../capture-160x40-u8/`.
