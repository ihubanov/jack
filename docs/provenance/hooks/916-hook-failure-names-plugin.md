# #916 (a) — a hook failure names the plugin that owns it

| Date | Change | Evidence | Spec | Files |
|---|---|---|---|---|
| 2026-12-15 | **A failing hook's reason now leads with `plugin '<name>':` and the short command**, so a broken plugin is locatable from the log alone. `Hook` gains a `plugin: Option<String>` filled by `merge_plugin_hooks` — the one place a plugin root is known — resolved once per root from the manifest's `name`, falling back to the directory name, fail-open to `None`. A layer hook (user/project/local `settings.json`) keeps the bare text: its provenance is the file the operator wrote. The command is shortened by `short()`, which skips the `export <var>=…;` prefix the merge itself adds and bounds the tail at 120 chars | Issue #916, where the operator reported one broken plugin's hook firing on every tool call for 22 h — 11,730 firings — while the log line said only `hook PostToolUse failed: hook exited with 1` and named nothing. `a_failing_hook_is_logged_to_the_debug_sink` pins the new shape, `a_failing_plugin_hook_names_its_plugin` proves the attribution end to end from a fixture root's `hooks/hooks.json` | — | `crates/jack-hooks/src/lib.rs`; `crates/jack-core/src/hooks.rs` |

## The observation

The measured shape of the failure is what made this worth fixing, and it is recorded because the
naive read is "a debug line is a debug line":

- The line carried the EVENT (`PostToolUse`) and an exit code (`1`). Both are constant across every
  plugin on the machine, so neither narrows anything.
- The command was absent from the reason entirely. `run_one_with_timeout` had it in scope and used
  it only in the *unrunnable* branches (126/127, spawn failure), never in the plain `Failed` one —
  so the common case (the hook ran and returned non-zero) was exactly the one with no identifier.
- 11,730 identical lines were therefore indistinguishable from one another, and the cost was
  observable in wall-clock while the cause was not.

## Why the plugin comes from the merge, not the reason's caller

`merge_plugin_hooks` is the only frame where the root is still a root: by the time a hook is
executed the path exists only as an expanded `export CLAUDE_PLUGIN_ROOT=/abs/path;` prefix inside
the command text. Deriving it in the failure path would mean re-parsing that prefix in every
unrunnable branch; resolving it once at merge time is the same fact, held once.

## What is deliberately not in this change

Stacking. A hook that fails on every call still writes one line per call — the 11,730-line volume
is untouched, and only the identification within each line is new. Collapsing a repeating failure
into one counted entry is a separate shape with its own trap (when does the count get flushed?) and
was left alone rather than half-built here. Nor is there any throttle or circuit breaker: a hook
that fires 11,730 times is still asked 11,730 times.
