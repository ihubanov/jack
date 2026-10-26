# Provenance — tui / a provider error is never painted on the composer (#325)

Provenance for the rendering half of #325: the provider's failure sentence appeared on the **input
line** (`❯ error: provider: …`) instead of only in the transcript, and stayed there because the
frames that followed never repainted those cells.

**Jack's own design, not a reference observation.** The defect was reported live (issue #325); the
mechanism is read from the code seam, and the gate has **not** been measured yet — its verdict
arrives with this MR's pipeline.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-26 | **A provider failure is a transcript row and a status-row cause, never a stderr write.** `run_interactive` owns the alternate screen and ratatui parks the terminal cursor at the composer caret on every frame; the provider arm's `eprintln!` therefore wrote its sentence starting at that caret, i.e. over the input row. The following frames are diffed against ratatui's own buffer, so the corrupted cells — which ratatui believes still hold the composer — are never rewritten, and the text persisted for the rest of the session. The same sentence already reaches the transcript through `UiEvent::Error` (the `[error] …` row) and the status row through `provider_failure_finished`; the stderr write added only corruption and is removed. **Jack's own design; no reference behavior was observed.** | Live report in issue #325 (`❯ error: provider: …` drawn over the composer). Code seam: `crates/jack-cli/src/interactive.rs` provider `Err` arm beside `ui.emit(UiEvent::Error)`, `crates/jack-tui/src/tui.rs` `set_cursor_position` (caret parked in the composer chunk) and the transcript's `[error]` row. Sibling `eprintln!` calls for session-record and file-history failures stay, as they are not provider failures — recorded here as the same latent class. | — (no reference behavior; the TUI is Jack's own) | `crates/jack-cli/tests/tui_pty.rs` `gate59_a_provider_error_is_never_painted_onto_the_input_line` — **verdict pending the first pipeline that compiles it** |
