# #405: the fitting-notice gate compared the live status verb

## Observed

`accept_835_a_fitting_notice_stays_put` (`crates/jack-cli/tests/tui_pty.rs`) waited for the footer
notice to appear, sampled `notice_part(&sess.status_row())` twice a second apart, and asserted the
two were equal. The main pr-gate run failed on a row pair like

    left:  "jack  . Running  1 monitor (short watch)  esc to interrupt"
    right: "jack   Thinking  1 monitor (short watch)  esc to interrupt"

The notice (`1 monitor (short watch)`) did not move. The row's verb changed between the two reads:
`Running` is `TOOL_VERB` (`crates/jack-tui/src/status.rs:505`), chosen while a tool call is in
flight (#437), and `Thinking` is the per-turn `SPINNER_VERBS` word. `notice_part` stripped the
spinner only when one of `SPINNER_VERBS` followed it, so on `Running` frames the three-cell spinner
survived (its ASCII `.` is kept by the ASCII filter) and the verb word itself — ASCII — was kept in
the notice string too.

## Fix

`notice_part` now drops the verb with the spinner: a spinner run is recognised against the whole
verb set (`SPINNER_VERBS` plus `TOOL_VERB` and `POOL_WAIT_VERB`) and the run, the gap and the verb
are skipped. The notice's own words and position remain the only thing compared, as the gate's
name claims.

## Verified

Jetson (`one-at-a-time`, `--features tui`, 3 runs of the gate at main `c49399b8e` before the fix):
all 3 passed (the flake did not reproduce in three runs); the defect is pinned by the recorded CI
row pair above. Touched test re-run after the edit is recorded in the PR.

## Follow-up (same issue, `by-jack/405-fitting-notice-span`)

Dropping the verb from the compare left the same class of flake one step down: the gate still
compared the WHOLE footer row (`notice_part`), and the row carries the spinner, the verb, the
elapsed clock, the token counts and the `1 monitor (…)` chip as well as the notice. The row pair
from the main gate showed that the wait itself could be satisfied by the `1 monitor (short watch)`
chip before any live notice had been painted:

    `accept_835_a_fitting_notice_stays_put` waited for `status_row().contains("short watch")`,
    which the monitor chip and the live notice both satisfy.

The gate was rewritten to compare only the live-notice SPAN: `notice_span(&row) -> Option<(usize,
String)>` finds the bracketed `[background shell <id> ("…") update]` report, returns its starting
character column and its text, and the test waits for that span to exist (not for a substring that
any chip can satisfy) and asserts the span is unchanged, in place, one second apart. Character
column, not byte offset: the spinner's ring glyphs are multi-byte and differ per frame, so a byte
offset would move under the notice on its own.

### Observed on the first foreground run (the gate's premise was false)

With the span helper in and the description still `short watch`, 3 of 3 Jetson runs failed BLOCKED
with the row showing a SCROLLED notice:

    row = "[background shell monitor-1a2807aebeb-0 (\"short watch\") u…"
    row = "…ground shell monitor-1a2807c9486-0 (\"short watch\") updat…"

The bracketed report is `[background shell monitor-<11 hex>-<seq> ("<desc>") update]` = 52 + desc
chars; at 120 columns the marquee slice is `bar.min(floor.max(MIN+2)).saturating_sub(2)` = 58 cells
(`MARQUEE_MIN_COLUMNS = 12`). `short watch` is 10 chars → 62 + the two `…` marks → 63 cells, so the
notice OVERFLOWED and the marquee scrolled it. The gate had never been testing a fitting notice: its
wait `status_row().contains("short watch")` was satisfied by the `1 monitor (short watch)` chip
before the live notice arrived, and its two reads usually landed on the same marquee frame, which is
why it passed most of the time.

### Fix after the run

The description is now `wait` (4 chars → 56-cell notice, 2 cells inside the 58-cell slice), so the
notice genuinely fits and `notice_span` sees its closing `]`. The wait now requires the notice span
itself, so the monitor chip can no longer satisfy it.

### Verified

Jetson (`one-at-a-time`, `--features tui`, foreground, rust 1.86.0, `CARGO_TARGET_DIR=…/target-405s`,
each run in the queue): `accept_835_a_fitting_notice_stays_put` — **3 passed; 0 failed** (rc=0 each,
6.5 s each), `rustfmt --edition 2021 --check crates/jack-cli/tests/tui_pty.rs` FMT_OK. Before the
description change the same gate was 0/3 (the observation above).
