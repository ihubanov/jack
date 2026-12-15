# Provenance — hooks / the manifest directory is a caller parameter (#329)

The **observation** here is the supervisor's, on my own first attempt: the branch added an
`ops/publish-voice-allow.txt` row for `const PLUGIN_MANIFEST_DIR: &str = ".claude-plugin";` in
`jack-core`. The literal already lives in `crates/jack-cli/src/plugin_ident.rs` as `MANIFEST_DIR`,
which is the one definition of it and already carries the one pin it is allowed. So the second
spelling was a second pin for the same concept — and the allowlist should not grow for a name that
is already defined elsewhere. No reference execution was performed for this row; the correction is a
reading of the two files and the gate script.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-15 | **The manifest directory name is a caller parameter of the hook load path, not a literal in `jack-core`.** `session_hooks`, `open_session_seam` and `merge_plugin_hooks` take it as `manifest_dir: &str` and hand it to `plugin_name_of`. The CLI passes `plugin_ident::MANIFEST_DIR`. No vendor literal remains in `crates/jack-core/`, so the branch adds no allowlist row. | the supervisor's correction, and `grep -rn 'claude-plugin' crates/jack-core/` returning nothing after the change; the pin already standing for `plugin_ident.rs` (allowlist line 82) | `docs/spec/plugins/plugin-format-interop.md` §7 | `a_merged_plugin_hook_carries_the_plugin_name`, `an_unreadable_manifest_falls_back_to_the_directory_name` |

**Why not just import the constant.** `jack-core` is the DEPENDENCY of `jack-cli`, so the arrow runs
the wrong way for `jack_core` to name `jack_cli::plugin_ident::MANIFEST_DIR`. Passing the value down
is what lets the one definition stay the one definition.

**Why the tests in `jack-core` pass a neutral name (`"manifest"`) rather than the real one.** This
crate cannot import the CLI constant and the real name carries the vendor word, so spelling it in a
test would be a third occurrence for the gate to excuse. A neutral name is also the sharper fixture:
if the name were still hardcoded anywhere in this crate, every fixture here would plant its manifest
in the wrong place and the two naming tests would fall back to the directory name instead. The REAL
name is exercised where the constant is in scope — the `jack-cli` seam test.

**The trap this leaves, stated plainly.** A caller that passes the wrong directory is silently
tolerated: `plugin_name_of` falls back to the directory name, so a plugin hook is still named,
just by its path. The fallback is not a crash, and the existing fallback test is what keeps it
honest.
