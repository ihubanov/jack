# 730 — the footer shows the Jack spinner while the session is still starting

**Provenance class: `observed` — Jack's own tree, no reference behaviour claimed.**

## Observation

The operator asked for the loading animation while Jack is still loading: between launch and the
`jack ready` row the footer carries only `[time] [user(+jack)]`, so a startup that takes seconds
(SAGE join, MCP connects, dynmem index, vitals) looks frozen.

The code path is `TuiUi::draw`'s footer row build in `crates/jack-tui/src/tui.rs`: the `None` arm
(no turn in flight) that is reached before the session is ready returned `Row::starting()`, whose
`segments()` is a single `starting…` segment in the hint token — the bare verb, no spinner mark,
and it was gated on `!input_live`. The honest "still starting" signal the launch already owns is
`input_live` (cleared at `set_input_live(true)` in `crates/jack-cli/src/interactive.rs`) — but
that line is EARLY: #881 moved the SAGE node, the hunch judge and the MCP servers BELOW it, so the
inert window is milliseconds and gating the startup row on it alone would hide the mark for
almost the whole load.

## The fix

* `crates/jack-tui/src/status.rs` — `STARTING_VERB` (`:560`), `Row::Starting { step, elapsed_ms }`
  (`:565-578`), `Row::starting_with(step, elapsed_ms)` (`:716-727`) and the `Row::Starting` arm of
  `segments()` (`:1172-1204`), which draws `jack ▸ <Spinner::cells glyphs> starting…` and, when a
  step is known, ` · <step>` in `Token::DimDetail`. Reuses the existing `Spinner::cells`
  (`status.rs:449`) and the existing footer slot — no new art.
* `crates/jack-tui/src/tui.rs` — `startup_pending: AtomicBool` and `startup_step: Mutex<Option<String>>`
  fields (`:1797-1806`), `begin_startup` / `mark_startup_settled` / `set_startup_step` /
  `startup_pending` / `note_operator_input` (`:2350-2406`), the footer arm (`:5107-5128`) gated on
  `!input_live || self.startup_pending()`, the clear at `splash_loaded` (`:2107-2110`) as a
  fail-safe, and the clear on the composer edit path (`set_composer_caret`, `:2324`) — #881's rule
  that entering input ends the honest `starting…` state, pinned by gate163.
* `crates/jack-cli/src/interactive.rs` — `begin_startup()` after attach (`:2711`),
  `mark_startup_settled()` where the `jack ready` row lands (`:5363`), and the step labels pushed
  around the launch's own slow calls (`:4036/:4038` sage surface, `:4097-4118` connecting MCP:
  `<name>`, `:4416/:4419` vector store open), with `startup_step_label` / `startup_step_label_mcp`
  (`:111`) mapping the launch's `startup_overlap::log_step` names to the operator's labels.

## The clear/overdraw half

The reported defect (old terminal contents stayed dimmed behind the startup lines) is already
covered by the existing takeover: the launch enters the alternate screen
(`TERMINAL_MODES_ON`, `crates/jack-cli/src/interactive.rs:1359`, `ESC[?1049h`) and asks for a full
repaint (`request_full_repaint()`, `interactive.rs:1748` / `:2181`), and `draw` then takes the
erase (`take_full_repaint()`, `tui.rs:8362`) and writes the cell-grid clear
(`term.clear()`, `tui.rs:8379`) before the frame. The new PTY test now pins that ordering in the
byte stream: an `ESC[2J` is emitted, and it precedes the first `starting…` frame.

## Evidence

| Date | What was observed | Where | Files | How verified |
|---|---|---|---|---|
| 2026-12-21 | The startup window drew the bare `starting…` verb with no spinner mark | `Row::starting()` `status.rs:701`; footer arm `tui.rs:5027` | `crates/jack-tui/src/status.rs`, `crates/jack-tui/src/tui.rs` | RED PTY test on a pristine `HEAD` tree: `test gate730_... FAILED`, panicked at `tui_pty.rs:21313` — "the footer said `starting…` but never drew the scanline mark beside it" |
| 2026-12-21 | `!input_live` alone is the wrong gate: #881 makes the composer live before the slow work runs | `set_input_live(true)` `interactive.rs:3967`; the SAGE surface / MCP / tool set run below it | `crates/jack-cli/src/interactive.rs` | read of the ordering comment at `interactive.rs:3960-3966` |
| 2026-12-21 | A startup step source already exists: `startup_overlap::log_step` brackets every slow launch step | `crates/jack-cli/src/startup_overlap.rs` `log_step`; call sites `interactive.rs:3978/3992` etc. | `crates/jack-cli/src/startup_overlap.rs` | read of the module + the bracketed call sites |
| 2026-12-21 | The startup frame clears the previous screen contents | `request_full_repaint` `interactive.rs:1748`; erase `tui.rs:8362`; `term.clear()` `tui.rs:8379`; alt-screen `interactive.rs:1359` | `crates/jack-tui/src/tui.rs`, `crates/jack-cli/src/interactive.rs` | the PTY test asserts an `ESC[2J` precedes the first `starting…` frame |

### RED — pristine `HEAD`, patched-in test only

```
$ ~/Documents/tmp/one-at-a-time ~/.cargo/bin/cargo test -p jack-cli --features tui \
    --test tui_pty gate730_the_footer_shows_the_spinner_while_the_session_is_starting -- --exact
test gate730_the_footer_shows_the_spinner_while_the_session_is_starting ... FAILED
thread ... panicked at crates/jack-cli/tests/tui_pty.rs:21313:5:
the footer said `starting…` but never drew the scanline mark beside it — this is the #730 defect
(the row was the bare verb, with no spinner glyph):
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 262 filtered out; finished in 6.85s
exit 101
```

### GREEN — fixed tree

```
$ ~/Documents/tmp/one-at-a-time ~/.cargo/bin/cargo test -p jack-cli --features tui \
    --test tui_pty gate730_the_footer_shows_the_spinner_while_the_session_is_starting -- --exact
test gate730_the_footer_shows_the_spinner_while_the_session_is_starting ... ok
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 262 filtered out; finished in 7.22s
exit 0
```

Pre-existing rows re-run by name, all green on the fixed tree: `gate158_...` (3.85s),
`gate163_...` (5.14s), `gate926_...` (5.14s), `status::tests::starting_row_names_the_inert_state_and_no_binding`,
`tui::tests::composer_paints_starting_until_the_key_reader_is_live`,
`tui::tests::set_input_live_repaints_both_states`, and the `-p`/stream-json pins
`valid_output_formats_are_accepted_by_the_parser`,
`stream_json_input_requires_stream_json_output`, `print_run_does_not_announce_those_flags`.

## Not claimed

* No animation in `-p` / stream-json / non-TTY: the startup row lives in the TUI footer build, and
  the `-p`/stream-json pins above still pass; no non-TTY output was changed.
* The `set_composer_caret` clear (`tui.rs:2324`) is exercised by the PTY test only indirectly (it
  asserts the mark is gone after `jack ready`); no separate unit test was added for the keystroke
  clear.
