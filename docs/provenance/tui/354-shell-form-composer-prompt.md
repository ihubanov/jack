# Provenance — cli-tests — the shell-form composer prompt (#354)

The `!` prefix puts the composer in **shell mode** (spec §9.2, T-42). #354 replaces the old
colour-only signal with a shell-form prompt lead: `user〄host:~/cwd$ ` (U+3004 separator, green
user/host, blue path, plain `$`), the mode-switching `!` hidden while the command remains, and the
same shell-form lead echoed into the transcript. The separator `〄` is double-width in the primary
rendition; 16-colour, mono rendition and a mono theme fall back to the one-cell `@`. The prompt
width is measured with the renderer's unicode-width so the parked cursor and click hit test agree
with the painted cells.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-15 | The shell-form prompt, its width-aware cursor model, the `@` fallback and the return to the ordinary prompt on backspace pass on the Jetson via `one-at-a-time`. The unit test `tui::tests::shell_mode_shows_the_shell_form_prompt_and_clears_on_backspace` returned `1 passed; 0 failed`, and the pty gates `gate924_shell_prompt_form_and_cursor_column`, `gate354_a_bang_command_starts_one_review_turn_and_shows_the_choice_prompt`, `gate38` and `gate82` returned `4 passed; 0 failed`. | Jetson (`jetson-agx-orin`), `~/Documents/jack-check/src-354sp`, `cargo +1.86.0 test -p jack-tui --features tui --lib -- tui::tests::shell_mode_shows_the_shell_form_prompt_and_clears_on_backspace` → `1 passed; 0 failed`; `cargo +1.86.0 test -p jack-cli --features tui --test tui_pty -- gate354_shell_prompt_form_and_cursor_column gate354_a_bang_command_starts_one_review_turn_and_shows_the_choice_prompt gate38... gate82...` → `4 passed; 0 failed`. `rustfmt --edition 2021 --check` on both touched Rust files → exit 0. | `docs/spec/core/` §9.2 (T-42) | — (`crates/jack-tui/src/tui.rs`, `crates/jack-cli/tests/tui_pty.rs`) |
