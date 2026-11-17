# Spec: the tui parity harness — how a capture is driven, written and compared (#295)

**Area:** `area::tui` · **Issue:** #295 (the capture instrument) · **Status:** Jack design, witnessed by
the gate's own `--self-test` and by every committed 160×40 chain
**Observed build:** — none for the *reference*. The harness's behaviour is observed in its own source,
its `--self-test` arms, and the chains it has recorded.
**Anchor:** every `path:line` is declared at **`6271bf3b`** (`origin/main` when this page was written).
**Companion pages:** every other `docs/spec/tui/` page's evidence section rests on this instrument —
`tool-output-fold.md` §5-6 states the `fold` step and the separate chain directory it needed,
`reasoning-collapse.md` §3 the `key` step's reach. This page states the vocabulary and the writer that
those sections cite.

> Clean-room reference material. No reference source was read and no reference binary was run.

---

## 1. What the harness is for

A #295 row needs proof that a frame *looks* a certain way. The proof is a **pty grid**: the gate drives
a pty, feeds it keystrokes, snapshots the painted screen, and writes it to disk. Where the reference CLI
is the oracle, that grid is also *how we learn* the reference's shape — so the instrument has two jobs,
and it is deliberately **one** code path, not two: `record_baseline` serves both the 120×40 parity
baseline and a #295 capture, because "a capture is just a recording at a caller-chosen window with no
comparison" (`conformance/tools/tui_parity_gate.py:2261`).

## 2. The step vocabulary

A script is a line-per-step file. `parse_script` (`:719`) accepts exactly these, and **refuses any
other at parse time** (`:727`):

| step | argument | what it does |
|---|---|---|
| `paint` | — | wait for the composer, snapshot the boot frame |
| `type` | text | write text, then wait for its **echo** to land |
| `submit` | — | send Enter as a turn submission, then settle on turn state |
| `key` | `ctrl-<letter>` | write that control byte, settle on the quiet window |
| `fold` | — (none) | write TAB then Enter, settle on the quiet window |
| `wait` | seconds | pump the pty without snapshotting |
| `ctrl-c` | — | send SIGINT-ish `0x03`, then wait bounded for exit |

Two steps exist because a keystroke cannot express them, and each refuses the near-miss:

**`key` accepts only a control LETTER.** `_KEY_RE` (`:688`) is `(?:ctrl|c)-([a-z])`, and `_key_bytes`
computes `ord(letter) - ord("a") + 1` — so `ctrl-o` is `0x0f`, `ctrl-t` is `0x14`. A name outside that
form exits at parse time rather than being guessed at, because *"a silently wrong byte would record a
capture whose manifest claims a keystroke the side never received"* (`:686-687`) — the same class of
lie the `raw_steps` flag is written only where the files are.

**`fold` is its own step kind, and `_KEY_RE` is NOT widened.** The U6 fold witness is a *sequence* —
TAB then Enter — and neither is a control letter, so `key enter` and `key tab` stay refused. `_FOLD_BYTES`
is `b"\t\r"` (`:709`) and `_fold_bytes` (`:712`) rejects any argument, because "the sequence is fixed by
the keymap" (`:713-714`). The comment above it also fixes the **direction**: `toggle_run` splices the
inline body only when `expanded` is false, and every new run is built false, so a freshly recorded tool
run is collapsed and this step **opens** it. The step is named for what it reaches, not a direction — a
`collapse` name would be a lie on every capture it records (`:704-708`).

## 3. Settling: state-based, not sleep-based

Every step that changes the screen waits on a **condition**, not a fixed sleep, because a sleep
snapshots mid-redraw. The primitives are `pump` (`:1019`), `quiet` (`:1034`) and `wait_for` (`:1059`),
with `DEFAULT_SETTLE = 0.6` seconds of quiet (`:137`).

The settle for `submit` is the most evolved, and each clause corresponds to a defect a real capture
exposed:

- **`#421`: the reply TEXT is not the end of the turn.** Until the in-flight row is gone, a later
  Ctrl-C is consumed as an **interrupt** with no `[note]` — so the step waits for
  `not turn_in_flight(g)` (`:1111`). A frame can be silent, normalise identically, and still be a
  running turn.
