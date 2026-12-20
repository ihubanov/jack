# #542: default scratchpad directory was one shared `<config-home>/scratchpad`

## Observed

`crates/jack-cli/src/session_facts.rs` `scratchpad()` returned `config_home.join("scratchpad")`
when the `scratchpad` setting was `true` and `JACK_SCRATCHPAD_DIR` was unset — a path with no
session id in it. Because `config_home` is `~/.jack` for every session on the machine, all
concurrent sessions would resolve to the same `~/.jack/scratchpad`, so they would clobber each
other's files. The doc comment at the function, the module table row, and
`docs/prompt-assembly-plan.md` already described it as "the per-session scratchpad directory".

## Fix

When the setting is on and `JACK_SCRATCHPAD_DIR` is unset, the directory is now derived per
session: `<config-home>/scratchpad/<session-id>`, reusing the same id `self_transcript` resolved
(the caller's plan id, else the store's newest transcript). A session with no resolvable id gets
the `default` component rather than the bare shared directory, so an enabled scratchpad is never
shared. `JACK_SCRATCHPAD_DIR` still wins when set; empty string when the setting is off.

The leaf is also created there and then with `jack_config::create_private_dir_all` (`mkdtemp`-style
`DirBuilder` + `mode(0o700)`), rather than left to the model's own tools, which would mkdir it at
the ambient umask (~0755) — security MEDIUM on #645. A non-plain session id (`../x`, `/etc/x`, empty)
is not joined: it falls back to `default`, so the path cannot leave the config home.

## Verified

CI on the PR (`crates/jack-cli/src/session_facts.rs` unit tests):
`an_enabled_scratchpad_is_per_session_not_the_one_shared_directory` — two sessions with different
session ids get different scratchpad paths, each carrying its own id and neither the bare shared
dir, and the leaf really exists at mode 0700. RED before the fix (both resolved to
`<config-home>/scratchpad`), GREEN after.
