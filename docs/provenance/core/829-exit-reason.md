# Provenance — core — #829 exit reason

Append-only. Part of the **core** area index (`docs/provenance/core.md`); see that file for the
area's scope and `docs/provenance.md` for the split index.

## Why this exists

Seven lanes ended together mid-request and the debug log carried a bare `jack-teardown:` line and
nothing else. The teardown half of the log was already complete — per-step costs and stage brackets
— and it still could not answer what ended them. Every other diagnostic says what Jack was doing;
none said what stopped it. The observations below are the ones that established where a cause is
knowable and how each one is reachable.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-10 | No exit CAUSE is recorded anywhere: the only exit diagnostic is stage timing | live run ending with `jack-teardown:` alone; `git grep -rn "last.exit\|lastExit"` matches nothing about process exit (only an unrelated `MonitorExit` field) | — | — |
| 2026-12-10 | The terminating-signal handler records the signal NUMBER only, via the one-argument `libc::signal` form, so the signaller's pid is never available | `sage_node.rs` `record_fatal_signal(sig)` = one `FATAL_SIGNAL.store`; `arm_termination_handlers` calls `libc::signal(sig, record_fatal_signal as …)` | — | — |
| 2026-12-10 | `sigaction`/`SA_SIGINFO` is available but unused in the tree, so delivering `siginfo` is an install change, not a new dependency (`libc` is already a `cfg(unix)` dependency of `jack-core` and `jack-cli`) | `git grep -c sigaction -- crates/` returns nothing; `jack-core/Cargo.toml` target-scoped `libc = "0.2"` | — | — |
| 2026-12-10 | Per-session state lives at `<config home>/projects/<slug>/` and `<config home>/sessions/<pid>.json`; the session id is minted by `session::new_session_id()` and the slug by `session::project_slug()` | `dump.rs` transcript-path rule; `peer.rs` `RegistryEntry` write; `session.rs` `new_session_id` | `docs/spec/session-store.md` §1 | — |
| 2026-12-10 | The `<sessions>/<pid>.json` discovery entry is DELETED on exit by `SessionPeer::cleanup`, so it cannot itself carry a surviving record | `peer.rs` `cleanup` = `remove_file` on socket + `registry_path` | — | — |
| 2026-12-10 | "No more input" reaches the loop as `InputEvent::Quit` from two producers: the live reader's empty queue (EOF) and the headless runner's exhausted list (`-p` completion); they are distinguishable by whether a terminal is attached | `tui.rs` `next_input` `unwrap_or(InputEvent::Quit)`; `headless.rs` `next_input` empty-queue arm | — | — |
| 2026-12-10 | A scope/OOM kill leaves no signal in the victim (the cgroup kills after `SIGKILL`), and the count is readable at `<cgroup path>/memory.events` as `oom_kill` | `cat /sys/fs/cgroup<self scope>/memory.events` → `oom 0` / `oom_kill 0`; `/proc/self/cgroup` `0::/user.slice/…` | — | — |
| 2026-12-10 | An explicit `/exit`, the panic hook and stdin EOF are all reachable in `interactive.rs` and each ends a session for a different reason, so three causes are recordable there | `interactive.rs` `"quit" \| "exit"` arm; `set_hook` closure; the terminal check preceding the TUI | — | — |
| 2026-12-10 | `clippy -D warnings` enforces `missing_docs` on an enum variant's FIELDS, and `self as u8` is a non-primitive cast on any variant-carrying enum — so the atomic cell needs an explicit `const fn disc()`, and every payload field needs its own doc | `cargo clippy --workspace --all-targets -D warnings` on the branch gave `E0605` x11 (`Cause as u8`) and then `missing_docs` x3 at `exit_reason.rs:49,56` | — | — |

## What was built from it

`jack_core::exit_reason` records the FIRST cause only (compare-and-set on a discriminant), stores
nothing but atomics in the signal path, emits `jack-exit: cause=…` through `exit_stage`'s own
enabled-gate, and writes a per-session industry-side record the next start reports once. The
`SA_SIGINFO` handler keeps the plain entry beside it because the TUI's `restore_on_signal` and the
`signal_hook_registry` chain still call the one-argument form.
