# #120 part 2: independent read-only graph nodes run concurrently, up to the cap

## Observation

The #120 census of graph runs found the operator waiting on subtasks that ran strictly
one-at-a-time. In the scheduler, `safe_round` classified every ready subtask from its declared
`write_set` alone:

* a declared **empty** `write_set` → reader, any number may share a round;
* a declared **non-empty** `write_set` → writer, at most one non-isolated per round;
* **no `write_set` at all** → *undetermined*, and the round collapses to a single row.

The census showed the third arm was the one real plans land in. `TodoWrite` omits `write_set`
outright for any item that declares none, so the subtask records the operator's sessions produced
carried no `write_set` — and every read-only row of such a plan was classified undetermined and
serialised. The "readers many, writers one" rule existed in the code (and in a test,
`readers_run_wide_up_to_the_cap`) and never fired on a real plan, because nothing in a real plan
was ever an "empty array" reader.

## Red, then green

`two_independent_read_only_nodes_share_one_round` builds two independent subtasks that each carry
`kind: "investigate"` and no `write_set` at all, and asserts one round retires both (`done == 2`,
`pending == 0`, and the peak in-flight executors measured inside the executors equals the cap).
At the pre-fix commit it fails with `done=1 pending=1 max_width_used=1` — one-at-a-time. With the
fix it passes, and the whole `graph_workers::tests` module passes (34 passed, 0 failed).

The test carries a second, scope arm: two rows with neither a kind nor a write set must still
serialise (`done == 1, pending == 1`). Without that arm, a fix that simply read a missing
`write_set` as empty would pass the first assertion and delete the rule that keeps two
shell-capable writers out of one checkout.

## The rule this fix holds

A subtask's read-only-ness is read from the **typed** `SubtaskKind` the planner stamps on the
node (`fields["kind"]`, assigned by code in `crates/jack-tools/src/todo.rs` via
`SubtaskKind::assign`), never from its prose:

* `kind == Investigate` → **reader**. Its whole work is obtaining information; any number may run
  in one round alongside each other, bounded by the cap.
* `Check` is deliberately **not** admitted as read-only even though it asks for no change: a test,
  build or script writes build outputs and fixtures, which collide in a shared checkout exactly as
  two writers do.
* `Edit` asks for a change → writer (unchanged rules: at most one non-isolated per round, or its
  own worktree when it declares `isolation: "worktree"`).
* neither a `write_set` nor a kind → abstention, still *undetermined*; the round still collapses to
  one row. Absence is not permission.

Write nodes stay serial until `write_set` is declared, exactly as before — this change widens the
round for typed readers only.

## Why the type, not the text

Whether a subtask is a reader is a property of the record the planner wrote, not of any sentence
in its brief: the same typed source and the same typed flag #765 reads. No scan of the brief's
prose is involved.
