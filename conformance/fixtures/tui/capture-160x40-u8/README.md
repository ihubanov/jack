# `fixtures/tui/capture-160x40-u8`: the #295/U8 long-answer capture chain

Checked-in captures of Jack's rendered TUI at **160 columns × 40 rows** for a script whose turn
answers with a reply **wider than the row budget**, recorded through the same PTY harness and the
same scripted keystrokes as the greeting chain one directory up (`../capture-160x40/`):

```
CLAUDE_LOCAL_NO_AUTO_UPDATE=1 /tmp/ptyenv/bin/python conformance/tools/tui_parity_gate.py \
  --record <outdir> --jack <absolute path to jack> \
  --script conformance/tools/tui_parity_long_reply_script.txt --mock-reply long \
  --cols 160 --rows 40 \
  --label "<binary provenance: version + CI job/pipeline/sha> u8"
```

## Why this directory is separate

The `tui-parity` job's slice before/after selects the newest entry under `../capture-160x40/`
with `ls -d .../[0-9]*/ | sort | tail -1`. The greeting chain's captures all render the fixed
8-character reply `MOCK_REPLY = "PARITYOK"`, so a U8 grid (manifest `mock_reply: "long"` and a
211-character reply) committed there would become "the latest fixture" and be diffed against that
job's text-only capture, exit 2, a red with nothing wrong with the product.

A second script is also the only way to witness U8 at all. Neither the 120×40 parity oracle nor
the 160×40 greeting chain can emit a folded answer: 8 characters cannot exceed the 96-column
`ROW_WRAP` budget at any window. This was measured, not assumed. CI job **231098** (pipeline
**9981**, main **0a5b2d63**) produced a genuine 160×40 capture with `window=[160,40]`,
`raw_steps: true`, four steps and a `capture_label` naming the job, and `--diff` of that capture
against `../capture-160x40/002-main-g3caea861` printed `CAPTURE DIFF: IDENTICAL: all 4 step(s)
match at 160x40`, rc=0. Two different binaries agreed because both drew the same eight
characters: the greeting script is structurally silent about every #295 feature.

The `[0-9]*` selector never reaches this directory, and no gate or test globs it. Nothing here is
an operand, it is evidence.

## The reply the mock serves

`--mock-reply long` makes the mock gateway answer every model call with `MOCK_REPLY_LONG`
(`conformance/tools/tui_parity_gate.py`): one fixed plain-text paragraph of 211 characters, which
at the 96-column budget is three rendered rows (96 + 96 + 19). It is a constant, so two captures
of the same binary are byte-identical. Its first token is still `PARITYOK`, so a reader of the
grid can see at once that the mock answered and that the remaining text is its continuation rather
than a tool row. The text carries no markdown marker on purpose: `has_markdown_syntax`
(`crates/jack-tui/src/tui.rs`) would take the general path, and the plain-text fast path is what
produces exactly one logical row for the fold to shape.

## What the capture must show

The U8 fold contract, asserted on the **raw** sidecar (`submit.raw.txt`) and never on the
normalised `submit.txt`, because `normalise()` rewrites gutter rows and drops indented
continuation rows, so the folded shape exists only in the raw grid:

```
│ PARITYOK. A long answer is folded at the same row budget a tool result keeps, so one answer
│ row becomes several rows, and each continuation row opens with the answer gutter rather than
│ restarting at column zero.
```

Three facts, each of which the pre-fold renderer fails: the reply occupies **more than one**
gutter row, those rows carry the **whole** reply (a truncating fold would drop its tail), and no
row carrying the reply starts at **column 0** instead of under the `│ ` gutter. A single
`│ PARITYOK` row is the pre-U8 render; a continuation flush at column 0 is the defect the fold
removes.

## The entries

| directory | what it is |
|---|---|
| `<NNN>-<slice>-<sha>/` | a U8 capture, file-for-file from the `tui-parity` job's `artifacts/tui-capture-u8/capture`. |
| `003-main-gca393239/` | main's own U8 render at CI job **232048** (pipeline **9999**, main **ca393239**), captured 2026-11-14. File-for-file from that job's `artifacts/tui-capture-u8/capture`; the job's `capture-b` re-record matched on all eight sidecars (only the `manifest.json` label differs, which names its own job), and `submit.raw.txt` measures 6439 characters, the 160×40 geometry the job asserts. |

The `003-` prefix continues the greeting chain's numbering rather than matching an entry there:
that chain's newest recording is `002-main-g3caea861`, and no greeting capture exists for this
build, so a shared number would name a capture that is not on the tree.

## Preconditions (inherited unchanged from the 120×40 gate)

- A fresh seeded `HOME` per side, a scratch `JACK_CONFIG_DIR` pre-answering workspace trust, and
  a fresh clean git repo as the driven cwd.
- The binary path is **absolute**; the deterministic mock gateway serves the fixed long reply.
- Two captures of the same binary into different directories must be **byte-identical** before
  either is committed. The `differ` refusal is real: `--diff` refuses a pair whose `mock_reply`
  keys differ (exit 2), so a folded grid can never be compared against an eight-character one.

## Non-coverage

One script at one window on one binary. It does not cover the thought fold (reasoning rows need
their own scenario), the task list, an answer with markdown styling, window resize, scrollback,
wide/CJK cells, or a live model. It also does not cover the message's own newline indent, which
`docs/provenance/tui/295-u8-answer.md` records separately: this capture witnesses the **budget**
fold, not the paragraph break.
