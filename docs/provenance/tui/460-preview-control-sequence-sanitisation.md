# #460: strip control sequences from the `^B` preview and tail output

## Observation

The `^B` background list's preview (`background_preview_lines`, `crates/jack-tui/src/tui.rs`) and
the `Enter` tail view (`tail_lines`, same file) read a job's output file as
`String::from_utf8_lossy(&bytes)` and split it with `str::lines()`. That keeps ESC (0x1b), BEL, CR
and the whole body of any OSC/CSI sequence intact, and the line goes straight into
`Line::from(Span::styled(line.to_string(), …))`. ratatui paints a cell's symbol verbatim, so a
background shell or monitor that writes an escape sequence to its output file (a coloured tool, a
downloaded binary's stdout, `curl` output via a redirect, a filename containing ESC) puts those
bytes on the operator's tty on the next frame: OSC 52 rewrites the clipboard, OSC 0 spoofs the title,
`CSI 2J` clears the screen, `CSI ?1049l` tears the alternate screen down. The same unsanitised path
existed in the row's `command` / `last look` heading.

## Fix

- `sanitize_output_line` in `crates/jack-tui/src/tui.rs`: folds every C0/C1 control character out of
  a line (keeping `\t`), drops the introducer and consumes the whole body of each escape sequence
  (CSI runs to its final byte 0x40–0x7e; OSC/DCS/APC/PM/SOS run to BEL or ST `ESC \`; a two-char
  escape consumes its second character), so no part of the payload survives as printable text either.
- `background_preview_lines` sanitises each output line and the `command:` and `last look:` plus
  text (the row's `command` / `activity` come from the producer's command line and can carry ESC).
- `tail_lines` sanitises each tail line.
- Unit test `the_preview_and_tail_strip_control_sequences_from_job_output_460` in
  `crates/jack-tui/src/tui.rs` writes a file containing an OSC 52 clipboard write, an OSC 0 title,
  and `CSI 2J`/`CSI H`, opens the `^B` preview and the `Enter` tail, and asserts that neither frame
  contains ESC, BEL, the OSC 52 payload, the `[2J` parameter text, or the title payload, while the
  printable text around them (`BEFORE_460`, `AFTER_460`) survives. It also puts an escape in the
  row's `command` and asserts the heading carries no control byte.

## Verification

- Jetson (`jetson-agx-orin`, through `~/Documents/tmp/one-at-a-time`):
  `cargo test -p jack-tui --features tui --lib tui::tests::the_preview_and_tail_strip_control_sequences_from_job_output_460 -- --exact`
  → `test result: ok. 1 passed; 0 failed`.
- `the_background_list_previews_the_selected_rows_output_432` still passes.
- `cargo fmt -p jack-tui --check` clean; `cargo clippy -p jack-tui --features tui --all-targets -- -D warnings` clean.
