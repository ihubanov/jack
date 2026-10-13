# M5 side-by-side gate harness (#78)

The **M5 acceptance** (plan §7): a scripted side-by-side usability pass against the current
`claude-local`, where **no core feature requires the old binary**. This directory holds the
harness; the **Architect runs the gate**.

## Pieces

| File | Role |
|---|---|
| `m5_checklist.py` | The observable pins, derived **only** from `docs/spec/tui/interactive.md` (#72): onboarding, diff sample, main-UI tokens, the Write/Bash permission dialogs, the shortcuts hint. §7 items are listed as *uncovered*, never failed. |
| `side_by_side.py` | The scenario driver: runs the **same** scripted session through the reference and Jack (via `capture_tui.py`), checks both against the checklist, and reports parity + coverage. |
| `m5_script.txt` | The keystroke script (input line; `permission_mode = default` so the gate stays live). |
| `capture_tui.py` | The PTY capture tool — **owned by #72** (jack-spec); this harness consumes it. |

## Run it

```sh
# harness self-check (no binaries needed) — proves the checklist matches the spec text
python3 conformance/tools/side_by_side.py --self-test

# the live gate (Architect), one command — reference vs Jack on the same scripted session
ANTHROPIC_BASE_URL=http://127.0.0.1:PORT/v1 conformance/tools/m5_gate.sh
```

`m5_gate.sh` builds Jack (override `JACK_BUILD_CMD`), preflights the Jack command, runs the
side-by-side, and prints the **not-covered** list. It writes `conformance/out/m5/reference/screen.txt`,
`.../jack/screen.txt`, and `report.md` (per-item reference/jack/verdict); it exits non-zero if the
reference shows a covered item that Jack does not (**parity gap**).

### Turn-truncation rule (#186)

A completed turn must render its **whole** text. `side_by_side.py` carries the rule as
`turn_is_truncated(rendered, expected)`: whitespace-squeezed, a rendered turn that is a **strict
prefix** of the transcript's text (or empty) means the TUI dropped the turn's tail — a completed turn
indistinguishable from a hang. Check two captures directly:

```sh
python3 conformance/tools/side_by_side.py --check-turn <rendered-turn.txt> <expected-transcript.txt>
```

The `--self-test` includes a **negative control** for this rule: a deliberately-truncated render must
make it fire (and a vacuous rule must fail the self-test) — a gate that has only ever passed is not a
gate.

### Dependencies to RUN the gate (both must land first)
1. **M5 widgets** — #75 (permission dialog) / #76 / #77 — all in `!81`.
2. **A Jack interactive (no-`-p`) launch path.** Today `crates/jack-cli/src/main.rs` returns
   `ExitCode::SUCCESS` on the no-prompt path *without starting the TUI* (its own comment: "the
   interactive (no-`-p`) path is the TUI's, not yet built"). Until jack-cli wires `TuiUi`, the Jack
   side launches nothing and the gate will report every item as a gap. Owner: jack-core.

## What this gate does **not** cover (say so, don't infer)

- **§7 not-reproduced behaviors** — streaming-render animation, the model picker, status beyond the
  effort token, the `? for shortcuts` overlay, diff colors/word-level/multi-hunk headers. These are
  reported **UNCOVERED**; the gate never infers them.
- **Transient screens** — the stripped renderer (#72 §1) loses inter-span spacing and the live
  redraw layout, so a mid-turn dialog can be missed unless the pyte path captures it.
- **Non-`A && B` compound commands** — the Bash allow-always *option-2* shape was only observed for
  a 2-part `A && B` (#72 §5.2); the general compound grammar is not established.
- It is **not a unit test**: it is a scripted usability pass over rendered terminals.

## Dependency

Depends on **#72** (`capture_tui.py` + `docs/spec/tui/interactive.md`), and its live run needs the
M5 widgets (#75 permission dialog, #76 status/picker, #77 keybindings) to exist. The harness is
buildable and self-testable now; the **gate runs** once those land.
