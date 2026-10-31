# Provenance — sage — #404 the Windows smoke hangs because the surviving node holds the runner's stdout pipe

**Reproduced** on the private mirror (GitHub Actions `ihubanov/jack`, `.github/workflows/windows.yml`).
The `smoke` step runs two `jack -p` turns through `(& $bin … 2>&1 | Out-String)`. It was green in
**7 s** (`41025045003` @ mirror `06a90169`, both legs), and since the #364 activation merge
(`8a65cb0e`) it hangs for the step's full `timeout-minutes: 8` with **zero output** on every run
(`41031814982`, `41050086618`, `41053696683`, `41057478088`, `41096896524`; job `124204863078`
windows-2025 opened `17:25:16.56Z`, the next log line is `##[error] … timed out after 8 minutes` at
`17:33:16.63Z`). The step's `.github/workflows/windows.yml` blob (`cab28a42…`) is byte-identical in
the green and red mirror trees, so the smoke script is not the delta — the binary is.

**Root cause (read, not inferred from the symptom).** The delta between green and red is #364's
`detach_on_exit` keep-alive (`crates/jack-cli/src/sage_node.rs`): green stopped the node the turn
started, red leaves a first-time-setup node RUNNING after the `jack -p` process exits. Rust 1.86's
`std::sys::pal::windows::process` calls `Command::spawn` → `spawn_with_attributes(default, needs_stdin,
None)`, and its `CreateProcessW` passes `bInheritHandles = TRUE` with **no**
`PROC_THREAD_ATTRIBUTE_HANDLE_LIST` (its own source comments that "once an inheritable handle is
created, *any* spawned child will inherit that handle"; only the stdio it duplicates is serialised by
a mutex). The handle PowerShell hands `jack` for stdout is inheritable, so `sage-gui`, spawned with
startup `stdio = NUL`, still receives a **duplicate of that pipe handle**. While the node lived only
as long as the turn (green), the pipe's write end died with it and `Out-String` reached EOF; with the
node kept alive (#364) the orphan holds the write end, `Out-String` waits forever, and the buffered
output is never shown before the 8-minute kill. `Stdio::null()` alone does not prevent this because
it replaces the child's *three* std handles but says nothing about the other inheritable handles
already in the parent.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-30 | **A long-lived SAGE node must not inherit this process's stdio.** Before spawning `sage-gui serve`, `spawn_detached` clears `HANDLE_FLAG_INHERIT` on the process's own stdin/stdout/stderr handles, spawns, then restores the flags. On non-Windows the plain `Command::spawn` is used unchanged (fork/exec passes only the given stdio). This is what stops a first-time-setup node that outlives the `jack -p` turn from holding the runner's stdout pipe open. | Read at `rust-lang/rust` tag `1.86.0`, `library/std/src/sys/pal/windows/process.rs` (`spawn_with_attributes(..., None)`, `crate::TRUE` for `bInheritHandles`); the green/red delta is the #364 keep-alive (`docs/provenance/sage/364-activation-hold.md`, `detach_on_exit`). Verifiable statically: the YAML is unchanged, `spawn_detached` is used on both platforms, and no Unix behaviour changes. | — | — (CI log) |
| 2026-10-30 | **NOT measured here, and not claimed as a measured root cause on Windows:** that the runner's actual pipe handle is inheritable and is duplicated into the node in the real step. That link is read from the Windows/Rust semantics above plus the green-vs-red delta; it cannot be executed on this host. The behavioural witness is the **first `windows.yml` run at a tree containing this change after the gated mirror sync** — it must print `WINDOWS SMOKE: turn=PASS node=PASS …` and finish in ~10 s instead of timing out. Until that run exists this fragment claims the mechanism, not the cure. | Declared gap; post-merge gate (#404 Done-when) | — | — |
| 2026-10-30 | **Same class, left unfixed and named:** a locally-started `llama-server` embedding tier (`crates/jack-sage/src/embed_server.rs`) is also spawned with `stdio = NUL` and also survives under the keep-alive, so it would leak an inheritable parent handle the same way. It is not the measured hang — the red smoke logs `no embedding tier answered … remote: not configured`, so no embed child exists in CI — and it is out of #404's scope. | Read from the red text-turn stderr (`jack: no embedding tier answered — recall has no semantic tier … remote: not configured`) | — | — |
