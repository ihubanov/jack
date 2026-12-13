# Provenance — tui — #95 gate164 SIGKILLs the session before its scratch guard can run

`gate164_a_prompt_submitted_during_the_startup_load_is_answered_once` quit and dropped its pty in the
same breath: `sess.quit(); }`, which runs `Session::drop`, which disarms the child with `SIGKILL`
(`crates/jack-cli/tests/tui_pty.rs`, the `impl Drop for Session` block). A `SIGKILL` runs no
destructor, so the **session's own** scratch-dir guard — `SessionScratchGuard` in
`crates/jack-core/src/scratch.rs`, a `Drop` that calls `discard_path` — never fired, and the
session's leaf `<TMPDIR>/jack-<uid>/s/<leaf>` stayed on disk after every run.

**This is a gate defect, not a product defect, and the product is what says so.** `scratch::discard`
deliberately leaves the per-uid root and the `s` segment in place ("They may hold another live
session's tree"), so the correct postcondition is "the leaf is gone, the empty skeleton remains".
gate215 — the acceptance gate for this exact leak — already encodes that: its census walks to the
LEAF rather than depth 1 (`fn temp_census_900`), and it waits on two exit observables before dropping
its harness. gate164 had neither the wait nor the census, so it leaked on its own PASS path and
graded nothing about teardown.

**Observation** (measured on a checkout of `origin/main`, feature-matched at
`--features live-transport,tui`, `TMPDIR` set to a private empty directory, `--exact`, one run):

| Build | Result | `LEFTOVER_TMPDIR_BYTES` | What remained |
|---|---|---|---|
| `origin/main`, unpatched | pass | `12324` | `jack-1000/s/bdc42cdb` — the session's own leaf |
| patched (this wait) | pass | `8192` | `jack-1000/s/` — the empty skeleton only |

`LEFTOVER_ETC_BYTES` was `0` on both, so `/tmp` gains nothing either way and the defect is confined
to the session's own `TMPDIR`. Sizes are `du -sb` totals of `jack-*` entries at depth 1; the 8192 is
the two empty directories at 4096 each, the same figure a pristine `TMPDIR` reports for the skeleton.

The wait is on two **suite** observables, `ESC[?1049l` (the alternate screen handed back) then
`wait_process_gone` — not `common::pid_alive`, because nobody `waitpid`s this harness's forked child,
so a zombie keeps `/proc/<pid>` alive forever and that helper never answers.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-13 | A pty gate that quits must wait for the child's real exit (`ESC[?1049l` + `wait_process_gone`) before dropping the harness; `Session::drop`'s `SIGKILL` otherwise skips the child's `SessionScratchGuard` and leaves the session scratch leaf behind | Measured, `--exact`, one run each on `origin/main`: unpatched 12324 bytes with `jack-1000/s/bdc42cdb` present; patched 8192 bytes with the empty `jack-1000/s/` skeleton only, `/tmp` unchanged at 0 both times. Working precedent read in the same file: gate215 waits on both observables before dropping | `docs/spec/tui/` (pty harness exit) | — |
