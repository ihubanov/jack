# `fixtures/tui/capture-160x40-u8-para`: the #295/U8 paragraph-break capture chain

Checked-in captures of Jack's rendered TUI at **160 columns × 40 rows** for a script whose turn
answers with a reply carrying an INTERIOR BLANK LINE, recorded through the same PTY harness and the
same scripted keystrokes as the sibling chains:

```
CLAUDE_LOCAL_NO_AUTO_UPDATE=1 /tmp/ptyenv/bin/python conformance/tools/tui_parity_gate.py \
  --record <outdir> --jack <absolute path to jack> \
  --script conformance/tools/tui_parity_para_reply_script.txt --mock-reply para \
  --cols 160 --rows 40 \
  --label "<binary provenance: version + CI job/pipeline/sha> u8-para"
```

## Why this chain exists

`docs/provenance/tui/295-u8-markdown-capture.md` names this shape word for word under non-coverage:
*"blank interior lines (a paragraph break renders as a bar with no text and is a third shape
again)"*. It is the third kind of answer row, and neither sibling scenario can reach it. An ordinary
answer row is **the gutter plus text**; a fence body is **the gutter plus an indent**; a paragraph
break is **the gutter plus nothing**. `capture-160x40-u8-lines/` serves one row per logical line with
**no blank between them**, so its grid is silent about a blank one. `capture-160x40-u8-marked/`
reaches the general path, but its three lines are all text, so a blank row there would be a
rendering **fault** rather than the shape under test.

This is a **witness** chain, not a fix. The renderer is already correct: a message blank line emits
`Line::from("")` on both paths — the fast path's empty arm (`crates/jack-tui/src/tui.rs:5911-5915`)
and the general path's (`:5993-5994`) — and `render_assistant` (`:2666`) prefixes **every** row it
draws, including that empty one, with `JACK_GUTTER` (`:78`, `"\u{2502} "`). The intent is stated
in-source at `:2718-2728`: "a paragraph break is a bar with no text after it, not a hole in the
mark". The shape existed and was **unwitnessed**.

## What the committed grid must show

Judge the **RAW sidecar** (`submit.raw.txt`), not the normalised grid and not the diff. `normalise()`
strips blank rows, so the very row this scenario is about is the one normalisation erases — a judge
reading the normalised capture would see two adjacent text rows and could not tell a bare bar from a
missing one. That is exactly why this shape needs the raw sidecar.

In the `submit` step, the **first contiguous `│ ` gutter run** after the first `[jack]` row must
carry `PARITYOK.`, then a row that is the answer gutter with **no text after it**, then
`PARABREAK.`. Two reds are named by this scenario:

* the two paragraphs drawn as **adjacent** rows — the break collapsed; and
* a **fully blank row with no gutter** splitting the block — a hole punched in the mark, which is
  the defect the rule exists to catch and the one most likely to be mistaken for a fix.

Judge it with `check_paragraph_break`, which is self-tested by `tui_parity_gate.py --self-test` and
reads its sentinels from the gate's own `MOCK_PARA_LEAD` / `MOCK_PARA_AFTER` rather than copying
them.

## Why this directory is separate

The `tui-parity` job's slice before/after selects the newest entry under `../capture-160x40/` with
`ls -d .../[0-9]*/ | sort | tail -1`. A `para` capture committed there would become "the latest
fixture" and be diffed against that job's text-only capture — exit 2, a red with nothing wrong with
the product.

It must not live under `../capture-160x40-u8/` (`mock_reply: "long"`),
`../capture-160x40-u8-lines/` (`"lines"`), `../capture-160x40-u8-marked/` (`"marked"`),
`../capture-160x40-u8-fence/` (`"fence"`) or `../capture-160x40-u8-quote/` (`"quote"`) either. One
chain carries one scenario, and `--diff` refuses a pair whose `mock_reply` keys differ (`refuse()` →
status 2). Six scenarios now share the one `--mock-reply` axis, and the manifest key is the only
thing distinguishing them.

## Status

The measuring instrument, the judge (`check_paragraph_break`, self-tested by
`tui_parity_gate.py --self-test`), the launcher script and the CI record/diff/witness steps all land
with this chain. **The first numeric entry is committed here**: `012-main-g23503d3e/`, recorded by
the `tui-parity` job of pipeline 10233 (job 243102) and committed from that job's artifact rather
than hand-written — the same path the `u8-lines` entry took. Its manifest carries that
pipeline/job/sha in `capture_label`, it declares `mock_reply: "para"`, and its grid is a real 160×40
pty frame (6439 characters: 160×40 rows joined, no trailing terminator).
`check_paragraph_break` accepts it (`(True, '')`).

Chain entry numbering is shared across chains (`u8/003`, `u7/004`, `u6-fold/005`, `u8-lines/006`,
`u1/007`). The `u6-fold/005` ordinal is now RETIRED rather than filled: that chain's
`005-main-g135ccc6c` entry was removed by #319's look work for carrying a glyph the renderer no
longer draws, so it is README-only and the ordinal stays spent. A number, once used, is not
reassigned. A first committed entry here was previously reserved as `008-`; that reservation was
**overtaken before it was filled**: `u3-fault/008` landed first, so this chain takes the next free
ordinal rather than the one it had reserved. The reservation is corrected here rather than left
standing, because a README that promises an ordinal another chain already holds sends the next
reader to the wrong entry.

Unlike its siblings `-u8-marked`, `-u8-fence` and `-u8-quote`, this chain was **never** a victim of
the job's artifact leak: `u8-para` was in the upload list, and the pre-fix artifact of job 242894
(pipeline 10229) carries it — verified by listing that archive, not by reading the YAML. `u8-para`
was recorded and published all along and the entry was simply never committed from it, which is a
different miss with a different fix. The three sibling chains could not have been committed from any
artifact before pipeline 10233, because the job discarded their grids; this one could have been
committed at any point since it landed.
