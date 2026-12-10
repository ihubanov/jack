---
name: keybindings
description: View and rebind TUI keys — the three contexts, the null unbind, the layer to put an override in, and how to prove it took.
---

# Keybindings — change a key without breaking a neighbour

`/keybindings [action]` reads or overrides TUI keys. Bindings live in an object keyed by
**context**, then by **action**:

```json
{
  "keybindings": {
    "composer": { "cycle-mode": "ctrl+g" },
    "dialog":   { "confirm": "ctrl+y", "explain": null },
    "pointer":  { "scroll-up": "press" }
  }
}
```

The three contexts are **not** interchangeable, even when an action name repeats: `Esc` cancels a
dialog *and* interrupts a turn, and `press` is a pointer kind as well as an action. An override in
the wrong context looks accepted and never fires. Set the context that owns the occurrence you mean.

## The layer

Overrides follow the settings precedence (`local` → `project` → `user`, first layer naming an action
decides). A key you want for yourself goes in **local** `<cwd>/.jack/settings.local.json`. A rebind
the whole project should share goes in **project** `.jack/settings.json`.

## Rules that decide whether it works

- One key per action; a binding is a key name such as `ctrl+g`.
- **`null` removes every key from that action** — an action can end up unreachable, which is
  intended for a key you keep hitting by accident.
- An unknown context, action or key is reported on stderr and **skipped**; the session still starts
  on the pinned default. So a mis-spelled action is a warning, not a failure — read stderr, do not
  assume silence means success.

## Look before you bind

Dump the current `keybindings` value first and check the key is not already taken by a neighbouring
action — a stolen `Esc` or `Enter` is far more annoying than the action you gained. Prefer a
modifier that is not already load-bearing.

## Verify

Re-dump the key to see your value, then actually press it in a session and confirm the intended
action fires and its neighbour did not disappear. `--dump-config` is the strict diagnostic path and
prints the resolved value.
