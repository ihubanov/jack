# `fixtures/tui/capture-160x40` — the #295 before/after capture chain

Checked-in captures of Jack's rendered TUI at **160 columns × 40 rows**, taken through the same
real PTY, the same scripted keystrokes and the same harness as the 120×40 parity oracle one
directory up (`../parity/`). Each capture is produced by `tui_parity_gate.py --record`:

```
CLAUDE_LOCAL_NO_AUTO_UPDATE=1 /tmp/ptyenv/bin/python conformance/tools/tui_parity_gate.py \
  --record <outdir> --jack <absolute path to jack> \
  --script conformance/tools/tui_parity_script.txt --cols 160 --rows 40 \
  --label "<binary provenance: version + CI job/pipeline/sha>"
```

A capture directory holds one normalised grid per script step (`paint.txt`,
`type-hello-world.txt`, `submit.txt`, `ctrl-c.txt`), on any tree containing `6369ba74` a raw
sidecar of the same stem (`<step>.raw.txt`), and a `manifest.json` naming the window, the
script, the oracle string, whether Ctrl-C exited, the `capture_label` provenance, and
`raw_steps: true` whenever sidecars were written.

## Raw sidecars vs. the committed directories

The writer is `record_baseline` in `conformance/tools/tui_parity_gate.py` (`_RAW_SUFFIX`
:626, writer block :673-694 @ main `2031c4df`). Per step it writes `<step>.raw.txt` — the pyte
display verbatim, with no normalisation mask and no per-line `rstrip` — beside the normalised
`<step>.txt`, prints `step '<label>': raw N chars, normalised M chars`, and records `raw_steps: true`
in the manifest. `--diff` neither writes nor requires a sidecar (gate self-tests :1181 and
:1229), so the before/after rules below are unchanged.

**The chain root `000-main-gfbbb9593ac/` predates `6369ba74` and carries no sidecars** — it is
normalised grids only, with no `raw_steps` key in its manifest (the 120×40 baseline under
`../parity/` is in the same epoch). An entry recorded by a newer tree carries the sidecars that
tree's writer emits: `001-main-ga9bdf5f3/` has a `<step>.raw.txt` per step and `raw_steps: true`.
Absence of a sidecar in a committed directory therefore says nothing about the current writer:
on any tree containing `6369ba74`, a fresh `--record` writes one per step.

**The 120×40 parity oracle is NOT this.** `../parity/` is the green reference-vs-Jack gate;
re-recording it to make a comparison pass invalidates its own controls. Nothing here reads or
writes it. The window is a parameter of the shared harness, not a change to the oracle.

## The chain

A #295 slice's **after** is the capture of its branch build; its **before** is the previous
merged capture at the same 160×40 window. Directories are numbered so the chain order is
lexicographic and the "previous" entry is unambiguous:

