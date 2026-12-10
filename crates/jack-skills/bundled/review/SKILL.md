---
name: review
description: Review a change — a file, a path, a branch, a commit range, or the working diff — at an effort level, reporting correctness findings by severity, and apply them on request with --fix.
---

# Review — correctness review of a change

`/review [target] [level] [--fix]` reviews a change and reports defects. The **target** is a file or
directory path, a branch or commit range (`main...HEAD`), or nothing at all — which means the
working-tree diff (`git diff` plus staged changes).

## Effort levels

The level sets how hard the review looks, and defaults to `normal`. State it in your first line so
the depth is on the record.

| Level | What it means |
|---|---|
| `low` | the diff only, one pass, blocking findings only — nits are dropped silently |
| `normal` | the diff plus the enclosing functions, all three severities |
| `high` | call sites, tests and the spec the change serves; search beyond the touched files |
| `max` | every path through the touched code, the sibling code it should match, and the failure modes a check would have to catch |

`max` is for a change to something that must not break (auth, persistence, a protocol). It is not a
default: it costs a session's worth of reading.

## `--fix`

With `--fix`, **apply** each finding you reported instead of leaving it — smallest edit per finding
— and re-check that the change still does what it did. Fix blocking and should-fix always; fix a nit
only when the edit is contained (naming, a stale comment), and leave one that would churn the diff.

Without `--fix`, report and stop. Never apply fixes the user did not ask for.

## Establish the change first

A review is only as good as the change it reads. Get the actual bytes before judging anything:

- no argument — `git diff` and `git diff --cached` in the current worktree
- a path — `git diff -- <path>`, plus the file itself for surrounding context
- a branch or range — `git diff <range>`
- a whole file with no diff — review the file as it stands

State **what you are reviewing** (target, commit range, files touched) in your first line, so a
misread target is visible immediately instead of buried under findings.

## What counts as a finding

Rank by severity, and say which is which:

- **blocking** — a wrong result, a crash, a security or data-loss risk, a broken invariant
- **should-fix** — a real bug on an uncommon path, a missing check at a system boundary
- **nit** — naming, style, or a comment that no longer matches the code

For each finding give `file:line`, the **mechanism** (why it is wrong, not just that it looks odd),
and the smallest change that fixes it. A finding with no mechanism is a guess — find the mechanism
or drop it.

## Delegate the self-contained parts

- **`Explore`** (read-only) to locate call sites, tests, and the spec a change is meant to satisfy.
  Give it one search question per call.
- **`verification`** (read-only, adversarial) once a non-trivial change is in view: pass the target,
  the files changed, and **the diff pasted into the `prompt`** — the Agent tool has no diff
  parameter, so the change has to travel as text.

Read-only sub-agents have no Agent tool, so never instruct one to delegate further.

## When not to use it

This is a review, not a fix: report findings and leave the change alone unless the user asks for the
fix in the same breath. For a vulnerability-focused pass — credentials, injection, permissions —
use `/security-review`, which carries its own checklist.
