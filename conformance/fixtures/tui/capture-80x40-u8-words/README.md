# `fixtures/tui/capture-80x40-u8-words`: the #584 word-boundary fold chain (80 columns)

The **narrow** twin of `../capture-160x40-u8-words/`: the same reply text, the same script, the same
judge — recorded at **80 columns × 40 rows** instead of 160.

```
CLAUDE_LOCAL_NO_AUTO_UPDATE=1 /tmp/ptyenv/bin/python conformance/tools/tui_parity_gate.py \
  --record <outdir> --jack <absolute path to jack> \
  --script conformance/tools/tui_parity_words_reply_script.txt --mock-reply words \
  --cols 80 --rows 40 \
  --label "<binary provenance: version + CI job/pipeline/sha> u8-words-80"
```

## Why a second width is not redundant

The fold budget is **not** the constant `ROW_WRAP`. `TuiUi::answer_fold_budget` returns
`min(ROW_WRAP, pane inner width - JACK_GUTTER_WIDTH)` — 96 at a 160-column pane, but **78** at an
80-column one — because a 96-cell fold row does not fit an 80-column window, so the `Paragraph`
soft-wrapped it again and cut the word at column 80 regardless. The operator reported both shapes on
the same day. A chain at one width witnesses one of them.

The break OFFSETS therefore differ, and so does the failure a rule could make: a judge that only
understood `ROW_WRAP` would be silent here, and one that accepted any row under 96 would pass a row
that never fit the pane. The CI witness passes `MOCK_WORD_BUDGET_NARROW` explicitly, so a row wider
than 78 reds rather than passing on the wide constant.

The served text was chosen so that a fixed cut lands **inside** a token at both budgets. Where a
`budget`-character cut falls depends on the budget, and not every one of them is mid-word: at budget
96 the cuts are 96/192/288 and the mid-word ones are **192 and 288**; at budget 78 they are
78/156/234/312 and the mid-word ones are **78 and 312**. `_words_midword_cuts` returns exactly those
surviving offsets and `--self-test` asserts the list is non-empty, which is the property that
matters: at least one cut must split a token, or the old defect would have LOOKED correct on this
text and the capture would green with nothing behind it.

## What the committed grid must show

Same rule, same raw sidecar, same reconstruction test as the wide twin — `check_word_wrap`, judged on
`submit.raw.txt`. The 80-column grid reads

```
│ PARITYOK. A reading pane that cuts wherever the column runs out leaves the
│ operator holding the tail of a word with no beginning in sight, so every row
│ here must end on a whole word and the next must start where that word began,
│ never in the middle of one, and the only break this rule tolerates is the one
│ a single token wider than the pane itself forces.
```

— every row a whole-word boundary, no row past 78.

## Why this directory is separate

For the same reason as every sibling, and one more: `--diff` refuses a pair whose **window**
differs, and a chain's slice diff selects its newest entry by name. An 80-column grid recorded into
the 160-column chain would either be refused as incomparable (exit 2) or become that chain's
"latest" fixture and be diffed against a 160×40 capture.

## Status

**The first numeric entry is committed here**: `014-main-geb38a632/`, from `tui-parity` job 245524
(pipeline 10326, sha `eb38a632`), byte-identical to that job's artifact. Its manifest declares
`window: [80, 40]` and `mock_reply: "words"`, its raw sidecar measures exactly `80*40+39` = **3239**
characters, and `check_word_wrap` accepts it at budget 78 (`(True, '')`).
