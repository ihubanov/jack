# Provenance — tools — #463 Monitor streams to a real ending; a background job ends with its tree

**Provenance class: `own design` (no reference source).** Both behaviours are Jack's own tool
layer (#431's `Monitor` sink and `run_in_background`), observed by the J1 dogfood lane on Jack's
own session store (`~/.jack/monitor/*`, `~/.jack/jobs/*`, the session transcript and debug log).
There is no reference capture for this seam; every cite below is Jack's own code and its tests.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-04 | **A monitor window is progress, not a completion.** `CompletionNotification` now carries `terminal: bool`; `MonitorRelay::event` sets it from `event.exit.is_some()`, and `folded()` renders a non-terminal report as `update` (terminal keeps `completed`/`failed`). Before this, every window was folded to the lead as `[background subagent <id> ("…") completed]`, so the lead stopped watching after the first sample while the script kept printing — measured in the #437 session: the lead folded `monitor-1a1a4192d78-4 … completed` at `01:08:11Z` while that job's log kept growing to `01:09:29Z`. The durable report log now persists **endings only**; missing `terminal` in an older record decodes as terminal. | `a_mid_stream_window_is_not_folded_as_a_completed_job` and `the_terminal_event_is_still_folded_as_a_completed_job` (`crates/jack-cli/src/monitor_relay.rs`); `a_watch_streams_every_line_until_the_command_exits` (`crates/jack-tools/src/monitor.rs`) streams two lines past a test-owned gate and closes on the real exit. **Measured in CI only** — this host never compiles. | `docs/spec/tools/monitor.md` §5 | — |
| 2026-11-04 | **A `run_in_background` job ends with its process tree, not its launcher shell.** After the direct shell exits, `spawn_background` waits for every member of the job's process group to leave the running state (the foreground #446 predicate), then reads the output tail. Before this, a command that forked the work (`( loop ) &`) announced completion at the launcher's exit, with an empty tail — the live child still held its output — and the group SIGKILL that followed destroyed it. `TaskStop` still ends the job early by signalling the group. | `a_background_job_waits_for_its_process_tree_before_reporting` (`crates/jack-tools/src/bash.rs`): the loop cannot exit until the test creates its gate file, so "no completion while it is still running" is control flow, not a sleep; the released tail must carry the loop's last line. **Measured in CI only** — this host never compiles. | `docs/spec/tools/bash-tool.md` §1 (`run_in_background`) | — |

**Scope, stated as a limit.** The observed #463 session also shows both monitors dying at one
instant (`01:09:2xZ`) with no terminal event in the debug log. That is the pre-existing,
separately-documented coarseness of `kill_live_children` (a foreground interrupt signals **every**
live shell group, #371), not this fold defect; it is left unaddressed here rather than bundled.
