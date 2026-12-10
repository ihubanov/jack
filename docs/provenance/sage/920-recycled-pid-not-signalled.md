# Provenance — sage — #920 a recycled pid is not signalled

The reported failure is an OBSERVATION, not a design note: in pipeline 14082's `test` job the
`outcome_reports_695` test BINARY died of a SIGTERM (signal 15) immediately after
`node_reattach_733` passed, while `crates/jack-cli/src/sage_node.rs` was unchanged in that window.
A test binary killed by a signal its own crate never sent to it means a stop path signalled a
process it did not start — in CI the "spawner's parent" is the harness.

Two holes in the shipped check were established by READING the tree, not by guessing:

1. `process_matches(pid, starttime)` (`crates/jack-cli/src/sage_node.rs`) falls back to `true` for
   a bare live pid when `starttime` is `None`. That is the shape of every sentinel written before
   #218 and of any host where `proc_starttime` cannot answer, so the recorded-pid check is
   liveness-only there and a recycled pid reads as the node.
2. `terminate_managed` and `kill_managed` (`crates/jack-cli/src/sage_node.rs`) send
   `libc::kill(-pid, …)` unconditionally. A negative pid addresses the GROUP whose id is that
   number, which is the child's own group only when the child leads it — `process_group(0)` is set
   at `crates/jack-sage/src/placement.rs:1027` for the device probe, but NOT on the node spawn
   path here. Otherwise the signal reaches whichever group owns that id, which under
   `systemd-run --scope` is the scope and for a plain child is the spawner's own group — the
   harness's group in CI.

The fix keeps `getppid()` out of the decision, per the brief. The node's `comm` is recorded into the
sentinel beside its `pid`, so identity is answered positively and from the record itself:
`recorded_process_matches` requires the same start time AND the same name. `leads_its_group` reads
`pgrp` from `/proc/<pid>/stat` and the group form is used only when the pid genuinely leads.

The new arm in `crates/jack-cli/tests/sage_node_signal.rs`
(`a_recycled_pid_is_not_signalled`) stands a plain `sleep` in as the recycled pid, writes a
sentinel naming it with NO `starttime` — the exact shape liveness alone accepted — and asserts it
is SPARED when the recorded name differs, then STOPPED when the name matches. The second half is
what stops the arm passing against a check that never matches anything.

| Date | Behaviour | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-10 | A sentinel naming a live pid with no `starttime` and a non-matching `comm` is left unsignalled by `jack sage stop`; the same pid with a matching `comm` is stopped | observed CI signal death (pipeline 14082, `test`, `outcome_reports_695` after `node_reattach_733`); both holes read in the tree at the sites named above | — | — |
| 2026-12-10 | `kill(-pid)` is issued only when `pgrp == pid`, read from `/proc/<pid>/stat` field 5 | tree read: `process_group(0)` is set on the placement probe (`placement.rs:1027`) but not on the node spawn | — | — |

**Verified by:** the new arm passes, and (2) is exercised by it — the `sleep` leads its own group,
so a mismatched name can only be spared by the name check, not by the group guard. Everything
compiles and formats only in CI on this host (#412).
