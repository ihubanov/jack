---
name: parallel-work
description: How to keep the team moving in parallel instead of serializing on each other. Contract-first, stub over wait, async bus, worktree isolation. Use before starting work or whenever you feel blocked on another session.
---
# /parallel-work — do not block on a non-blocking task

The team runs **concurrently**. Serializing on another session is the default failure mode;
avoid it.

**Rules**
1. **Contract-first.** Before parallel work on dependent crates, the owning role publishes the
   trait/interface (e.g. `Provider`, `Tool`, `Ui`, `SessionStore`) as a small PR. Everyone then
   codes against the interface, not the implementation.
2. **Stub over wait.** If you need a function another crate hasn't written yet, code against the
   trait and use a stub/mock locally. Never idle waiting for another session.
3. **`Blocked by:` means *truly* blocked.** Use it only for a real dependency (e.g. an interface
   that does not exist yet). "That session is busy" is **not** a blocker.
4. **The bus is async, not RPC.** A message on `jack.review`/`jack.blocked`/`jack.plan` is
   fire-and-forget — post it and **keep working**; pick up the reply when it lands. Never send
   and block.
5. **Worktree isolation.** Each session works in its own git worktree and branch, so file-level
   contention is zero. The Architect resolves merge conflicts on integration.
6. **Pull from `Ready`, never `Blocked`.** `/next` selects only `state::ready` issues in your
   area — which means anything you can start *now*, not anything that happens to be next.
7. **Parallel-safe milestone ordering.** M0 (spec) goes wide first so many crates can start
   behind interfaces at once; the Architect sequences only what genuinely must be serial.
