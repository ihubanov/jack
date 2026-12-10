---
name: fewer-permission-prompts
description: Scan session transcripts for repeated read-only permission prompts and propose a narrow allowlist, with the count behind each entry.
---

# Fewer permission prompts — earn the allowlist from transcripts

`/fewer-permission-prompts` reads back through local transcripts, finds the calls you keep
approving, and proposes the smallest allowlist that removes them. The rule: a prompt is worth
killing only if it **repeats** and is **read-only**.

## Find the repeats

Walk the transcripts and tally, per **tool plus argument shape**, how often the call was made and
how often it was approved. Report the count — a proposal with no number behind it is a guess, and
one approval is not a habit.

Normalise before counting: `git status`, `git status -s` and `git log -1` are the same shape
(`git status:*`-style family), or the tally fragments and nothing clears the threshold.

## Which entries to keep

An entry earns its place only when all of these hold:

- it **repeats** — one occurrence stays a prompt;
- it is **read-only** — nothing written, moved or deleted;
- its arguments are **narrow** — a scoped rule for the subcommand, not the whole tool.

`Bash(git status:*)` clears a real nuisance; `Bash` clears them all and gives up the ability to stop
a destructive call. Propose the narrow form and say what the broad form would additionally let
through.

## Which entries to leave alone

Anything whose safety depends on the arguments: a write, a delete, a force push, a deploy, a
network call that costs money. Those prompts are the guardrail working — do not propose them just
because they appear often.

## Scope of the change

Propose into the **project** settings `.jack/settings.json` when the team should share it,
**local** `<cwd>/.jack/settings.local.json` when it is your own habit. Show the proposed entries as
a diff and let the user cut any they disagree with; the count beside each entry is the argument.

## Verify

After applying, run one of the cleared calls and confirm it no longer prompts, and run one you kept
and confirm it still does. A permissions object that is accepted but not exercised reads exactly
like one that works, so the two-run check is the only proof.

Note: `permissions.deny` is fully exercised; `allow` and `ask` are accepted but not all of that
schema is, so check the effect rather than assuming the key did what it says.
