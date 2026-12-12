# Provenance — tools / a background dispatch is replayable conformance, not only a PTY gate (#65)

Provenance for T06's deterministic layer (`ops/parity/COVERAGE.md` §A T06, §C.1 item 1): a
`Monitor` dispatch must be pinned by a fixture, not only by the two real-PTY gates. **No reference
product was launched for any row below** — every row is an observation from Jack's own tree, its own
binary, and its own report channel.

**Why a new `kind`.** Every existing driver (`cli`, `tool`, `wire`) terminates with the process, so
none can observe a background job: by the time the process is gone, a dispatch's mid-stream window
and its terminal report are both history. `--invoke-tool Monitor` can only ever reach the unwired
refusal (`invoke-monitor-unwired`, which stays active for that reason). The `dispatch` driver runs
one `-p` turn and asserts across the turn rather than after it.

**The gap re-measured here, not quoted.** At `ab81bf239` the tree holds **94 manifests — 70 active,
24 pending** and **none names `Monitor` or `BashOutput`**; the issue's own figures were taken at
`489c106b` and were stale.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-12 | **A `-p` turn really dispatches: the relay is installed unconditionally, not only under the TUI.** `turn.rs:3803` registers `MonitorTool` against a `MonitorRelay` for every turn, and `SpawnHandle::shell` is what the deposit uses; a first replay against a stub gateway armed a watch and produced its window and its terminal report with no TUI in sight. | a real replay of `monitor-dispatch.meta.json` on `jetson-agx-orin` against a stub gateway | `docs/spec/tools/monitor.md` | `tools/monitor-dispatch.meta.json` |
| 2026-12-12 | **The arm result's `data` never reaches the model — only its `content` does.** A first cut asserted `"background":true` and `"liveWatchCount":1`; the replay failed both, because `data` is a transcript-level `toolUseResult` (`session.rs:1162`) while the request carries content. The case now asserts content only: `in the background (`, the wake promise, and `Live watches (1):`. | the replay failing exactly those two needles, then the content needles passing on the same run | `docs/spec/tools/monitor.md` | `tools/monitor-dispatch.meta.json` |
| 2026-12-12 | **A monitor report was recorded as `kind: "subagent"`; a real shell job records `"shell"`.** Found by the `kind` needle: `monitor_relay.rs:662` deposited via `SpawnHandle::new`, which hard-defaults to `SpawnKind::Subagent`, while `shell_jobs.rs:114` and `watch_relay.rs:42` deposit through `SpawnHandle::shell`. A resumed session therefore could not tell a watch from a child agent. Fixed at the deposit site. | the replay's own report (`kind='subagent'`), against the two call sites that set `shell` | `docs/spec/tools/monitor.md` | `tools/monitor-dispatch.meta.json` |
| 2026-12-12 | **One dispatch leaves exactly one terminal record, and a later request carries the window while the script is alive.** The script sleeps past the 5 s sample, so a build that only notified on exit cannot pass; the terminal `finished: exit code 0` is asserted to appear exactly once, not as a repeat of the window. | the replay passing both arms | `docs/spec/tools/monitor.md` | `tools/monitor-dispatch.meta.json` |
