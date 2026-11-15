# `fixtures/tui/capture-160x40-u3-fault`: the #295/U3 failed-turn capture chain

Checked-in captures of Jack's rendered TUI at **160 columns × 40 rows** for a script whose turn
**FAILS**, recorded through the same PTY harness and the same scripted keystrokes as the sibling
chains:

```
CLAUDE_LOCAL_NO_AUTO_UPDATE=1 /tmp/ptyenv/bin/python conformance/tools/tui_parity_gate.py \
  --record <outdir> --jack <absolute path to jack> \
  --script conformance/tools/tui_parity_fault_script.txt --mock-fault \
  --cols 160 --rows 40 \
  --label "<binary provenance: version + CI job/pipeline/sha> u3-fault"
```

## Why this chain exists

Every other chain drives a turn that **ends normally**, so every grid the parity harness had ever
recorded drew a *finished* turn and was structurally silent about the failure path. The status-row
sentence was evidenced only three ways:

- the **renderer seam** (`TurnOutcome::failure_detail` in `crates/jack-core/src/stop.rs` produces the
  cause; `stop_reason` in `crates/jack-cli/src/interactive.rs` maps the outcome onto
  `StopReason::Error` and forwards the detail),
- the **drawn `TestBackend` frames** in the renderer's own unit tests, and
- the executed pty gate `gate58` in `crates/jack-cli/tests/tui_pty.rs`.

What was missing was a **160-column pty grid**: a recording of the real binary, at the real size,
drawing the real cause. That is what this chain adds, and it is the gap
`docs/provenance/tui/295-u3-failure-reason.md` names in its own words under non-coverage.

The defect the grid is read against is precise. The status-row handler resolves
`UiEvent::TurnFinished.detail` **first** and only then falls back to `StopReason::footer()`, whose
Error arm is the generic `failed` (`crates/jack-tui/src/lib.rs:136`). A grid drawing `failed` with no
cause therefore says the detail never arrived — that is the pre-fix shape, and it is a rendering
**fault** rather than a shape under test.

## What the committed grid must show

In the `submit` step, the turn fails and **the cause is DRAWN**: a row carrying the provider's 400
sentence, and **not** a bare `failed`. Concretely, the judge accepts on either of two depths, both of
which the operator reads:

- the **transcript notice** — `[error] …` from `UiEvent::Error`
  (`crates/jack-tui/src/tui.rs:6966`) together with its wrap-continuation rows; and
- the **status row** — the frame's LAST laid-out row, the final `Constraint::Length(1)` chunk
  (`crates/jack-tui/src/tui.rs:4494`).

Both halves are required, and neither alone is enough: the cause must be drawn somewhere the
operator reads, **and** the bare verdict must not be what the turn is left saying. A rule that only
checked the first would pass a grid that says both `failed` and the cause, which is the shape the
row exists to refuse.

Judge it with `check_fail_reason`, which is self-tested in CI and reads its sentinel from the gate's
own `MOCK_FAULT_SENTINEL` rather than copying the wording.

## Why this directory is separate

The `tui-parity` job's slice before/after selects the newest entry under `../capture-160x40/` with
`ls -d .../[0-9]*/ | sort | tail -1`. A `--mock-fault` capture committed there would become "the
latest fixture" and be diffed against that job's successful-turn capture.

It must equally not live under `../capture-160x40-u8/` (`mock_reply: "long"`), `-u8-lines`
(`"lines"`), `-u8-marked` (`"marked"`), `-u8-para` (`"para"`) or `../capture-160x40-u6/`
(`mock_tool: "Read"`). One chain carries one scenario, and `--diff` refuses a pair whose content
axis differs (`refuse()` → status 2). The fault axis is a **separate key** from `--mock-reply`
(`mock_fault` vs `mock_reply`), precisely so a failed-turn grid can never be paired with a
successful one as a before/after.

## Status

The measuring instrument, the judge (`check_fail_reason`, self-tested by
`tui_parity_gate.py --self-test`) and the CI record/re-record/diff/witness steps all land with this
chain. **The first numeric entry is committed here**: `008-main-g6789801c/`, recorded by the
`tui-parity` job of pipeline 10230 (job 242955, sha `6789801ca91c22cb3e3c520d45617d4469c8e1d0`) and
committed from that job's artifact rather than hand-written — the same path the `u8-lines` entry
took. Its manifest carries that pipeline/job/sha in `capture_label`, and its grid is a real 160×40
pty frame (6439 characters: 160×40 rows joined, no trailing terminator).

The entry is named after the commit the recording binary was built from, so a reader can trace the
grid back to the tree that produced it. Pipeline 10230 ran on that MR's head
(`refs/merge-requests/1479/head`), which is the provenance every landed entry in the sibling chains
carries — `u8-lines` came from pipeline 10095, `u1` from 10124, `u7` from 10080, all MR-head
pipelines.

`check_fail_reason` accepts this grid (`(True, '')`), so the chain's claim is now witnessed by a
committed artifact rather than by its absence.

## What the judge can and cannot see

`check_fail_reason` reads the **RAW sidecar** (`submit.raw.txt`), not the normalised grid and not the
diff. That choice is load-bearing for this scenario: the judge compares the cause against the status
row and the notice region, and `normalise()` re-shapes exactly those rows — a cause **truncated past
the pane** is a property of the raw 160-column grid and normalisation erases it.

The judge **joins** the rendered rows of the notice region before matching, because `Paragraph::wrap`
breaks at word boundaries: at 160 columns the sentence is ~183 characters, so it spans two rows and
the sentinel straddles them. Searching single rows would report that legitimate wrap as a
**truncation** — a false red. Collapsing the whitespace run reconstructs the phrase when the break
landed on a space, and a genuine clip still fails to reconstruct because its tail is not on screen.

Also uncovered here: a fault raised **mid-stream** rather than on the first call (a dropped
connection, a cut response) — the `--mock-fault` axis refuses every model call, so no partial reply
is ever painted; a transient status (502/503/504), which `is_transient_error` would retry, dragging
the retry ladder's attempt count into the grid — which is why the axis pins 400; and any **styling**
of the cause, since a pty grid carries no colour. What is graded is that the cause was drawn and
readable, not how it was coloured.