| directory | what it is |
|---|---|
| `000-main-gfbbb9593ac/` | chain root: the shipped main binary from CI build job **82249** (pipeline **6111**, main **fbbb9593**), captured 2026-10-23. Later main commits at that point were docs-only, so this is the last code-changing main build. |
| `001-main-ga9bdf5f3/` | **deliberate re-record (#422)**: main's own render at CI build job **141936** (pipeline **7991**, main **a9bdf5f3**), captured 2026-10-31. The root had gone stale — main gained the `<ART>` launch block and later chrome, so the arm read `DIFFERENT` 4/4 on every run and its verdict carried no information (job 141936's own trace, `:508`). This entry is the artifact of that job, file-for-file, not a hand-edited grid; `000-` stays in the tree as the historical root, and the `tail -1` selector makes this the operand. |
| `002-main-g3caea861/` | main's own render at CI build job **222162** (pipeline **9823**, main **3caea861**), captured 2026-11-13. The first entry recorded **after** the #295 look-and-feel slices landed (U4 mode-in-words footer, U5 header/rule, U6 tool fold, U8 answer weight), so this is the chain's baseline for the merged work: the `001-` → `002-` diff is what those slices visibly changed. File-for-file from that job's `artifacts/tui-capture-160x40/capture`; the job's own `capture-b` was byte-identical on every step file (only the manifest label differs, by its `(re-record)` suffix), and all four raw sidecars measure 6439 chars — the 160×40 geometry the job asserts. |
| `003-main-g2eecdcb7/` | **deliberate re-record (#662)**: main's own render at CI job **271740** (pipeline **11039**, merge commit **2eecdcb7**, the `jack-architect/662-policy` merge), captured 2026-11-22. The same cure as `001-` (#422) and U7's `005-`: `002-` predates `a31ae1e44` (2026-11-15 10:15), which pinned `JACK_VERIFY_GATE=0` in the harness, so `002-` still carries the stale outcome row `the turn was ended by the verification gate (it blocked the turn twice)` on both `submit` and `ctrl-c`. Since the pin a tool-free turn ends clean and paints no such row, so the arm read `DIFFERENT` 2 of 4 on **every** run — job 271740's own trace: `CAPTURE DIFF: DIFFERENT — 2 of 4 step(s) differ: ['submit', 'ctrl-c']`, with `row 10 before: 'the turn was ended by the verification gate (it blocked the turn twice)'` / `row 10 after: '<missing>'`. File-for-file from that job's `artifacts/tui-capture-160x40/capture`, not a hand-edited grid; its own `capture-b` was byte-identical on all eight step files (only the manifest label differs, by its `(re-record)` suffix), and all four raw sidecars measure 6439 chars. The nine committed files are the same set as `002-`; the `<step>.attrs.json` sidecars the job also emits are **not** committed, as in every other entry. |
| `004-main-g7d5e520d/` | **deliberate re-record (#795)**: the branch's own render at CI job **332863** (pipeline **13047**, sha **7d5e520d**), captured 2026-12-05 — the entry the strict arm now compares against while #795 is unmerged. The diff is **the intended theme change**, not a defect: #795 makes `toxic` (the classic IRC-client look, #738's `irc`) the DEFAULT, so a default-theme capture at this window stops painting the dark theme's harness rows and paints toxic's. Job 332863's own trace, every step: `row 2 before: 'operator@jack ❯ hello world'` / `row 2 after: '[00:00] <operator> hello world'`; `row 3 before: '[jack] 00:00:00Z'` / `row 3 after: '[00:00] <jack>'`; `row 4 before: '│ PARITYOK'` / `row 4 after: '               PARITYOK'`; and, from row 5 down, the footer's hint rows replaced by the toxic status bar — `CAPTURE DIFF: DIFFERENT — 4 of 4 step(s) differ: ['paint', 'type hello world', 'submit', 'ctrl-c']`. File-for-file from that job's `artifacts/tui-capture-160x40/capture`: its `capture-b` matched on all four normalised grids byte-for-byte, with the raw sidecars differing only in the unpinned session id (`b12967ca` vs `8ff3e9c1` — masked in the grids) and `manifest.json` only by the `(re-record)` label. The nine committed files are the `003-` set; the `<step>.attrs.json` sidecars are not committed, as in every other entry. |
| `005-main-g32d6786b/` | **deliberate re-record (#809)**: the branch's own render at CI job **336611** (pipeline **13122**, sha **32d6786b**), captured 2026-12-05 — the entry the strict arm now compares against while #809 is unmerged. The diff is **the intended splash change**, not a defect: #809 replaces the 28-row art with the operator's 4-row braille wordmark *and* collapses the mark to one row as soon as the session has any text, so the two frames that painted art repaint it as the compact form. Job 336611's own trace, `paint`: `row 2 before: '<ART>'` / `row 2 after: '────…'` and `row 3 before: '────…'` / `row 3 after: '❯'` — the multi-row mark now normalises to a single `<ART>` row, shifting the rule and composer up one; and `submit`: `row 0 before: '<BANNER>'` / `row 0 after: ' ░ jack ░'` — the mark that survives into the transcript is the one-row compact form. File-for-file from that job's `artifacts/tui-capture-160x40/capture`: its `capture-b` was byte-identical on all four step files, and all four raw sidecars measure 6439 **characters** (the 160×40 geometry the job asserts; they are 7.1-7.4 kB as bytes because a braille cell is three bytes in UTF-8). The nine committed files are the `004-` set; the `<step>.attrs.json` sidecars are not committed, as in every other entry. |
| `006-main-g7971d38e/` | **deliberate re-record (#809)**: the branch's own render at CI job **337330** (pipeline **13135**, sha **7971d38e**), captured 2026-12-05 — the entry the strict arm now compares against while #809 is unmerged. The move is the **intended consequence of the fix in the same push**, not a new defect: the one-row collapsed mark cost a row wherever it drew, pushing a tail view's header off row 0 (`gate149`), a question's explanation off its last row (`gate154`) and a selection out of its pane (`gate66`/`gate72`/`gate73`), so `Full` now gives way entirely once the session has text and only an explicit `ui.splash: compact` keeps the mark. Job 337330's own trace, `submit` and `ctrl-c`, both: `row 0 before: ' ░ jack ░'` / `row 0 after: '<BANNER>'` — the compact-mark row is gone and everything from the header down sits one row higher; the `paint` and `type hello world` steps still MATCH, because a fresh session's first frames are unchanged. File-for-file from that job's `artifacts/tui-capture-160x40/capture`: its `capture-b` matched on all four normalised grids byte-for-byte (the manifest differing only by the `(re-record)` label), and all four raw sidecars measure 6439 **characters**, the 160×40 geometry the job asserts. The nine committed files are the `005-` set; the `<step>.attrs.json` sidecars are not committed, as in every other entry. |
| `007-main-g4e80d7c2/` | **deliberate re-record (#790)**: the branch's own render at CI job **348961** (pipeline **13381**, sha **4e80d7c2**), captured 2026-12-07 — the entry the strict arm now compares against while #790 is unmerged. The move is **the intended layout change in the same push**, not a defect: #790 starts a reply's first line ON its nick row and drops the blank continuation row beneath it, so the reply text joins row 3 and everything from the rule down sits one row higher. Job 348961's own trace, `submit` and `ctrl-c`, both: `row 3 before: '[00:00] <jack>'` / `row 3 after: '[00:00] <jack> PARITYOK'` and `row 4 before: '               PARITYOK'` / `row 4 after: '────…'` — the continuation row is gone; the `paint` and `type hello world` steps still MATCH, because the composer is unchanged before a reply lands. File-for-file from that job's `artifacts/tui-capture-160x40/capture`: its `capture-b` matched on all four normalised grids byte-for-byte (the raw sidecars differing only in the unpinned session id, `90d687a5` vs `b9a3ea5f`, which the normaliser masks; the manifest only by the `(re-record)` label), and all four raw sidecars measure 6439 **characters**, the 160×40 geometry the job asserts. The nine committed files are the `006-` set; the `<step>.attrs.json` sidecars are not committed, as in every other entry. |
| `<NNN>-<slice>-<sha>/` | each subsequent slice commits its capture here; `--diff <previous dir> <this dir>` is the slice's before/after summary. |

The `--self-test` anchors on the NEWEST entry: it must load as a 160×40 capture, diff
`IDENTICAL` against itself, and read `DIFFERENT` when one row of a temp copy is changed — so the
arm's entry point is proven to print both verdicts on the committed operand (#422), not only on
synthetic frames.

CI produces the capture; the tree records it. The `tui-parity` job writes its run to
`artifacts/tui-capture-160x40/capture` (a second `capture-b` dir is recorded only for the
determinism check) and keeps `artifacts/tui-capture-160x40/` as a job artifact for one week. CI
writes no capture into this fixture directory: a slice's after enters the chain only when a
numbered capture dir is committed here, and the job's slice before/after line selects the previous entry with
`ls -d conformance/fixtures/tui/capture-160x40/[0-9]*/ | sort | tail -1`.

One build per pipeline: the capture job builds once and records; it does not build a separate
"before" binary. The before grids are already in the tree.

## Reproducibility precondition (hard)

Two captures of the same binary into different directories must be **byte-identical** (all four
step files and the manifest). Verified for the chain root: `root-a` and `root-b`, different
dirs, same binary, same label — `cmp` identical on every file. If this stops holding, fix the
seeding/preconditions; do not commit a capture until two runs agree.

**The `submit` step settles on the TURN STATE, not on silence (#421).** A Ctrl-C sent while the
turn is still running is an **interrupt** (no `[note]`), while the idle first press paints
`[note] Press Ctrl-C again to exit`. Normalisation collapses the in-flight row and the idle hint
row to the same `<HINTS>` marker, so a frame sampled mid-turn can look equal at `submit` and then
disagree at `ctrl-c`. The harness therefore waits on the raw-grid in-flight marker
(`esc to interrupt` / the spinner row) before snapshotting `submit` and before sending the next
keystroke; the `ctrl-c` frame is then settled with `quiet()` before it is sampled.

## Before/after diff

```
/tmp/ptyenv/bin/python conformance/tools/tui_parity_gate.py --diff <BEFORE_DIR> <AFTER_DIR>
```

It prints, per step, whether it matches and — when it does not — the differing row indices with
their before/after content:

```
[295] capture diff: <before> -> <after> (window 160x40)
  step 'paint': MATCH (5 row(s))
  step 'type hello world': DIFF in 1 row(s), indices [2]
    row 2 before: '❯ hello world'
    row 2 after:  '❯ hello worLd'
  ...
CAPTURE DIFF: DIFFERENT — 1 of 4 step(s) differ: ['type hello world']
```

Exit codes, and the verdict line to quote:

| exit | verdict line | meaning |
|---|---|---|
| 0 | `CAPTURE DIFF: IDENTICAL — all 4 step(s) match at 160x40.` | the only passing outcome: the operand and the job's capture agree |
| 1 | `CAPTURE DIFF: DIFFERENT — N of 4 step(s) differ: [...]` | rows moved. **A FAILURE** (#662), for the determinism check and the slice alike |
| 2 | none (stderr) | incomparable: no manifest, missing step, or a window/script mismatch — never a pass |

The verdict words name the fact, not the judgement a caller draws from it. IDENTICAL is what the
reproducibility precondition requires. DIFFERENT was, until #662, "what a #295 slice is expected
to produce" and exit 1 was greenlit; that is no longer true — the CI slice step fails on it.

**When a legitimate render change turns the slice step red, the remedy is to re-record the
operand by script** from that job's own artifact, exactly as `003-main-g2eecdcb7/` was made —
never to widen the comparison, edit a grid by hand, or skip the step. The recipe is in the header
of `conformance/tools/tui_parity_slice_check.sh`.

## Preconditions (inherited unchanged from the 120×40 gate)

- A fresh seeded `HOME` per side (`seeded_home()`), so first-run frames are a constant.
- A fresh scratch `JACK_CONFIG_DIR` with `trusted-workspaces.json` pre-answering the workspace
  trust question.
- A fresh clean git repo as the driven cwd, so the session greeting cannot quote the caller's
  tree.
- The binary path is **absolute** (the runner `cd`s into `conformance/`).
- The deterministic mock gateway serves a fixed reply, so the post-`submit` transcript is stable.

## Non-coverage

This is one script at one window on one binary. It does **not** cover window resize, scrollback,
wide/CJK character cells, any key sequence not in `tui_parity_script.txt`, first-run
onboarding/trust flows, or live-model reply wording (the mock fixes the reply; a live model
would make the capture nondeterministic). A capture proves what Jack renders for this script at
160×40 — nothing wider.
