---
name: plugin-testing
description: Prove a plugin works before shipping — the validate gate as the floor, a fixture root, the deny/allow assertion that catches a hook which never denies, and the green exit code.
---

# Testing a plugin — make "it works" something a shell can test

`jack plugin validate <dir>` is the floor, not the ceiling. It exits non-zero listing every finding,
so it is usable in CI as-is:

```sh
jack plugin validate ./my-plugin || exit 1
```

## What validate already covers

Do not re-test these by hand — validate does them and reports `check: detail`:

- `manifest` — the manifest exists, parses, and names the plugin;
- `hooks` — every hook command names a real, executable file in the root and answers a sample event
  inside its own declared `timeout` (10s when it declares none) with `0` or `2`;
- `secrets` — no credential pasted into the plugin's own files;
- `mcp` — every server command resolves, and a server-bearing plugin declares its `scope`;
- `frontmatter` — every `SKILL.md` and `agents/*.md` opens with `name`/`description`;
- `components` — the root carries at least one thing a session loads.

## What validate does NOT catch, and you must

**A hook that always exits `0`.** Validate accepts `0` and `2`, so a script that never denies passes
green. Assert the decision itself:

1. Build a **fixture root** in a temp dir — a copy of the payload with one hook script that wraps
   the real guard.
2. Have the wrapper write a marker file **after** the guard's decision, so the marker proves the
   call reached the tool runner rather than merely that the process exited.
3. Drive one permit case and one deny case. On deny, assert the marker is **absent** (a denied call
   never reaches the runner) *and* that the reason text carries the guard's own prefix, so a
   differently-worded failure cannot pass.
4. In a plugin root, resolve paths from `$JACK_PLUGIN_ROOT` inside the fixture, never from the test
   process's CWD.

The existing pattern is `run_shipped_guard_turn` with an `expect` of `deny` / `allow` in
`crates/jack-core/src/hooks.rs` — follow it rather than inventing a second shape.

## Checklist

- [ ] `jack plugin validate` is green and its exit code is the gate.
- [ ] Each hook has a permit *and* a deny assertion.
- [ ] The payload paths use `$JACK_PLUGIN_ROOT`.
- [ ] A subagent-only hook reads `agent_id`/`agent_type` and a lead's call (with neither key) is
      tested to behave as designed.
- [ ] The fixture is a temp dir, and nothing writes into the plugin's real root.
