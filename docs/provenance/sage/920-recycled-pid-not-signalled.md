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

## The repro, and what it corrected

The two holes above were found by READING. Reproducing the death then showed that the FIXTURE, not
the shipped `stop()` path, was the sender in this test, and named it concretely.

Method: on the Jetson, `strace -f -e trace=kill,tkill,tgkill` around the whole
`cargo test -p jack-cli --features live-transport --test outcome_reports_695 -- --test-threads 1`
invocation, with **no `setsid`** — the shell, cargo and the test binary share ONE process group,
which is the CI executor's shape. It reproduced:

```
3167337 kill(3167316, SIGTERM)   = 0
3167316 --- SIGTERM {si_signo=SIGTERM, si_code=SI_USER, si_pid=3167337, si_uid=1000} ---
error: ... (signal: 15, SIGTERM: termination signal)
```

The sender is a PLAIN-pid `kill`, not a group `kill(-pid)`. So the group guard is real and worth
keeping, but it was not what killed this test.

`write_sentinel` in this test recorded `std::process::id()` — the harness itself — with no
`starttime` and no `comm`. `stop_locked` gates on `process_matches`, which is liveness-only without
a `starttime`, so the node teardown signalled the very process running the assertions. It fires
AFTER the four ACKs, which is why the run looked complete before dying and why only CI saw it.

The fixture now spawns a `sleep` stand-in and records the full identity a real sentinel carries
(pid, `starttime` from `/proc/<pid>/stat` field 22, and `comm`), and reaps it at the end of the arm.
After the fix the same repro shows `3176316 kill(3176314, SIGTERM)` landing on the stand-in, and the
suite passes 4/4 under the shared group.

A trap worth recording: this test file is `#![cfg(feature = "live-transport")]`. Without the
feature it compiles EMPTY and `cargo test` prints a green `0 passed ... 520 filtered out` (or
`running 0 tests`). Two early repro runs and one whole verification were hollow for that reason.

| Date | Behaviour | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-10 | Under a shared process group the fixture's sentinel named the harness, so teardown SIGTERMed the test binary after its fourth ACK | strace of the live run on the Jetson, `si_pid` in the `SIGTERM` delivery line (`signal: 15`, rc=101) | — | — |
| 2026-12-10 | With the sentinel naming a stand-in `sleep` (pid + starttime + comm), the same repro SIGTERMs the stand-in and the suite passes | same strace after the fix; suite 4/4 under the shared group | — | — |

**Verified by:** the new arm passes, and (2) is exercised by it — the `sleep` leads its own group,
so a mismatched name can only be spared by the name check, not by the group guard. Everything
compiles and formats only in CI on this host (#412).

## The second victim: `vitals_watch_708`

PR #115 stayed red after that fix, in a DIFFERENT test. `vitals_watch_708` carries its own
`write_sentinel` (a private `Home` method), and it had the same defect: `pid: std::process::id()`,
no `starttime`, no `comm`. So the harness was the node there too, and teardown SIGTERMed it.

Reproduced the same way — the whole invocation under `strace -e trace=kill,tkill,tgkill` with no
`setsid`, on the Jetson, `--test-threads 1`, only this file:

```
3424572 kill(3424548, SIGTERM)   = 0
3424548 --- SIGTERM {si_signo=SIGTERM, si_code=SI_USER, si_pid=3424572, si_uid=1000} ---
error: test failed, to rerun pass `-p jack-cli --test vitals_watch_708`
Caused by: process didn't exit successfully: ... (signal: 15, SIGTERM: termination signal)
```

3424548 is the TEST BINARY (`--- rc=101`, and the log's own pid line says so) and 3424572 the jack
child it spawned — a plain-pid kill again, so the group guard of the previous fix is not what this
file needed. `--test-threads 1` is why it reads as a hang rather than a failure: the death lands
mid-suite, the harness prints no `FAILED` line and no panic, and the NEXT test never starts.

The fixture now stands a `sleep` in for the node exactly as `outcome_reports_695.rs` does, recording
pid, `starttime` (field 22 of `/proc/<pid>/stat`, taken after the LAST `)`) and `comm`, and reaps it
after the run. `try_wait` doubles as the proof the CLI left the stand-in alone unless it stopped it.

| Date | Behaviour | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-10 | `vitals_watch_708`'s own sentinel named the harness (pid only, no starttime/comm), so the teardown SIGTERMed the test binary and the next test in the single-threaded suite never ran | strace of the live Jetson run, `si_pid` in the `SIGTERM` delivery line, rc=101 `signal: 15` | — | — |
| 2026-12-10 | The file spawns a `sleep` stand-in carrying pid + starttime + comm and reaps it, matching `outcome_reports_695.rs` | same fixture shape, now applied here | — | — |

