---
name: update-config
description: Change Jack settings, hooks or permission rules safely — pick the right scope, show the diff, and confirm before writing.
---

# Update Config — change settings without guessing at the schema

`/update-config <what>` edits Jack's layered settings or hook wiring. Settings are JSON, they are
layered, and a wrong key is silently ignored — so the two mistakes to avoid are *writing the wrong
scope* and *writing a key that does nothing*.

## Pick the scope deliberately

Settings resolve highest-first: `--settings` (this call only), **local**
`<cwd>/.jack/settings.local.json`, **project** `<cwd>/.jack/settings.json`, then **user**
`<config-home>/settings.json`.

- **local** — personal, this checkout only, not committed. The default for anything you are
  experimenting with.
- **project** — the team needs it too, and it is meant to be committed.
- **user** — true in every repository.

Name the scope out loud before you write. "Put it in settings" is not a decision.

## Read the resolved value first

Dump the key before you change it, so you see what is actually in force — the top layer wins, and a
value you can see in a lower file may be shadowed already. Then make the smallest edit that gets the
wanted value.

## Show the diff, then confirm

Print the exact before/after of the keys you touched and stop for confirmation when the change is
outward-facing or hard to undo: any permission widening, a hook that now runs on every tool, a
deny that can lock a tool out. A settings file with one over-broad `deny` is how a session ends up
unable to run the command it needs.

## Keys that bite

- **`permissions`** — an object with `deny` (exercised) and `allow`/`ask` (the schema is not fully
  exercised; check the effect, do not assume). A **bare tool name** denies the whole tool; a
  **scoped** rule like `Bash(echo:*)` refuses only matching calls. A scoped `allow` is narrower and
  safer than a bare one.
- **`keybindings`** — see `/keybindings`; the three contexts are not interchangeable.
- **`hooks`** — an event map. A hook runs on every occurrence, so a slow one taxes every turn; test
  it standalone before wiring it in.

## Verify it took

Re-dump the key and confirm the value is what you intended, then exercise the behaviour once — a
settings edit that parses but does not change the outcome is the common silent failure.
