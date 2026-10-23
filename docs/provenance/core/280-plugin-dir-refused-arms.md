# Provenance — core — #280: `--plugin-dir` is refused on every non-`agents` arm

Correction of a runtime claim the #172 fragment made in prose, found by measurement on the shipped
artifact of !631 (`05460013`). The measured side below is Jack's own binary; no reference source
was read.

**What was claimed.** `docs/provenance/core/172-plugin-subcommand.md` closes with "Everywhere else
it still refuses". `plugin_cmd.rs::plugin_dir_refused` also carried the comment that the guard was
"Checked before the turn so it can never be silently ignored".

**What was measured.** Both statements were true only of the turn path and the #155 bucket-D
commands. The guard sat at `main.rs:955`, below three arms that each `return` first:

| Arm | Pre-#280 behaviour (measured, artifact `05460013`) |
|---|---|
| `agents` | Consumed the roots (intended, #158) — 6 → 7 active agents. |
| `plugin` / `plugins` | Printed the ARM's own sentence ("Jack has no plugin system"), not the plugin-dir sentence — the flag was discarded. |
| `mcp list` | Ran normally, health line emitted; the flag was discarded with no diagnostic. |
| `sage wipe` / `sage stop` | Reached the destructive confirmation / the node control; the flag was discarded. |
| plain prompt, `install`, `update`, `doctor`, `setup-token` | Refused with the plugin-dir sentence and exit 1 (correct). |
| `--version`, `--help` | Short-circuit in clap before the guard; no flag is read. Not an arm. |

The cause is dispatch order, not a missing check: `sage` (`main.rs:878`), `agents` (`:915`), `mcp`
(`:945`) and `plugin` (`:950`) all precede the guard. The comment's "Checked before the turn" named
a narrower guarantee than the sentence around it implied.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-23 | **The guard is hoisted above every acting arm (#280).** Required dispatch order is `agents` → guard (`!cli.plugin_dir.is_empty()`) → `sage` → `mcp` → `plugin` → bucket-D, so a supplied `--plugin-dir` refuses with one sentence and exit 1 on every non-`agents` path. The first pass (`main.rs` @ `37af76fe`) hoisted the guard above `mcp`/`plugin` but left the `sage` arm above it, and `--plugin-dir R sage wipe` still printed the destructive confirmation; the #280 test reds on exactly that case in three independent CI jobs (`p5939` `test` 77712, `msrv-floor` 77713, `feature-live-transport` 77715, byte-identical assertion), so the next commit relocates the `sage` block below the guard rather than changing the test. `agents` remains the ONE consumer. Graded per path in `crates/jack-cli/tests/cli.rs`: `plugin_dir_is_refused_on_every_non_agents_arm_280` (`plugin`, `plugins`, `sage wipe`, `install` — asserting the exact sentence and that the arm's own text is ABSENT, so an exit-code-only pass cannot hide a regression) and `plugin_dir_is_refused_on_the_mcp_arm_280` (`live-transport` only, since the arm is `#[cfg]`-gated). | Measured on the !631 artifact (`05460013`): exit codes and stderr captured per path, with a no-flag control per subcommand; cause read at `main.rs` dispatch order | `docs/spec/core/cli-surface.md` §3, §4 | `plugins/plugin-dir-load-path.txt` (E2–E4, `agents` side unchanged) |
| 2026-10-23 | **Doc correction (same lane).** The `plugin_agents` doc comment said a plugin root holds "the manifest `plugin.json` and `agents/` beside it", which puts the manifest at the root. The measured layout is `<root>/.claude-plugin/plugin.json` with `agents/` beside it **in the root**; the sentence now names the manifest directory as a CHILD (`PLUGIN_MANIFEST_DIR`). The prose does not spell the on-disk vendor directory name — the publish voice allowlist excuses exactly one occurrence, the const at `plugin_cmd.rs:210`, and a second spelling in prose would RED `publish-surface`/`vendor-voice-gate`. | Read against the implementation and spec §2.1; `ops/publish-voice-allow.txt:65` keys the const line only | §2.1 | — |

## Declared non-coverage

`--version` and `--help` are not covered: clap renders them before the dispatch block, so a
`--plugin-dir` supplied beside them is never read. Asserting the plugin-dir sentence there would be
asserting behaviour that does not exist. The `mcp` case is only reachable in a `live-transport`
build; in the default build the subcommand is absent and the plain-argument path refuses as above.
