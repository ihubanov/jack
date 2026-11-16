# `fixtures/tui/capture-160x40-u8-words`: the #584 word-boundary fold chain (160 columns)

Checked-in captures of Jack's rendered TUI at **160 columns × 40 rows** for a script whose turn
answers with a paragraph **longer than the fold budget**, recorded through the same PTY harness and
the same scripted keystrokes as the sibling chains:

```
CLAUDE_LOCAL_NO_AUTO_UPDATE=1 /tmp/ptyenv/bin/python conformance/tools/tui_parity_gate.py \
  --record <outdir> --jack <absolute path to jack> \
  --script conformance/tools/tui_parity_words_reply_script.txt --mock-reply words \
  --cols 160 --rows 40 \
  --label "<binary provenance: version + CI job/pipeline/sha> u8-words"
```

## Why this chain exists

Every answer chain before it could witness that a fold HAPPENS and none could witness WHERE it
breaks. `--mock-reply long` stays under `ROW_WRAP`, `lines` and `para` break where the MESSAGE says,
and the marker scenarios are short and take the general path, whose own rules rewrite rows. So the
reported defect — `infere`/`nce`, `returne`/`d`, `fro`/`m`, each a word cut at whatever character
the budget reached — was invisible to all of them: a mid-word cut **never exceeds the budget
either**, so "every row fits" passes the defect.

This chain serves `MOCK_REPLY_WORDS`: one marker-free paragraph longer than both budgets, with no
single token wider than 78. It is marker-free on purpose, so `has_markdown_syntax` answers "no" and
the fast path draws the text verbatim — a rewritten row is not a fold, so a general-path scenario
would judge styling instead of wrapping.

## What the committed grid must show

Judge the **RAW sidecar** (`submit.raw.txt`), not the normalised grid: `normalise()` right-strips
trailing padding, which is exactly where a fold's break point sits.

The rule is `check_word_wrap` in `conformance/tools/tui_parity_gate.py`, self-tested by
`--self-test`. Its test is the **reconstruction**, not the row widths: joining the answer rows with
one space must reproduce the served message. A fold that broke at whitespace leaves each row the
message's text at its own offset, so the join is the identity; a cut inside a token destroys it at
the first split token. It reports a distinct reason for each shape it refuses — no answer block, a
single row (text longer than the budget cannot have folded), a row past the budget, and a join
landing mid-word with the split in view.

**The budget is a property of the pane, which is why this chain has a twin at 80 columns.**
`answer_fold_budget` returns `min(ROW_WRAP, pane width - JACK_GUTTER_WIDTH)`: **96** here, **78** at
80 columns. The defect had two shapes — a fixed 96-cell cut splitting words at a wide window, and at
80 columns a 96-cell row that never fit, so the paragraph soft-wrapped and broke mid-word at 80
regardless. One capture at 160 witnesses only the first, so `../capture-80x40-u8-words/` carries the
other and its judge is handed the narrow budget explicitly.

## Why this directory is separate

The `tui-parity` job's slice before/after selects the newest entry under `../capture-160x40/` with
`ls -d .../[0-9]*/ | sort | tail -1`. A `words` capture committed there would become "the latest
fixture" and be diffed against that job's text-only capture — exit 2, a red with nothing wrong with
the product.

It must not live under any sibling either: one chain carries one scenario, and `--diff` refuses a
pair whose `mock_reply` keys differ (`refuse()` → status 2). Seven scenarios now share the one
`--mock-reply` axis, and the manifest key is the only thing distinguishing them.

## Status

The measuring instrument, the judge (`check_word_wrap`, self-tested by
`tui_parity_gate.py --self-test`), the launcher script and the CI record/diff/witness steps all land
with this chain. **The first numeric entry is committed here**: `013-main-geb38a632/`, recorded by
the `tui-parity` job of pipeline 10326 (job 245524, sha `eb38a632`) and committed from that job's
artifact rather than hand-written. Its manifest carries that pipeline/job/sha in `capture_label`, it
declares `mock_reply: "words"`, and its grid is a real 160×40 pty frame (6439 characters: 160×40
rows joined, no trailing terminator). `check_word_wrap` accepts it at budget 96 (`(True, '')`), and
the bytes are `cmp`-identical to the artifact.

Chain entry numbering is shared across chains, so this entry takes the next free ordinal after
`u8-para/012`.
