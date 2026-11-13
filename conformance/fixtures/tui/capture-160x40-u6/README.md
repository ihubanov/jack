# `fixtures/tui/capture-160x40-u6` — the #295/U6 tool-block capture

Checked-in captures of Jack's rendered TUI at **160 columns × 40 rows** for a script whose turn
actually **calls a tool**, recorded through the same PTY harness and the same scripted keystrokes
as the greeting chain one directory up (`../capture-160x40/`):

```
CLAUDE_LOCAL_NO_AUTO_UPDATE=1 /tmp/ptyenv/bin/python conformance/tools/tui_parity_gate.py \
  --record <outdir> --jack <absolute path to jack> \
  --script conformance/tools/tui_parity_tool_result_script.txt --mock-tool Read \
  --cols 160 --rows 40 \
  --label "<binary provenance: version + CI job/pipeline/sha> u6"
```

## Why this directory is separate

The `tui-parity` job's slice before/after selects the newest entry under
`../capture-160x40/` with `ls -d .../[0-9]*/ | sort | tail -1`. The greeting chain's captures all
render a turn with **no tool call**, so a U6 grid (manifest `mock_tool: "Read"`) committed there
would become "the latest fixture" and be diffed against that job's text-only capture — exit 2, a
red with nothing wrong with the product. A second script is also the only way to witness U6 at
all: neither the 120×40 parity oracle nor the 160×40 greeting chain emits a tool block, because
`--mock-tool Read` is what makes the mock gateway answer the first model call with a `Read` of a
~1000-character fixture.

The `[0-9]*` selector never reaches this directory, and no gate or test globs it: nothing here is
an operand, it is evidence.

## The entries

| directory | what it is |
|---|---|
| `002-main-g3caea861/` | main's own U6 render at CI build job **222162** (pipeline **9823**, main **3caea861**), captured 2026-11-13. File-for-file from that job's `artifacts/tui-capture-u6/capture`; the job's `capture-b` re-record was byte-identical on all eight files, and all four raw sidecars measure 6439 characters — the 160×40 geometry the job asserts. |

The `002-` prefix keeps the numbering aligned with the greeting chain's entry for the same build,
so the two captures of one binary are identifiable by name.

## What the committed grid actually shows

The #319 shape, asserted by the job on the **raw** sidecar (`submit.raw.txt`) — the normalised
`submit.txt` cannot carry it, because `normalise()` rewrites every `● …` row to `● <REPLY>` and
drops indented continuation rows:

```
» read /tmp/tui-parity-fixture/long-tool-result.json  ✔ ok 0.0s · 2 lines
[jack] 00:00:00Z
│ PARITYOK
```

The call collapses to one row carrying its own tail (`✔ ok`, elapsed, `· 2 lines`), and the body
is **not** painted — `ctrl+g` opens the pager. The `│` row beneath it is the assistant reply layer,
not the tool payload. That is U6's done-when: a long single-line JSON result is shown truncated and
named, never wrapped flush-left into a stripe that reads as more answer.

## Preconditions (inherited unchanged from the 120×40 gate)

- A fresh seeded `HOME` per side, a scratch `JACK_CONFIG_DIR` pre-answering workspace trust, and a
  fresh clean git repo as the driven cwd.
- The binary path is **absolute**; the deterministic mock gateway serves a fixed reply, and
  `--mock-tool Read` serves the fixture the tool turn reads.
- Two captures of the same binary into different directories must be **byte-identical** before
  either is committed.

## Non-coverage

One script at one window on one binary. It does not cover other tool kinds, an expanded tool body
(`ctrl+g`), window resize, scrollback, wide/CJK cells, or a live model. The collapsed-call-with-no-
following-reply shape is unmeasured on both sides and is the one shape this fixture cannot speak
for.
