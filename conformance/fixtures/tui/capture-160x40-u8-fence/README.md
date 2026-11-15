# `fixtures/tui/capture-160x40-u8-fence`: the #295/U8 fenced-code-answer capture chain

Checked-in captures of Jack's rendered TUI at **160 columns × 40 rows** for a script whose turn
answers with a reply carrying a FENCED CODE BLOCK, recorded through the same PTY harness and the same
scripted keystrokes as the sibling chains:

```
CLAUDE_LOCAL_NO_AUTO_UPDATE=1 /tmp/ptyenv/bin/python conformance/tools/tui_parity_gate.py \
  --record <outdir> --jack <absolute path to jack> \
  --script conformance/tools/tui_parity_fence_reply_script.txt --mock-reply fence \
  --cols 160 --rows 40 \
  --label "<binary provenance: version + CI job/pipeline/sha> u8-fence"
```

## Why this chain exists

A fence is the remaining marker whose transformation survives into a monochrome grid, and it is a
different **kind** of evidence from the heading and the list item that
`capture-160x40-u8-marked/` covers. Those two REWRITE a marker and keep the text in place, so their
evidence is "the marker is gone". The general path instead **drops both ``` markers, suppresses the
inline rules over the body, and draws each body line behind `CODE_INDENT`**
(`crates/jack-tui/src/tui.rs:102`, fence arm `:5927-5946`, `code_line` `:6311-6318`). Its evidence is
therefore an **indent**, not a consumed marker — so it needs its own scenario rather than a third
line in the marked one, which would let one claim pass for the other's reason.

A body drawn at the ordinary answer column is the plain-text fast path having treated the fence as
three prose lines. A body drawn indented while a ``` is still visible is the inverse defect: a fence
that was lexed but whose markers leaked into the render.

The reply is a **plain** fence with **no language** on purpose. `code_line` syntax-highlights a
language-named fence, and a pty grid carries no colour, so a highlighted body would be judged on
geometry alone while the row claimed to witness highlighting. A langless fence takes the single-span
branch and is honestly monochrome.

## Why this directory is separate

The `tui-parity` job's slice before/after selects the newest entry under `../capture-160x40/` with
`ls -d .../[0-9]*/ | sort | tail -1`. A `fence` capture committed there would become "the latest
fixture" and be diffed against that job's text-only capture — exit 2, a red with nothing wrong with
the product.

It must not live under `../capture-160x40-u8/` (`mock_reply: "long"`),
`../capture-160x40-u8-lines/` (`"lines"`) or `../capture-160x40-u8-marked/` (`"marked"`) either. One
chain carries one scenario, and `--diff` refuses a pair whose `mock_reply` keys differ (`refuse()` →
status 2). Five scenarios now share the one `--mock-reply` axis, and the manifest key is the only
thing distinguishing them.

## Status

The measuring instrument, the judge (`check_fence_answer`, self-tested by
`tui_parity_gate.py --self-test`) and the CI record/diff/witness steps all land with this chain.
**The first numeric entry is committed here**: `010-main-g23503d3e/`, recorded by the `tui-parity`
job of pipeline 10233 (job 243102) and committed from that job's artifact rather than hand-written —
the same path the `u8-lines` entry took. Its manifest carries that pipeline/job/sha in
`capture_label`, and its grid is a real 160×40 pty frame (6439 characters: 160×40 rows joined, no
trailing terminator). `check_fence_answer` accepts it (`(True, '')`).

This chain and its siblings `-u8-marked` and `-u8-quote` were recorded by that job all along; what
they lacked was the artifact. The job's `artifacts: paths` list named only eight of the eleven
`tui-capture-*` directories it records, so these three grids were produced and then discarded, and
each chain's README could honestly say it held no entry "yet" indefinitely. Pipeline 10233 is the
first whose artifact carries all eleven, which is why this entry could finally be committed from
evidence rather than from a promise.
