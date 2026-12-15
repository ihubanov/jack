# Provenance — plugins / takeover installs into the project scope (#329)

Observation-backed provenance for the three fixes #329 asks for. The fault is an **observation from
a live operator session and its fleet lanes**, not from a reference execution: a takeover adopted a
third-party plugin user-wide, without its dependencies, and its `PostToolUse` hook then failed on
every tool call in every session on the machine — 11,730 failures at a 0.77 s median, about 179 min
of pure failure across the lanes, unnoticed for a day because the failure line names no plugin.
**No reference execution was performed for any row below.**

What the observation fixed, in the operator's own framing: takeover must be project-scoped (§1), a
project-scope install must actually load in that project's sessions and only there (§2, from the
issue comment), and a plugin with unmet runtime dependencies must not be enabled silently (§1).

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-14 | **A takeover installs into the PROJECT's `.jack/`, not the user scope.** The adopted plugins belong to the migrated project, so a default user-wide pin enlisted the operator's sessions and all four lanes. `--takeover plugins --user` is the deliberate opt-out, and the run names the scope and the store path it chose. | the incident: one project's adoption reached every session on the machine; the store resolution in `crates/jack-cli/src/takeover/mod.rs` (`plugin_scope_store`) | `docs/spec/plugins/plugin-format-interop.md` §7 | `plugins_go_into_the_project_scope_unless_user_is_asked_for` |
| 2026-12-14 | **A takeover ENABLES what it adopts.** Install is inert, so a takeover that only pinned left the plugins loading nothing — the same bug by another route. The enable runs after the copy and appends its outcome; a refused enable does not fail the row, because the bytes did land. | the issue comment: a project-scope install lands `"enabled": false` and loads nothing on its own, so the right fix had no working path; `install_one` in `crates/jack-cli/src/takeover/plugins.rs` | `docs/spec/plugins/plugin-format-interop.md` §7 | `plugins_go_into_the_project_scope_unless_user_is_asked_for` |
| 2026-12-14 | **An enabled project-scope pin is a session root in that project, ahead of the user cache.** `installed_roots` over `<cwd>/.jack` is read by the same load path that reads the user one, at the project tier, so the install loads here and nowhere else and shadows a user-wide plugin of the same name under `dedupe_by_name`. | the comment's measured gap: `<cwd>/.jack/plugins/installed.json` was written but nothing loaded it, and only `--plugin-dir` worked; the root assembly in `crates/jack-cli/src/main.rs` | `docs/spec/plugins/plugin-format-interop.md` §7 | `install_at_project_scope_pins_there_and_the_pin_loads` |
| 2026-12-14 | **A lockfile with no installed dependencies is refused at enable and flagged at install.** The pin stays installed and disabled, and the message names the lockfile and `node_modules`. This is the exact incident: the payload carried a lockfile and no module graph, so its hook could not resolve an import on any call. | the incident's payload shape (lockfile present, no `node_modules`); `unmet_dependencies` in `crates/jack-cli/src/plugin_install.rs` and its warning in `plugin_report::report` | `docs/spec/plugins/plugin-format-interop.md` §7 | `a_plugin_with_a_lockfile_and_no_dependencies_is_not_enabled_silently`, `a_plugin_with_its_dependencies_installed_enables`, `an_empty_node_modules_is_still_unmet`, `a_plugin_without_a_lockfile_enables` |

**Why the check is `node_modules` present and non-empty.** The failure being fixed is "the module
graph could not be resolved", not "a file is missing", so the honest test is whether the modules are
there. An empty directory is the unmet case as well: it is what a lockfile-only install leaves, and
it resolves nothing.

**Why the refusal is at `enable` and not only at `install`.** The install already succeeded and its
bytes are correct; what is missing is a runtime dependency the operator must supply in the cached
copy. The loud moment therefore has to be the consent step — enabling anyway would reproduce the
incident silently, which is the whole bug. The install-time report warning is the earlier of the two
moments, so the operator learns before they ask.
