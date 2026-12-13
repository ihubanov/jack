# Provenance — tui — #99 background shells are findable

Reported: a running background shell was hard to find. The `run:` footer chip named no key and was
not a mouse target, and a healthy watcher printing every 90 s was labelled `stalled · 5m11s` with
fresh output in its log.

## What was already on trunk

Three of the four halves were already shipped, so this issue's work is the missing WITNESS for each
rather than the feature:

- the chip renders the LIVE `toggle-background-tasks` binding — `irc::act_field` appends
  ` ({key})` (`crates/jack-tui/src/irc.rs`, the `Some(key) => format!("{field} ({key})")` arm), and
  draws no paren at all when the action is unbound;
- a click on the chip opens the same panel — `background_chip_rect` is published from the very
  spans about to be painted (`crates/jack-tui/src/tui.rs`), keyed on the `run: ` prefix;
- a growing log stamps the job's clock — the background shell's 1 Hz sampler calls
  `background.progressed(&job_id)` on a size change and once more on the final sample
  (`crates/jack-tools/src/bash.rs`), which is `touch` on the registry (`crates/jack-core/src/tasks.rs`),
  restoring `Running` and `last_activity_at`. `mark_stalled` only flips entries that are still
  `Running`, so growth clears a flag rather than re-raising one;
- the end-of-turn line names the count and the live chord (or says no key is bound)
  — `background_still_running_line`, emitted from the `TurnFinished` arm only while
  `background_task_count() > 0` (`crates/jack-cli/src/interactive.rs`).

`bash.rs` is the reason the wiring was missed by a `jack-cli` grep: the sampler lives in
`jack-tools` through the `BackgroundShells` trait's default-no-op `progressed`.

## What was missing, and why it needed a pty

The chip's key, its click target and the end-of-turn line had unit coverage only
(`irc::tests`, `tui::tests::clicking_the_run_chip_opens_the_background_panel`, the
`background_still_running_line` cases) — a synthetic `TestBackend`, never the shipped binary on a
real screen. A rect published from a painted row, a live keymap label and a stall clock driven by a
real child's file growth can only be shown end-to-end. `gate102` proved the chord works ONCE
GUESSED; it did not prove the bar advertises it or that the chip is clickable.

Three gates, all reusing `gate102`'s rig (a detached live child, idle arm):

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-13 | The `run:` chip draws the live `^B` beside a detached shell — `run: 1 sh (^B)` — so the one cell that says work is running also says how to reach it; an unbound action omits the paren rather than naming a dead chord | `gate920`, shipped binary through a real pty on a live background job | `docs/spec/tui/` (status bar, `run:` field) | `crates/jack-cli/tests/tui_pty.rs` |
| 2026-12-13 | A mouse press on the `run:` characters opens the same background panel and takes the frame the chord's route takes (composer gone); the click is aimed at the drawn text, not a pinned column | `gate921`, real SGR press at the chip's cell read off the status row | `docs/spec/tui/` (status bar, background panel) | `crates/jack-cli/tests/tui_pty.rs` |
| 2026-12-13 | A shell writing a line every second is never marked `⚠` in the panel while a sibling that printed once and went silent IS — the silent row is the control that keeps the claim non-vacuous. Budget compressed to `JACK_STALL_SECS=2` against a 1 s heartbeat; the flag renders as `⚠` in the row's status column | `gate922`; both halves asserted in one gate | `docs/spec/tui/` (background panel, stall marking) | `crates/jack-cli/tests/tui_pty.rs` |
| 2026-12-13 | A heartbeat reprinting one line costs ONE row in the completion report, not the whole 120-line tail: consecutive identical lines fold to `…  (×N)`, while a mixed log still reads verbatim | `read_tail`'s own test, asserting both the fold and that differing lines survive in order | `docs/spec/tools/` (background completion report) | `crates/jack-tools/src/bash.rs` |

Non-coverage: the 90 s figure itself is held by `tasks`' unit test against a fake clock — the pty
compresses the budget instead, so the gates grade the RATIO and the wiring, not the default value.
The fold is a run-of-identical-lines fold, so a watcher whose heartbeat text CHANGES each tick (a
timestamp on every line) is still emitted in full; `BEAT_1 … BEAT_60` is that case and gate922's
grid shows it verbatim.
