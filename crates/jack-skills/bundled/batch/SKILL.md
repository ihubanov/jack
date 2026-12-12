---
name: batch
description: Run the same treatment across several items in one pass — a batch job over a list of files, crates or findings — with the bounded concurrency cap, one brief per item, and a verification pass on each result before you rely on it.
---

# Batch — the same treatment over a list, checked item by item

`/batch` is the list-shaped form of a fan-out: N items, one treatment, results collected and each
one verified. Use it when the work is the *same* on every item and only the item differs. Work that
needs a different approach per item is `/orchestrate`; work on one item is neither.

## Build the list FIRST, and show it

The list is the whole job, so it is what fails first. Enumerate the items explicitly — the files,
the crates, the findings — and print the list before dispatching anything. A batch over an unstated
set silently skips whatever nobody enumerated.

Count it. An empty list is a finding, not a no-op: say so rather than reporting a clean run that
processed nothing.

## One brief per item, the same brief

The brief is written ONCE and parameterised by the item. If two items need genuinely different
instructions, that is two batches, not one batch with an exceptional case.

Every brief still carries the goal, the item's path, the check that proves the item done, and the
instruction to verify its own work and say how. An item that cannot carry the check is not batchable.

## The concurrency cap

Keep **three** in flight at most, refilling as finished items are verified. Past that, results
arrive faster than they can be checked and the verification degrades into rubber-stamping.

## Verify each item; collect the failures

Verify against ground truth — run the check, read the output, not the worker's summary of it. Keep
two lists: items verified, and items that failed *with the reason*. A batch is not done while either
list has a hole: an unverified item is not a pass.

Re-run a failed item once with the finding attached. If it fails identically, the brief or the item
split is wrong — stop and re-cut it rather than retrying a third time.

## Report the counts, not a feeling

Report items attempted, items verified, and items failed with their reasons — including what could
not be verified in this environment. "All done" over a list the reader cannot check is not a report.
