# Provenance — tui — #24 a live monitor on the background-tasks surface

A live `Monitor` watch is a row of the `ctrl+b` background surface, labelled with the `description`
it was armed with, and one watch is stoppable by name without stopping the others.

The row is NOT a `TaskRegistry` entry, and that part is unchanged and deliberate: a monitor is a
detached shell that never polls a stop token, so a registry entry would be addressed by a key that
cancels the wrong thing (`crates/jack-cli/src/monitor_relay.rs`, "What this deliberately does NOT
do"), and it would also hold `-p`'s end-of-run wait open for the script's whole life. The row is
published on the monitor sink's own event instead, carrying `KIND_MONITOR` — a kind the row struct
names for exactly this, because the STOP path differs from a child's and so does the opened view.

The panel is fed by concatenation, not by the registry:
`Tui::background_panel_rows` clones `background_rows` and then extends it with `monitor_rows`
(`crates/jack-tui/src/tui.rs`), and `UiEvent::MonitorsChanged { count, rows }` writes `monitor_rows`
while re-clamping the cursor into the live set, so a watch that exits under the open panel cannot
leave the stop key aimed past the end. The status row carries `monitor_labels` beside the count, so
several live watches are distinguishable rather than a bare figure.

The stop is per-row. `ctrl+x` resolves the selected row at key time and sends
`InputEvent::StopBackgroundRow` with that row's id and kind; `stop_background_row` branches on
`kind == KIND_MONITOR` to `monitors.stop_one` and otherwise to `tasks.cancel`, then says on the pane
which noun it stopped. The panel teaches that chord from the live keymap rather than hard-coding it,
so a rebind is named under its new key and an unbind drops the hint. `ctrl+k` → `stop_all` remains
the session-wide instrument and is untouched: `ctrl+k` ends everything, `ctrl+x` ends the one row.

**Observation** (on a checkout of `origin/main` `fca5f7e7e`, feature-matched at
`--features live-transport,tui`, `--exact`, one filtered run on the Jetson):

| Run | Result |
|---|---|
| `gate117_a_live_monitor_is_listed_and_stoppable_from_the_background_surface` | `ok`, `test result: ok. 1 passed; 0 failed; 230 filtered out`, 1.86s |

The gate asserts three things in order: the label on the STATUS ROW specifically (a label elsewhere
could be the transcript echoing the tool call), the label plus a per-row status on the opened panel,
and the `ctrl+x` stop ending that one row with the pane naming what it stopped — then the panel
closing because the row that held it open is gone.

What was actually stale at that commit was the written record, not the behaviour: §7 of the spec
page still listed both capabilities as known divergences ("not driven by a monitor", "no per-watch
stop"), and two source comments still said a monitor is not a row. The spec bullets are now struck
through and restated as established, and both comments corrected.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-13 | A live monitor is a labelled row of the `ctrl+b` surface and is stoppable by name with `ctrl+x`; the row travels on the monitor sink's `KIND_MONITOR` event, not on the task registry, and the status row names the live labels beside the count | Measured on `origin/main` `fca5f7e7e`: `gate117_a_live_monitor_is_listed_and_stoppable_from_the_background_surface` passes (`1 passed; 0 failed; 230 filtered out`, 1.86s), asserting status-row label, panel label + status, and a per-row stop that names its noun | `docs/spec/tools/monitor.md` §7 | — |
