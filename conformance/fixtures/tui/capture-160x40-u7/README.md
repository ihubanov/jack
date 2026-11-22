# `fixtures/tui/capture-160x40-u7`: the #295/U7 task-list capture chain

Checked-in captures of Jack's rendered TUI at **160 columns × 40 rows** for a script whose turn
makes a `TodoWrite` call and then **opens the model's task list** with `ctrl+t`, recorded through
the same PTY harness and the same scripted keystrokes as the greeting chain one directory up
(`../capture-160x40/`):

```
CLAUDE_LOCAL_NO_AUTO_UPDATE=1 /tmp/ptyenv/bin/python conformance/tools/tui_parity_gate.py \
  --record <outdir> --jack <absolute path to jack> \
  --script conformance/tools/tui_parity_task_list_script.txt --mock-tool TodoWrite \
  --cols 160 --rows 40 \
  --label "<binary provenance: version + CI job/pipeline/sha> u7"
```

## Why this directory is separate

The `tui-parity` job's slice before/after selects the newest entry under `../capture-160x40/` with
`ls -d .../[0-9]*/ | sort | tail -1`. All of that chain's captures render a turn with **no tool
call**, so a U7 grid (manifest `mock_tool: "TodoWrite"`) committed there would become "the latest
fixture" and be diffed against that job's text-only capture — exit 2, a red with nothing wrong with
the product.

It must not live under `../capture-160x40-u6/` either. That chain is one scenario
(`mock_tool: "Read"`), and one chain carries one scenario: `--diff` refuses a pair whose
`mock_tool` keys differ (`refuse()` → status 2), so a `TodoWrite` capture beside a `Read` one turns
any newest-entry selection into a red for the scenario rather than for the render.

The `[0-9]*` selector never reaches this directory, and no gate or test globs it. Nothing here is an
operand, it is evidence.

## What the mock serves, and why it is an ARGUMENT

`--mock-tool TodoWrite` makes the mock gateway answer the first model call with a `TodoWrite` whose
`todos` array is `MOCK_TASK_ITEMS` (`conformance/tools/tui_parity_gate.py`): three items carrying
**one status each**, so the panel's three distinct marks all have to be drawn —

| content | status | mark |
|---|---|---|
| `TASK_ALPHA_DONE` | `completed` | `✔` |
| `TASK_BETA_NOW` | `in_progress` | `◼` |
| `TASK_GAMMA_NEXT` | `pending` | `◻` |

No fixture file is written for this scenario, unlike `--mock-tool Read`. A tool RESULT travels
through the tool's return value, but the task list is captured from the call's **arguments**
(`capture_tasks`, `crates/jack-tui/src/tui.rs:3523`), which is the only place the renderer ever sees
the checklist. There is nothing on disk to read, so nothing is written to the clean fixture repo.

Every item also carries a non-empty `activeForm`, because the shipped `TodoWrite` schema **requires**
it; a mock call missing one would be rejected by the product's own validation and the panel would
stay empty while the capture still recorded a "tool turn" — a green that witnessed nothing. That is
asserted in the gate's `--self-test`, not merely intended here.

## Why this needed a new mock axis AND the keypress step

Two instruments had to exist at once, which is why this row stayed `capture: DEFERRED` longest:

1. **The `--mock-tool TodoWrite` axis.** Before it, the gate knew exactly one mock tool (`Read`), so
   no scripted run could make the model produce a checklist at all.
2. **The `key ctrl-t` step.** The panel is drawn only while `task_list_open` is true, and that flag
   is reachable only by the key. The step vocabulary was `paint`/`type`/`submit`/`ctrl-c`/`wait`, so
   no script line could press it.

Either one alone leaves the panel unpainted, so neither could be landed as a standalone win.

## What the committed grid must show

The job asserts on the **raw** sidecar of the `key ctrl-t` step (`key-ctrl-t.raw.txt`), because
`normalise()` drops blank rows and masks reply/banner/hint rows — the panel's box and its per-item
marks are not recoverable from the comparison projection:

```
┌task list · 3 · ^T to close───────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┐
│✔ TASK_ALPHA_DONE                                                                                                                                             │
│◼ TASK_BETA_NOW                                                                                                                                               │
│◻ TASK_GAMMA_NEXT                                                                                                                                             │
└──────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┘
```

