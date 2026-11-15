# `fixtures/tui/capture-160x40-u8-quote`: the #295/U8 block-quote-answer capture chain

Checked-in captures of Jack's rendered TUI at **160 columns × 40 rows** for a script whose turn
answers with a reply carrying a **BLOCK QUOTE**, recorded through the same PTY harness and the same
scripted keystrokes as the sibling chains:

```
CLAUDE_LOCAL_NO_AUTO_UPDATE=1 /tmp/ptyenv/bin/python conformance/tools/tui_parity_gate.py \
  --record <outdir> --jack <absolute path to jack> \
  --script conformance/tools/tui_parity_quote_reply_script.txt --mock-reply quote \
  --cols 160 --rows 40 \
  --label "<binary provenance: version + CI job/pipeline/sha> u8-quote"
```

## Why this chain exists

A block quote is the **third kind** of marker transformation, and the last block construct the
`295-u8-*` pages still listed as uncovered. It is different in kind from both siblings:

- `capture-160x40-u8-marked/` covers markers that **REWRITE themselves** — a heading drops its `##`,
a list item swaps `- ` for `• ` — so the evidence is "the marker is gone" and the text stays put.
- `capture-160x40-u8-fence/` covers a marker that **DISAPPEARS** while its body moves inward, so the
evidence is an **indent**.
- Here the marker is neither rewritten nor dropped: it is **REPLACED BY A GLYPH** drawn in front of
the text. `blockquote_text` strips the `>`, and the general path synthesises a `│ ` lead-in
(`crates/jack-tui/src/tui.rs:6005-6013`, `:6349-6353`).

**The hazard this scenario exists to name.** That synthesised lead-in is byte-for-byte the answer
gutter `│ ` the reply block already opens with, so a quoted row carries a **doubled `│ │ `** at its
start. A rule that counted gutter runs, or that measured columns past the gutter the way
`check_fence_answer` legitimately does, would read a quoted row as an ordinary answer line — or land
it on the same column a fence body occupies. The quote is the one shape where the gutter arithmetic
is **ambiguous**, which is exactly why it has its own rule (`check_quote_answer`, self-tested by
`tui_parity_gate.py --self-test`) rather than a column assertion.

## What the committed grid must show

In the `submit` step the row carrying `QUOTEBODY` opens with the answer gutter **immediately followed
by a second `│ ` lead-in**, and no row in the block shows a `>` marker. Both near-misses are red, and
each names a different defect:

- a grid showing `> QUOTEBODY` is the fast path having drawn the marker as **prose**;
- a grid showing `QUOTEBODY` with no lead-in is the marker consumed but the **glyph never
  synthesised**.

The judge reads its text from the gate's own `MOCK_QUOTE_BODY` / `MOCK_QUOTE_LEADIN` rather than
copying it, so the shape CI enforces cannot drift from the text the mock serves.

## Why this directory is separate

The `tui-parity` job's slice before/after selects the newest entry under `../capture-160x40/` with
`ls -d .../[0-9]*/ | sort | tail -1`. A `quote` capture committed there would become "the latest
fixture" and be diffed against that job's text-only capture — exit 2, a red with nothing wrong with
the product.

It must not live under `-u8/` (`mock_reply: "long"`), `-u8-lines/` (`"lines"`), `-u8-marked/`
(`"marked"`), `-u8-fence/` (`"fence"`) or `-u8-para/` (`"para"`) either. One chain carries one
scenario, and `--diff` refuses a pair whose `mock_reply` keys differ (`refuse()` → status 2). Six
scenarios now share the one `--mock-reply` axis, and the manifest key is the only thing
distinguishing them.

## Status

The measuring instrument, the judge (`check_quote_answer`, self-tested by
`tui_parity_gate.py --self-test`) and the CI record/diff/witness steps all landed ahead of this
README, and **the first numeric entry is committed here**: `011-main-g23503d3e/`, recorded by the
`tui-parity` job of pipeline 10233 (job 243102) and committed from that job's artifact rather than
hand-written. Its manifest carries that pipeline/job/sha in `capture_label`, it declares
`mock_reply: "quote"`, and its grid is a real 160×40 pty frame (6439 characters: 160×40 rows joined,
no trailing terminator). `check_quote_answer` accepts it (`(True, '')`).

This chain and its siblings `-u8-marked` and `-u8-fence` were recorded by that job all along; what
they lacked was the artifact. The job's `artifacts: paths` list named only eight of the eleven
`tui-capture-*` directories it records, so these three grids were produced and then discarded, and
each chain could honestly say it held no entry "yet" indefinitely. Pipeline 10233 is the first whose
artifact carries all eleven, which is why this entry could finally be committed from evidence rather
than from a promise.
