---
name: review
description: Review a change — a file, a path, a branch, a commit range, or the working diff — and report correctness findings by severity.
---

# Review — correctness review of a change

`/review [target]` reviews a change and reports defects. The argument is the **target**: a file or
directory path, a branch or commit range (`main...HEAD`), or nothing at all — which means the
working-tree diff (`git diff` plus staged changes).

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
