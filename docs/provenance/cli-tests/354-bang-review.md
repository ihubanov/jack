# Provenance — cli-tests — the `!` review turn (#354)

`!<cmd>` (T-42, spec §9.2) has always run locally and shown its output as notices, leaving the
model blind. #354 adds ONE review turn after the command: the command, its exit status and its
bounded stdout/stderr travel to the model in `bash-input` / `bash-stdout` / `bash-stderr` /
`exit-code` blocks, and the model explains the result and offers next steps through the existing
`AskUserQuestion` choice UI. `JACK_BANG_REVIEW` is ON by default; an explicit falsy value restores
the local-only behaviour.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-15 | The unit gates and the pty gate pass on the Jetson via `one-at-a-time`. The six unit tests in `interactive::tests` (switch default/falsy, head-tail bounding with marker, tagged-block prompt, interrupted marker, enabled/disabled review text, separate streams + combined rendering) returned `6 passed; 0 failed`. The three pty gates (`gate38` with `JACK_BANG_REVIEW=0`, `gate82` with `JACK_BANG_REVIEW=0`, and `gate354` with the switch default ON) returned `3 passed; 0 failed`. | Jetson (`jetson-agx-orin`), `~/Documents/jack-check/src-354`, `cargo +1.86.0 test -p jack-cli --all-features --bin jack -- <names>` → `6 passed; 0 failed; 1101 filtered out`, exit 0; `cargo +1.86.0 test -p jack-cli --all-features --test tui_pty -- gate38_a_bang_prefix_runs_a_shell_command_in_the_session_and_never_reaches_the_provider gate82_a_stray_tty_write_does_not_survive_an_idle_redraw gate354_a_bang_command_starts_one_review_turn_and_shows_the_choice_prompt` → `3 passed; 0 failed; 235 filtered out`, exit 0. `rustfmt --edition 2021 --check` on both touched Rust files → exit 0. | `docs/spec/core/` §9.2 (T-42) | — (`crates/jack-cli/src/interactive.rs`, `crates/jack-cli/tests/tui_pty.rs`) |
