---
name: simplify
description: A diff-scoped quality pass — find reuse that was not reused, dead code, duplication and a wrong altitude in the change, and apply the fixes. Never hunts bugs.
---

# Simplify — make the diff smaller and better, not more correct

`/simplify [target]` walks the change and removes what should not be there. It **applies** its
fixes. The target is the working diff by default; a path or range narrows it the same way `/review`
does.

This skill does not look for bugs. A wrong result is `/review`'s job — here a change that works and
is ugly is exactly the case being fixed. Do not report a defect as a simplification.

## Scope: the diff, and the diff only

Read `git diff` (plus `git diff --cached`), and for each touched file only as much surrounding code
as the edit needs to be judged. A file-wide cleanup in a three-line change is a different MR.

## What to look for

- **reuse** — a helper, constant or type that already exists and the change re-implemented. Search
  before believing something is new; the repo usually has the shape already.
- **dead code** — a branch nothing reaches, a parameter nobody passes, an `Option` that is always
  `Some`, a match arm the change made unreachable.
- **duplication** — the same block twice in the diff, or a copy of an adjacent block that differs by
  one identifier.
- **altitude** — logic parked in a caller that belongs in the callee, or a wrapper that only
  forwards its arguments. Move it down or delete the wrapper.
- **noise** — a comment restating the code, a `rename`-only churn, an import left after the code
  that used it went.

## Apply, then re-judge

Make the smallest edit for each finding and **recheck that the change still does what it did** —
re-read the call sites you touched. A simplification that changes behaviour is a bug, so if one
does, revert it and say so instead of shipping it.

Keep the project's own vocabulary: if the codebase says `resolve`, do not rename it to `compute`.

## Report

One line per finding that shipped — `file:line`, what was removed and the shape it collapsed into.
Then one line per thing considered and deliberately left, so a reviewer sees it was judged and not
missed. Say if the diff was already clean; do not invent work to look busy.

## When not to use it

Not for a whole-file or whole-repo tidy, and not when the change is still being written — simplify a
diff that is finished, otherwise the second pass fights the first.
