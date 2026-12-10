---
name: remember
description: Save a fact or ruling into memory at the right scope — project or user — so a later session recalls it instead of re-deriving it, and recall before you assume.
---

# Remember — write the thing down where it is still true later

`/remember <what>` stores a durable fact: a decision and its rationale, a non-obvious config value, a
constraint you established, an entity relation. The point is that a *later* session gets it back
instead of repeating the work that produced it.

## Recall first

Recall before you store. A second fact that contradicts the first leaves both, and the newer one
does not automatically win. If the recall finds an existing entry, either leave it alone or stage a
replacement naming the old one — never a silent duplicate.

## What is worth storing

Store what the code and the repository do **not** already record: why a choice was made, what was
tried and abandoned, an environment quirk, the reason a limit exists. Do not store a file path the
tree already contains, or a procedure — that is what a **skill** is for (`/skillify`).

**One fact per call.** The record tool takes a single fact plus a `source`; two unrelated statements
in one call come back as one blob nobody can rank.

## Scope

Pick the narrowest scope that is still true:

- the **project** scope when the fact is about this repository — its build, its lanes, its rules;
- the **user** scope only when it holds across repositories.

Default to the project. A user fact that is really a project quirk follows you into the next
repository and misleads there.

## Staging, not writing

The record is staged on the turn and committed at the verified end of it, so a turn that fails
leaves nothing behind. It is **staged**, not durable, until a later recall returns it — do not tell
the user "saved" as though it were already consensus, and do not count it as evidence in the same
turn you stored it.
