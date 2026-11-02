# Provenance — sage — #436 the task submit / task-status write routes are removed

**Provenance class: `own design` (operator ruling, no reference source).** The operator's #436
ruling (2026-11-02) moves tasks out of SAGE memory; this fragment records the **removal** of the
two write routes Jack previously used. The observed routes themselves stay documented as historical
background in `docs/spec/sage/sage-client.md` §5 (they were captured under #382), but Jack no longer
emits either.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-02 | **No `POST /v1/memory/submit` with `memory_type:"task"`.** `HttpSageTransport::submit_body` returns `SageError::Malformed` for a task-tier record **before** the write lock, signing, or HTTP. `create_task`, the task idempotency-key derivation, and the `task_status:"planned"` submit field are gone. | `a_task_tier_submit_is_refused_before_it_reaches_the_node` (`crates/jack-sage/src/wire.rs`): a scripted recording server sees **zero** requests, and the error names the local store. **Measured in CI only** — this host never compiles. | `docs/spec/sage/sage-client.md` §5.1 | — |
| 2026-11-02 | **No `PUT /v1/memory/{memory_id}/task-status`.** `advance_task` and the `TASK_STATUS_ROUTE`/`TASK_STATUS_SEGMENT` constants are gone; a direct `call("sage_task")` on the wire is a loud `Transport` error naming #436 instead of falling through to a route. | `task_tools_are_not_on_the_wire` (`crates/jack-sage/src/wire.rs`): both task tools error and the recording server's request log stays empty. **Measured in CI only** — this host never compiles. | `docs/spec/sage/sage-client.md` §5.1 | — |
| 2026-11-02 | **The legacy board read survives only for migration.** `HttpSageTransport::legacy_task_rows` wraps the private signed `GET /v1/memory/tasks` read; it is called once by the first live session to import old rows. The ordinary `call("sage_backlog")` route is a loud #436 error, and the CLI serves the board from `jack-tasks`. | `the_legacy_migration_read_returns_the_tasks_envelope` and `task_tools_are_not_on_the_wire` (`crates/jack-sage/src/wire.rs`). **Measured in CI only** — this host never compiles. | `docs/spec/sage/sage-client.md` §5.1 | — |
