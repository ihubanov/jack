# Provenance — cli-tests — gate126 measures the line discipline on a settled turn (#336)

`gate126_a_tool_command_that_runs_stty_sane_cannot_break_enter_submits` pins #745: a tool command
that reaches the terminal the TUI owns (`stty sane < /dev/tty`) must not leave the pane cooked.
Assertion (b) is the direct measurement — read `lflag` and require ECHO/ICANON clear.

The read was taken as soon as the turn-1 report TEXT appeared. The text is painted well before the
driver leaves its turn sub-loop (the same drift `wait_idle` already exists for, #532), and the
raw-mode restore lands at the turn's END, so on a contended runner the read can beat the restore and
report cooked for a pane that is about to be raw. It never shows alone, only inside a full parallel
suite, and it landed on a run doing something else entirely (#326's hang hunt) — 233 passed, 1
failed, so it reads exactly like a regression in whichever branch happens to be building.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-15 | **Assertion (b) is measured after `wait_idle()`** — the idle row on a SETTLED frame, so the turn sub-loop has returned and the restore has landed. No sleeps: a fixed delay measures the machine. Assertions (a) and (c) are unchanged, so (b) alone passing on an incidental `/dev/tty` failure is still caught by (c) proving the pane drivable. | **Alone it passes on BOTH trees, under the fleet queue:** 3/3 on the branch and 3/3 on current `origin/main` (22e667d24, identical test and features), which rules out a break and leaves contention. **The load is visible in main's own timings** — the same test on main spread 1.22s / 5.25s / 20.64s, so the machine, not the binary, was what moved between runs. **The full suite is where it reds:** the only failure in a 1225s parallel run, at `tui_pty.rs:18440` on `is_raw(lflag)`. | — | — (`crates/jack-cli/tests/tui_pty.rs`) |
| 2026-12-15 | With the settle in place the test holds the spread that used to red it: **5/5 green** through `one-at-a-time` while the fleet queue stayed busy, at 1.30s / 1.32s / 3.06s / 4.69s / 5.98s — a range as wide as main's failing runs, passing on every one. | The 5 runs above: `236 filtered out` each time, `1 passed`, no panic. | — | — |
