Capture for issue #121 (`jack hooks` never lists plugin hooks). These rows are **Jack's own**
behaviour, established by running the shipped binary against scratch trees — no reference source was
read, and no reference entrypoint was launched.

The defect is a desync between two readings of ONE file: `plugin_hooks()` returned the INNER
`"hooks"` object of `hooks/hooks.json`, then `assets.rs` did a SECOND `get("hooks")` on it, which is
always `None`. Every plugin hook was therefore skipped by the listing while the very same hooks
registered and fired on the session bus — the listing denied what the session ran.

**Fix shape.** One shared loader — `plugin_hooks_object` in `jack-core` — now serves the FIRING path
(`session_hooks`) and the LISTING path (`plugin_payloads`, then `assets::hooks_rows`) alike, so the
two cannot desync again. The private `plugin_hooks` in `plugin_cmd` was deleted rather than kept as a
second definition.

| Date | Behavior | Established by (Jack implementation) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-11 | **Pre-fix shape, reproduced.** `jack hooks --json --plugin-dir <root>` for a root declaring 3 events gives `total: 0` and no items, while `jack --dump-hooks --json` on the SAME root lists all 3. Firing is unaffected (hook commands still execute on the session bus). | read of both call sites plus a run of each surface against one root | §2.8 | `crates/jack-cli/tests/plugins_121.rs` |
| 2026-12-11 | **After the fix the two surfaces agree.** The same root yields the same 3 events and the same count from `jack hooks --json` and `--dump-hooks --json`; a fix special-cased to one size is caught by repeating at 1 and 4 hooks. | `listing_a_plugin_root_reports_the_hooks_the_session_would_fire`, `counts_agree_at_two_different_plugin_sizes` | §2.8 | `crates/jack-cli/tests/plugins_121.rs` |
| 2026-12-11 | **The loader returns the inner object, once.** `plugin_hooks_object` hands back the event-keyed object with the wrapper already consumed, so no caller unwraps a second time; an absent file yields `None`. A root with no `hooks.json` lists an empty set and still exits `0`. | `the_shared_loader_returns_the_inner_event_object`, `a_root_without_hooks_lists_nothing_and_still_succeeds` | §2.8 | `crates/jack-cli/tests/plugins_121.rs` |
| 2026-12-11 | **`--plugin-dir` is a GLOBAL flag, not a `hooks` option.** `jack hooks --plugin-dir <root>` is `error: unknown option '--plugin-dir'` (exit non-zero, empty stdout); `jack --plugin-dir <root> hooks --json` lists the root. The subcommand reads the already-resolved roots. `--dump-hooks` by contrast takes the flag inline. Observed both ways on the built binary before the test was corrected. | ran the built binary both ways against one plugin root | §2.8 | `crates/jack-cli/tests/plugins_121.rs` |
| 2026-12-11 | **The two surfaces report DIFFERENT shapes for the same hooks, which is why a bare list-length compare is wrong.** `--dump-hooks --json` keys plugin hooks by event under `plugins.<plugin>` (an object: `{"plugins":{"probe":{"PreToolUse":[…]}}}`), while `jack hooks --json` emits flat rows in `items[]` carrying `name` (`"<event> [<matcher>] <command>"`) and `source` (`"plugin:<name>"`). Equality must therefore be compared on COUNT across the two shapes, and membership on `name`/`source`. | ran both surfaces on the same 1-hook root and compared the JSON | §2.8 | `crates/jack-cli/tests/plugins_121.rs` |
| 2026-12-11 | **Declared non-coverage.** Whether the listing's row ORDER matches firing order is not asserted; the test matches events for membership only. `hooks_rows` still flattens through its own `push_hook_events`, which is shared with the settings layers — only the plugin FILE READING was unified, not the row rendering. | Scope of this change; the shared part is the read, not the render | §4 | — |
