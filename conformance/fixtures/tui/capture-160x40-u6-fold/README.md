# `fixtures/tui/capture-160x40-u6-fold` — the #295/U6 **folded** tool-block capture

Checked-in captures of Jack's rendered TUI at **160 columns × 40 rows** for the tool turn
**expanded**, so the result body's fold is on screen. Recorded through the same PTY harness as the
two chains beside it (`../capture-160x40/`, `../capture-160x40-u6/`):

```
CLAUDE_LOCAL_NO_AUTO_UPDATE=1 /tmp/ptyenv/bin/python conformance/tools/tui_parity_gate.py \
  --record <outdir> --jack <absolute path to jack> \
  --script conformance/tools/tui_parity_tool_fold_script.txt --mock-tool Read \
  --cols 160 --rows 40 \
  --label "<binary provenance: version + CI job/pipeline/sha> u6-fold"
```

## Why this directory is separate

For the same measured reason `../capture-160x40-u6/` is separate from `../capture-160x40/`: the
`tui-parity` job's slice before/after selects the newest entry under `../capture-160x40/` with
`ls -d .../[0-9]*/ | sort | tail -1`, so a grid with a different scenario committed there would
become "the latest fixture" and be diffed against the wrong capture — exit 2, a red with nothing
wrong with the product. The `[0-9]*` selector never reaches this directory, and no gate or test
globs it: nothing here is an operand, it is evidence.

A second script is also the only way to witness the fold. `../capture-160x40-u6/` records the tool
turn **collapsed** — `» read … ✔ ok 0.0s · 2 lines`, the #319 layer, body folded into the tail. The
fold this slice is about lives in the INLINE expansion that `toggle_run` splices in, so a capture
has to press the keys that open it: TAB focuses the tool block, Enter on an EMPTY composer toggles
it. That is the gate's `fold` step kind. `key ctrl-o` is NOT it: that paints the full-screen
transcript view, whose `run_full` is deliberately uncapped and therefore the one view guaranteed to
stay unfolded.

## Status: no entry is committed

**This chain is README-only.** It holds no numbered capture directory, and that is a deliberate,
stated posture rather than an omission — the same one `../capture-160x40-u8-fence/`,
`../capture-160x40-u8-marked/` and `../capture-160x40-u8-para/` carry.

The chain previously held `005-main-g135ccc6c/`, recorded by CI job 236967 (pipeline 10095, sha
135ccc6c). It was **removed** in #319's look work: four of its eleven sidecars still carried the retired
`⎿` lead-in (`fold.txt` line 4 reads `  ⎿  {"matches":…`), a glyph the renderer no longer draws
since #319 replaced it with `↳` in `crates/jack-tui/src/tool_render.rs`. A committed grid showing a
glyph the tree cannot produce is a false witness of the product, so it was deleted rather than kept
as history. Nothing reads this directory: no `.rs` and no `.py` names the path, and the `tui-parity`
job's `rules: changes:` glob (`.gitlab-ci.yml`) is over the chain *directory*, which still exists.

What this chain still carries is the instrument, pending a fresh grid:

- the `fold` recording script, `conformance/tools/tui_parity_tool_fold_script.txt`;
- the shape rule `check_folded_block` in `conformance/tools/tui_parity_gate.py`, self-tested by its
  own `--self-test` arms;
- the CI record/diff/witness steps in the `tui-parity` job.

A first committed entry returns the moment a `tui-parity` run records one and its artifact is
copied in file-for-file — the path `../capture-160x40-u8-lines/006-main-g135ccc6c/` took, and the
one `../capture-160x40-u8-para/012-main-g23503d3e/` records in its own Status section. Until then
this README says so, rather than implying a grid exists.

## What a committed grid must show

Asserted by the `tui-parity` job on the **raw** sidecar at the `fold` step (`fold.raw.txt`) — the
normalised `fold.txt` cannot carry it, because `normalise()` drops the `⎿` lead-in and the indented
continuation rows:

```
▶ read /tmp/tui-parity-fixture/long-tool-result.json  ✔ ok 0.0s · 2 lines
  ⎿  {"matches":["crates/jack-tui/src/tool_render.rs:1:0","crates/jack-tui/src/tool_render.rs:2:
     render.rs:3:0"] … +825 chars
[jack] 00:00:00Z
│ PARITYOK
```

The call row leads with `▶` rather than `»` because the block holds focus after the toggle
(`mark_focus_row` swaps the first lead glyph). Beneath it the body is drawn, and **every** body row
starts at column 5 — `  ⎿  ` for the first, five spaces for each continuation — ending in
`… +N chars`. The collapse into `· N lines` is gone. A grid still showing only the `» … · N lines`
row means the `fold` step sent nothing; payload at column 0 is the pre-U6 flood.

## Preconditions (inherited unchanged from the 120×40 gate)

- A fresh seeded `HOME` per side, a scratch `JACK_CONFIG_DIR` pre-answering workspace trust, and a
  fresh clean git repo as the driven cwd.
- The binary path is **absolute**; the deterministic mock gateway serves a fixed reply, and
  `--mock-tool Read` serves the ~1000-character fixture the tool turn reads. Without it the script
  records a greeting, which has no run to expand.
- Two captures of the same binary into different directories must be **byte-identical** before
  either is committed — including the step the toggle lands on.

## Non-coverage

One script at one window on one binary. It does not cover other tool kinds, the click path into the
same fold (`toggle_run` on a click), the `ctrl+g` pager view, window resize, scrollback, wide/CJK
cells, or a live model. The bucket's exact fold arithmetic is not asserted: the number of body rows
moves with the fixture's line lengths, so the rule pins the indent and the truncation marker rather
than a row count.
