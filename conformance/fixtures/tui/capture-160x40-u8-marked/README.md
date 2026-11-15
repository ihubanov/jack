# `fixtures/tui/capture-160x40-u8-marked`: the #295/U8 markdown-answer capture chain

Checked-in captures of Jack's rendered TUI at **160 columns × 40 rows** for a script whose turn
answers with a reply carrying MARKDOWN MARKERS, recorded through the same PTY harness and the same
scripted keystrokes as the sibling chains:

```
CLAUDE_LOCAL_NO_AUTO_UPDATE=1 /tmp/ptyenv/bin/python conformance/tools/tui_parity_gate.py \
  --record <outdir> --jack <absolute path to jack> \
  --script conformance/tools/tui_parity_markdown_reply_script.txt --mock-reply marked \
  --cols 160 --rows 40 \
  --label "<binary provenance: version + CI job/pipeline/sha> u8-marked"
```

## Why this chain exists

Every reply the three earlier answer chains serve (`PARITYOK`, `MOCK_REPLY_LONG`,
`MOCK_REPLY_LINES`) is MARKER-FREE by design. That is what lets each isolate its own row shape, and
it also has a consequence nobody chose: `has_markdown_syntax` answers "no" for all of them, so
`render_markdown_cached` takes its plain-text FAST path and draws every line exactly as it arrived.
Every committed answer grid is therefore structurally silent about the GENERAL path, and
markdown-styled answers are listed as the remaining uncovered shape in
`docs/provenance/tui/295-u8-answer.md`, `295-u8-capture.md` and `295-u8-newline-capture.md`.

`--mock-reply marked` serves `MOCK_REPLY_MARKED`: a `##` heading and a `- ` list item. Those are the
two markers whose transformations survive into a MONOCHROME grid — the general path drops a
heading's hashes (`crates/jack-tui/src/tui.rs:6274-6282`) and replaces a list item's `- ` with a
bullet glyph (`:5995-5998`). So the grid can tell the two paths apart without colour, and a frame
still showing `## MARKHEAD` or `- MARKBULLET` proves the fast path drew a marker as prose.

## Why this directory is separate

The `tui-parity` job's slice before/after selects the newest entry under `../capture-160x40/` with
`ls -d .../[0-9]*/ | sort | tail -1`. A `marked` capture committed there would become "the latest
fixture" and be diffed against that job's text-only capture — exit 2, a red with nothing wrong with
the product.

It must not live under `../capture-160x40-u8/` (`mock_reply: "long"`) or
`../capture-160x40-u8-lines/` (`mock_reply: "lines"`) either. One chain carries one scenario, and
`--diff` refuses a pair whose `mock_reply` keys differ (`refuse()` → status 2), so a second scenario
in a chain turns any newest-entry selection into a red for the scenario rather than for the render.
Four scenarios now share the one `--mock-reply` axis, and the manifest key is the only thing
distinguishing them.

## Status

The measuring instrument, the judge (`check_markdown_answer`, self-tested by
`tui_parity_gate.py --self-test`) and the CI record/diff/witness steps all landed with this chain.
**The first numeric entry is committed here**: `009-main-g23503d3e/`, recorded by the `tui-parity`
job of pipeline 10233 (job 243102) and committed from that job's artifact rather than hand-written —
the same path the `u8-lines` entry took. Its manifest carries that pipeline/job/sha in
`capture_label`, and its grid is a real 160×40 pty frame (6439 characters: 160×40 rows joined, no
trailing terminator). `check_markdown_answer` accepts it (`(True, '')`).

This chain and its siblings `-u8-fence` and `-u8-quote` were recorded by that job all along; what
they lacked was the artifact. The job's `artifacts: paths` list named only eight of the eleven
`tui-capture-*` directories it records, so these three grids were produced and then discarded, and
each chain's README could honestly say it held no entry "yet" indefinitely. Pipeline 10233 is the
first whose artifact carries all eleven, which is why this entry could finally be committed from
evidence rather than from a promise.
