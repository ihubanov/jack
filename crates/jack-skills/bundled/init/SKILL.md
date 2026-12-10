---
name: init
description: Write the project's instruction file (JACK.md) from the codebase — build and test commands, layout, conventions — or adopt the instruction file a project already carries instead of duplicating it.
---

# Init — the instructions file a fresh session needs

`/init` writes `JACK.md` at the project root: what a session that has never seen this codebase must
know before touching it. Read the code first; every line must be earned by something in the tree.

## Adopt before you write

Look for `AGENTS.md` or the project's own instruction file first. If one exists it is the
project's real instruction file and already read by sessions — **adopt it** (write nothing, or add
a `JACK.md` that points at it) instead of producing a second file that can disagree and win. Only
write `JACK.md` when neither exists.

## What earns a line

- **build** — the exact command, from the project's own files (`Cargo.toml`, `package.json`,
  `Makefile`, `justfile`), not from a general habit
- **test** — how the project is tested, and where the tests live
- **layout** — what the top-level directories are actually for, one line each, read from the tree
- **conventions** — what the code already does and a newcomer would violate: error handling, module
  comments, naming, where a new feature goes
- **gates** — a linter, a formatter, a policy script the project runs on every change
- **host rules** — a no-local-build policy, a remote target, anything that is true of this machine

## Keep it short and true

The file is read at the start of every session, so length is a cost and a wrong line is a trap. Aim
for what fits on a screen. Prefer "`cargo test -p jack-core`" to a paragraph about testing.

Do not document what the code says better than a comment could, and never invent a convention — if
the tree is inconsistent, say it is inconsistent rather than picking the one you saw first.

## Verify the commands you write

Run each build and test command (or read the CI file that runs it) before putting it in the file. A
command that does not work is worse than an absent one, because a fresh session will trust it.

## Report

Say which file you wrote or adopted, list the commands, and name anything you could not verify.