- **`#482: clearing the live row is not the end of the paint.** The settled outcome label travels with
  the caller's `TurnFinished`, which follows the write; the gap between them renders as the idle hints,
  so `quiet()` alone could photograph it and *"a re-record of ONE binary then differed at this row"*
  (`:1117-1120`). Where the driven side has a known non-normal outcome, the step waits for **that
  label** — bounded and state-based, not a longer sleep.
- A **fault** turn waits for the failure notice, a normal one for the reply (`:1102-1105`).

`key` and `fold` settle on the quiet window only, and that is honest rather than lazy: a view toggle
**echoes nothing into the composer**, so there is nothing to wait for beyond the paint itself
(`:1129-1131`, `:1136-1139`).

## 4. The writer: two files per step, and a manifest that cannot lie

`record_baseline` (`:2261`) writes, per step, **two** files:

| file | content |
|---|---|
| `<step>.txt` | the **normalised** grid — the bytes the comparison reads |
| `<step>.raw.txt` | the pyte display **verbatim** — no mask, no per-line rstrip, no wrap |

The sidecar is written in the **capture path only**; `--diff` neither writes nor requires it (`:2271-2272`).
This split is what makes a capture re-recordable *and* auditable: `--diff` reads the normalised side for
stability, while a page may cite the **raw** side when the normaliser would mask the very thing it is
proving — which is exactly why `tool-output-fold.md` §7.4 requires its rule to run on the RAW sidecar.

`raw_steps: true` is written **only** where the files were just written (`:2298-2300`), so a manifest can
never claim a sidecar that is not on disk. The rest of the manifest is scenario provenance: `window`,
`script`, `oracle`, `oracle_exited_on_ctrl_c`, `format`, and — when given — `capture_label` (which
pipeline/job/sha the committed capture came from), `mock_tool`, `mock_reply`, `mock_thinking`,
`mock_fault`.

**`mock_tool` exists so a comparison can REFUSE rather than mislead** (`:2310-2313`): a capture that
rendered a tool row must never be diffed against one that had no tool turn. That is a second
anti-lie mechanism beside `raw_steps`, and both exist for the same reason — a manifest is *claim* data,
so the writer only lets it assert what the artifact can back.

The `<step>.txt` bytes are **unchanged** from before the sidecar existed, so every previously committed
grid still compares byte-for-byte.

## 5. Comparing: the chain, and both verdicts on demand

`run_capture_diff` (`:2419`) prints a per-step summary and one of exactly two verdicts:

- `CAPTURE DIFF: IDENTICAL — all N step(s) match at W.` (`:2442`)
- `CAPTURE DIFF: DIFFERENT — K of N step(s) differ: …` (`:2439`), with the differing row indices.

A **chain** is a directory of numbered entries (`006-main-g135ccc6c`, …), each a full recording, and
the gallery on `main` is `capture-160x40`, `-u1`, `-u3-fault`, `-u6`, `-u6-fold`, `-u7`, `-u8`,
`-u8-lines`, `-u8-marked`, `-u8-fence`, `-u8-quote`, `-u8-para`, plus `parity` and `pty`.
`-u6-fold` is **README-only right now**: its `005-main-g135ccc6c` entry was removed by #319's look
work for carrying a retired `⎿` glyph, so the chain holds its ordinal and no entry.

**A new scenario gets a new chain directory, not a new entry in an existing one.** The slice diff selects
an entry **by name**, so a second scenario placed beside the first would be picked as "the latest" and
diffed against the wrong scenario — the reason `capture-160x40-u6-fold/` exists beside
`capture-160x40-u6/` (`tool-output-fold.md` §6).

## 6. What is graded, and where

**The gate grades itself.** `tui_parity_gate.py --self-test` runs in the `tui-parity` job *before* the
product is scored, and the YAML says why: *"Prove the gate discriminates BEFORE scoring the product:
pure python, no PTY"* (`.gitlab-ci.yml:2294-2295`). It exercises the instrument rather than the app:

- **both diff verdicts on demand** — the newest chain entry diffs `IDENTICAL` against itself (`:4596-4599`),
  and a copy with **one row perturbed** reads `DIFFERENT — 1 of N step(s) differ` (`:4617-4620`). A
  comparator that always said IDENTICAL, or always said DIFFERENT, would fail one of the two.
- **the vocabulary's refusals**, including that `key enter`/`key tab` are rejected (the `fold` step's
  parse-time promise) and that an unknown step name exits.
- **`raw_steps` backed by files** (`:3004-3008`) — the flag is checked against the disk, not trusted.

That is the property that makes the chains citable: the instrument that produces a page's evidence is
itself under test, including its failure mode.

## 7. Non-coverage

1. **The window default is the oracle's, not 160×40.** `DEFAULT_COLS, DEFAULT_ROWS = 120, 40` (`:136`) is
   the parity oracle's window; 160×40 is reached only through `--cols 160 --rows 40`, which is what the
   job passes for the capture chains. A page that says "the 160×40 capture" is relying on the job's
   invocation, not on the default.
2. **A capture-free claim cannot borrow this evidence.** The harness proves *what a frame looked like
   when recorded*; a row with no chain entry has no grid, and several #295 rows are graded only at the
   renderer seam (`span-form.md` §5.1 is the clearest case — no grid draws a minute-form span).
3. **`normalise()` masks shape** (`:599`): it rewrites reply rows and drops continuation rows, so the
   normalised sidecar cannot witness an indent. Any rule about *layout* must read the raw sidecar.
4. **A minute-scale wait is out of reach.** `DEFAULT_READY` is 25 s (`:138`), so a scenario that needs the
   connection genuinely held for minutes cannot be recorded with this instrument.
5. **Colour is not carried** — a pty grid is monochrome, so a tone is asserted at the renderer seam
   instead.
6. **No compile or test run was performed on this host (#412)**, and no reference binary was run for this
   page. The `--self-test` arms are the specification; their CI status is the evidence.
