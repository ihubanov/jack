# Provenance — core — the planner frontier ignores rows that predate the newest brief (#581)

Observed 2026-12-18 23:38Z, session `db8bf6cc` (0.2.4399, pid 2801987). A resumed session that had
earlier worked #120 ran the planner on an inference trigger logged as
`jack-planner: inference trigger=blocked ready=0 stalled=10` and dispatched three graph subtasks
from the old task's graph — `/tmp/cmp120`, `git fsck lost-found`, `grep 'PIECE A'` on the Jetson —
while #120 was already merged and the live task was #384/#570.

Cause: `Frontier::of` counted every `blocked`/`exhausted` subtask into `settled`, including rows
left over from an earlier brief, so `ready=0` still reported `stalled=10`. `branches()` is
`ready > 1 || stalled > 0`, so the gate answered `Decision::Planner` on a frontier with nothing in
it, and the planner spent an inference and dispatched workers on stale rows. The worker pool
already refused those rows (`graph_workers::stale_filtered`); the frontier was the last place they
could still branch.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-19 | `Frontier::of` filters both its `ready` and `settled` sets with `graph.stale_subtasks_for(graph.brief_ms())`, so rows that predate the newest brief contribute to neither count: a graph whose subtasks all belong to a previous brief reports `ready_total() == 0`, `stalled() == 0` and `Split::Collapse`, and spends no planner inference. With no brief recorded (`brief_ms() == 0`) the stale set is empty and the frontier is unchanged — an exhausted row still counts as stalled. A row the operator resumed after the brief carries a fresh state record and is not stale | GREEN on `jetson-agx-orin`: `cargo test -p jack-core --lib -- planner::tests` — 63 passed, 0 failed, including the three #581 arms `stale_exhausted_rows_from_an_earlier_brief_do_not_branch_the_frontier`, `a_row_resumed_after_the_brief_is_still_a_frontier` and `without_a_brief_an_exhausted_row_still_counts_as_stalled`; `rustfmt --edition 2021 --check crates/jack-core/src/planner.rs` clean | `docs/spec/graph/planner.md`, `docs/spec/core/graph-workers.md` §3 | `crates/jack-core/src/planner.rs` (in-crate unit fixtures) |
| 2026-12-19 | The filter is right and the `agent::tests::a_branching_frontier_spends_exactly_one_planner_turn` fixture was stale: `quarantine_superseded` records a `Brief` at the arriving turn (wall clock when the journal holds none), so that test's rows stamped `ts: 1`/`ts: 2` predated it and the frontier correctly read them as an earlier brief's work — `split.calls()` was 0 where it asserts 1. `journal_with_ready` now journals `Brief { ts: 10 }` before the rows and stamps the nodes at 15 and the `Running` state at 20 | GREEN on `jetson-agx-orin`, tree `Documents/jack-tests/src-588-planner-stale`: `cargo test -p jack-core --lib -- a_branching_frontier_spends_exactly_one_planner_turn` → `1 passed; 0 failed` (rc 0); `cargo test -p jack-core --lib -- planner::tests` → `63 passed; 0 failed` (rc 0); `cargo test -p jack-core --lib -- a_fresh_brief_is_decomposed_on_arrival a_linear_frontier_spends_no_planner_turn` → `2 passed; 0 failed` (rc 0) | `docs/spec/graph/planner.md` | `crates/jack-core/src/agent.rs` (`journal_with_ready`) |
