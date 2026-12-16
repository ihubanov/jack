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
