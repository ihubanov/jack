# 911 — an exited MCP child is reaped, not left `<defunct>`

## Observation

Reported live on 0.2.2929, a session up about nine hours: the jack process had `[Xvfb] <defunct>`
and `[npm exec ...] <defunct>` children that had exited seven hours earlier, beside live
`Xvfb :100` and `npm exec <squire>` replacements from a later launch. They came from an earlier
browser-tool launch whose MCP server had been relaunched.

The defect is in `serve`. The child was bound to `_child` for the whole loop with the comment
"held for the whole loop: dropping it would end the server the transport speaks to", but nothing
ever called `wait`. The handle stayed alive, so the pid was never reaped: it sat in state `Z` in
the process tree until the transport itself was dropped. Nothing bounds the transport's life to
the child — the inbox loop below it is keyed on `stdin`, and the caller holds the writer — so an
exited server left exactly the corpse the report describes, for as long as the transport lived.
A session that relaunches an MCP server accumulates one per relaunch.

The process tree is what the operator reads and what the issue asks about, so the row asserts on
`/proc` rather than on the handle: it spawns a server that exits at once, proves the exit by the
request failing promptly (the #309 shape), then requires that no `Z` child of this pid remains.

## Evidence

| Date | What was observed | Where | Files | How verified |
|---|---|---|---|---|
| 2026-12-10 | `serve` held the child as `_child` and never waited, so an exited server stayed `<defunct>` for the transport's whole life | the `_child` binding and the `runtime.block_on` body, `crates/jack-mcp/src/stdio.rs:292` | | read of `serve` and the `_child` comment |
| 2026-12-10 | The reaper is a `wait` on the transport's own runtime, spawned before the loop. It cannot shorten the transport (only the pipes bind it) and cannot race the reader (the reader watches stdout and never waits) | `tokio::spawn(async move { let _ = child.wait().await })` in `serve` | `crates/jack-mcp/src/stdio.rs` | `an_exited_child_is_reaped_instead_of_left_defunct` |
| 2026-12-10 | The scan splits `/proc/<pid>/stat` on the LAST `)` because `comm` is parenthesised and may contain spaces and parens itself | `defunct_children_of_self` in the test module | `crates/jack-mcp/src/stdio.rs` | the row scans a real tree and finds the exit, not a parse artifact |
| 2026-12-10 | `stdin` is taken out of the child at spawn (`child.stdin.take()`), so `wait` dropping its copy cannot close the pipe the writer still owns | `spawn_child`, `crates/jack-mcp/src/stdio.rs:238` | | read, and every existing request row still passes |
| 2026-12-10 | Full `jack-mcp` lib suite green with the change: 23 passed, 0 failed, including the existing fast-exit row (#309) unchanged | | | Jetson run via `one-at-a-time`, `JACKMCP rc=0` |