The box is the SQUARE frame (`┌ ┐ └ ┘`) with the title flush against the
top-left corner — not the rounded frame (`╭ ╮ ╰ ╯`) the permission overlays use,
and not a centred title. The status mark sits in the first content column with NO separating
space, so an item row reads `│✔ TASK_ALPHA_DONE` and never `│ ✔ TASK_ALPHA_DONE`.
The close hint is `Key::label()`'s caret form, `^T`, not the word `ctrl+t`.

Those four details are quoted from the grid this job's own artifact measured (job 235299,
`capture/key-ctrl-t.raw.txt`, 40 rows × 160 columns), so a re-recorded panel that changes any of
them is a real change in the renderer, not a README that drifted.

Four things are required, and each reds a different defect:

- the `task list · 3` title — the count is what makes the panel a view of *this* list;
- all three item anchors — an item that silently vanished is a wrong list;
- three **distinct** marks — three identical marks means the status mapping collapsed, which is the
  one thing the panel exists to answer ("what is still open?");
- the composer prompt `❯` **absent** — the panel is a full-frame view that returns before any chat
  row is painted (`tui.rs:4409`), so a `❯` on this grid means the keypress was ignored and the step
  captured an ordinary conversation frame. That is exactly the pre-#295 defect, and it is the
  mutant this witness is built to catch.

## The entries

| directory | what it is |
|---|---|
| `004-main-g30f6e27a/` | main's own U7 render at CI job **236085** (pipeline **10080**, merged sha **30f6e27a**, the `jack-tools/295-u7-capture` merge), captured 2026-11-15. File-for-file from that job's `artifacts/tui-capture-u7/capture`: all eleven sidecars, the two recordings differing only in the `manifest.json` label (`… u7` vs `… u7 (re-record)`, each naming its own run), which `--diff` reports as `CAPTURE DIFF: IDENTICAL — all 5 step(s) match at 160x40`. |

| `005-main-g85d314a9/` | main's own U7 render at CI job **271253** (pipeline **11029**, merged sha **85d314a9**), captured 2026-11-22. File-for-file from that job's `artifacts/tui-capture-u7/capture`. **Why it supersedes 004:** since `a31ae1e44` pinned `JACK_VERIFY_GATE=0` in this harness, a tool-free turn no longer ends as `StopGatePrevented`, so `submit` now reads clean — the reply `PARITYOK` with the live row gone — instead of the `… ended by the verification gate (it blocked the turn twice)` outcome row 004 carries. Only `submit.txt`, `submit.raw.txt` and `manifest.json` differ; the `paint`, `type-show-me-the-task-list`, `key-ctrl-t` and `ctrl-c` grids are `cmp`-identical to 004, so the panel this chain exists to witness is unchanged. Issue **#662**. |

The `004-` prefix follows `../capture-160x40-u8/003-main-gca393239/` in the shared numbering: this
build's own recording is the fourth in the sequence, and no greeting or U6 capture exists for
`30f6e27a`, so reusing `003` would name a capture that is not on the tree.

`005-` continues that sequence rather than reusing `004`: the panel and Ctrl-C grids are byte-identical
to 004, so it is the same render with the one frame that changed replaced, and keeping 004 beside it
leaves the divergence visible instead of rewriting history.

## What the committed grid actually shows

The `key-ctrl-t` raw sidecar — the step that presses `ctrl+t` — is the panel, not the conversation
(the normalised `<step>.txt` cannot carry it: `normalise()` drops blank rows, so the box border and
the per-item marks are not recoverable):

```
┌task list · 3 · ^T to close──────────────────────────────────────────────
│✔ TASK_ALPHA_DONE
│◼ TASK_BETA_NOW
│◻ TASK_GAMMA_NEXT
└────────────────────────────────────────────────────────────────────────
```

Three anchors, three **distinct** status marks (`✔` completed, `◼` in progress, `◻` pending), the
item count in the title, and **no composer prompt** — the panel owns the whole frame, so a `❯` here
would mean the keypress had been ignored and this was an ordinary chat frame.

## Preconditions (inherited unchanged from the 120×40 gate)

- A fresh seeded `HOME` per side, a scratch `JACK_CONFIG_DIR` pre-answering workspace trust, and a
  fresh clean git repo as the driven cwd.
- The binary path is **absolute**; the deterministic mock gateway serves a fixed reply, and
  `--mock-tool TodoWrite` serves the three-item checklist in the call's arguments.
