---
name: board
description: Track work on Jack's task board — see what is open, claim a task, and advance its status.
---

# Board — Jack's task board

Jack's task board is a **local store**: a task is a row in Jack's own
`<config-home>/tasks/local-tasks.json`, not a SAGE memory, so it never passes through SAGE's memory
judge. A task is never deleted — it moves by **status** (`planned` → `in_progress` → `done`, or
`dropped`). Keeping the record that a thing was planned, claimed, worked and finished is the point
of the board, so "done" and "dropped" replace the record rather than erasing it.

## Reading the board

Use the **`sage_backlog`** tool — the name is kept from the legacy board, but it reads Jack's local
store — to list the OPEN tasks assigned to you. Each line carries the task's `status`, its content
and its `memory_id` (the task id). An **empty** board (a read that succeeded and found nothing) and
a **broken** board (a read that could not be made) are distinct: a read failure is an error you must
surface, never a silent "no tasks".

## Creating and advancing a task

Use the **`sage_task`** tool:

- **create** — pass the task `content` and omit `memory_id`; the task starts `planned`. Pass an
  `idempotency_key` when a retry must not create a second row.
- **advance** — pass the task's `memory_id` and the new `status`: `in_progress` when you claim it,
  `done` when the work is finished, or `dropped` when it should not be done.

## Mid-session recall and feedback

- **`sage_turn`** — record what happened this turn and recall what is relevant, while you work.
  The observed node serves no turn write route, so the call reports the failure loudly instead of
  silently dropping the observation; use `sage_recall` to read and `remember_fact` to record.
- **`sage_reflect`** — after a task, record what went right (`dos`) and what went wrong (`donts`).
  Each half must be one string. The node's validators run first and may refuse a half; the result
  names any half it refused, and a half judged a duplicate of an existing memory is kept rather
  than rewritten.

## When not to use it

The board is for **tracked work that should survive across sessions**, not for ephemeral steps
inside one conversation — use an in-conversation task list for those. And never keep a second task
list on disk beside the local store: a file that can disagree with it and win is a second store,
and is wrong.
