Capture for issue #282 (plugin payload kinds beyond `agents/`): the **observed** side only. Every row
is an **execution** of the pinned reference entrypoint (`node dist/cli.mjs --plugin-dir <root> --debug
-p "…"`) through the fleet probe interlock against a scratch `CLAUDE_CONFIG_DIR`
(`CLAUDE_LOCAL_NO_AUTO_UPDATE=1`); one payload kind per launch; no reference source was read. The
running bundle reports no build stamp, so `reference.lock`'s pin (g77c04285) is named as the nominal
vintage with that caveat.

**No implementation claim.** These rows state what the reference does. The Jack slice for these
payload kinds is the tools lane's (#282 item 2); the #158 fragment's "other payload kinds are not
loaded" row describes Jack's current state, not the reference's.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-23 | **Baseline control.** With no `--plugin-dir`, the four plugin counters are all `0`: `Total plugin skills loaded: 0`, `Total plugin commands loaded: 0`, `Registered 0 hooks from 0 plugins`, `Total plugin output styles loaded: 0`. | ran `--debug -p "…"` against an empty scratch config home | §2.7 | `plugins/plugin-payload-kinds.txt` (E9) |
| 2026-10-23 | **`skills/` loads from the root.** `<root>/skills/<name>/SKILL.md` increments `Total plugin skills loaded` 0→1 and `getSkills returning` plugin skills 0→1; the loaded skill renders a namespaced display name `<plugin>:<skill>` with user-facing name `<skill>`. | root with `skills/probe-skill/SKILL.md`, `--plugin-dir <root> --debug -p "…"` | §2.7 | `plugins/plugin-payload-kinds.txt` (E10) |
| 2026-10-23 | **`commands/` loads from the root.** `<root>/commands/*.md` increments `Total plugin commands loaded` 0→1 (the skills counter stays `0`), and the command renders `<plugin>:<command>` display / bare user-facing name. | root with `commands/probe-cmd.md`, same launch shape | §2.7 | `plugins/plugin-payload-kinds.txt` (E11) |
| 2026-10-23 | **`output-styles/` loads from the root.** `<root>/output-styles/*.md` increments `Total plugin output styles loaded` 0→1. Selection and the surface it changes are not probed. | root with `output-styles/probe-style.md`, same launch shape | §2.7 | `plugins/plugin-payload-kinds.txt` (E13) |
| 2026-10-23 | **`hooks/hooks.json` registers AND fires.** A root declaring two event entries (`SessionStart`, `UserPromptSubmit`) gives `Registered 2 hooks from 1 plugins`; both commands executed in the same `-p` launch, and plain-text hook output was accepted (`Hook output does not start with {, treating as plain text`, once per firing). Whether the counter counts entries or distinct event names is not discriminated. | root with `hooks/hooks.json`, same launch shape; hook commands appended to a file outside the config home | §2.8 | `plugins/plugin-payload-kinds.txt` (E12) |
| 2026-10-23 | **Declared non-coverage (not established).** (a) Which spelling invokes a plugin skill/command (`/name` vs `/<plugin>:<name>`), and collisions of a plugin skill/command/hook name against a built-in or another root — the §2.6 namespace result is agent-roster-only. (b) Payload directory shape beyond one flat dir per kind (subdirectories, multiple skills, manifest-declared paths). (c) Hook schema beyond `type: "command"`, blocking/exit-code semantics, JSON output. (d) Output-style selection and its rendered effect. | Probe scope in the #282 capture; no launch covered these | §4 | — |

**Jack side (#282 item 2, tools lane).** These rows record the implementation of the observed
contract above — they are not observations of the reference.

| Date | Behavior | Established by (Jack implementation) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-23 | **All four payload kinds load from each `--plugin-dir` root, independently.** `<root>/skills/<name>/SKILL.md`, `<root>/commands/*.md`, `<root>/output-styles/*.md` and `<root>/hooks/hooks.json` are discovered in argument order; a root without a given directory contributes nothing. Names render `<plugin>:<name>`. Plugin skills feed the `## Skills` system-prompt section (the #187 consumer), plugin hooks are merged onto the session hook seam after the settings layers (they register and fire as ordinary command hooks), and commands/output-styles are accounted only. `--dump-skills`/`--dump-hooks` gained a `plugin` group; `--dump-commands`/`--dump-output-styles` are new hidden accounting surfaces. | `crates/jack-cli/tests/cli.rs` (`plugin_payload_skills_load_from_the_root_e10`, `plugin_payload_skills_reach_the_system_prompt`, `plugin_payload_commands_load_from_the_root_e11`, `plugin_payload_output_styles_load_from_the_root_e13`, `plugin_payload_hooks_register_from_the_root_e12`), `crates/jack-core/src/hooks.rs` (`plugin_hooks_register_on_the_session_bus`) | §2.7–§2.8 | — |
| 2026-10-23 | **Declared non-coverage (Jack side).** Plugin COMMAND dispatch and output-style SELECTION are not implemented: which spelling invokes a plugin command, and whether a loaded style can be selected, are not observed (§4), so the implementation loads and accounts those kinds without inventing a dispatch or selection rule. Plugin-vs-layer hook merge ORDER against a built-in hook is likewise unobserved; Jack combines them after the layers, the same rule it uses across settings layers. | Scope decision in the #282 implementation MR | §4 | — |
