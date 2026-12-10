---
name: orchestrate
description: Fan a task out to several subagents under a bounded concurrency cap, give each a self-contained brief, and verify every result before relying on it.
---

# Orchestrate — fan out, then check what comes back

`/orchestrate <task>` splits work across subagents. The two failure modes are a brief that cannot
stand alone and a result taken on trust; this skill is built around both.

## Split along real seams

Cut where the pieces genuinely do not share state: one file each, one crate each, one finding each.
Two agents editing the same file conflict, and serialising them costs more than the fan-out saved.

Do not fan out for its own sake. One delegate task with a clear seam beats three that overlap; if
you cannot name the seam in one line, do it yourself.

## The concurrency cap

Keep **three** in flight at most. Past that the results arrive faster than you can verify them and
the checks degrade. Take a new agent only as a finished one is verified, not as it is dispatched.

## A brief that stands alone

The worker inherits none of this conversation. Every brief carries, explicitly:

- the **goal** and why it matters;
- the **paths** and the seam it owns — and what it must not touch;
- the **check** that proves it done, phrased as a command and the result wanted;
- the instruction to **verify its own work and say how**.

A brief that says "as discussed" or "the usual place" is not a brief. Paste the context in.

## Verify against ground truth, not against the report

A same-model worker shares your blind spots, so agreement proves nothing. For each result:

- run the check yourself, or read the command output the worker pasted — not its summary of it;
- read the diff for the files it owned;
- **spot-check one claim**: pick the load-bearing one and confirm it independently.

If the check cannot be run in this environment, say so and name what is therefore unverified. An
unverified PASS is not a PASS.

## On failure

Send the finding and your fix back to the same worker rather than patching its work silently at the
top level — the worker has the context to do it right and learns the constraint. Re-verify after the
fix. A second identical failure means the seam or the brief was wrong: stop, re-cut it, and say so.

## Report

Say what each agent produced and *how it was verified*, including what could not be. Never report a
fan-out as done on the strength of the workers' own say-so.
