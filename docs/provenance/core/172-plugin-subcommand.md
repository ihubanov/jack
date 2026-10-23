# Provenance — core — #172: the `plugin` surface

Observation-backed provenance for the S10 surface (Surface parity S10, #155) and the level-2 /
level-3 captures `core/cli-subcommands-help.txt` and `core/cli-subsubcommands-help.txt`. The
observed side below is re-stated from those committed captures and
`docs/spec/core/observation-sweep-noninteractive.md` — no reference source was read. Jack's column
is the implementation in this MR.

**Scope decision (routed, not observed).** The issue text says "blocked until Plugins discovery
lands". Plugins discovery is unstaffed, and this issue is the surface ENTRY POINT, not the
discovery. The router's ruling is therefore: land the entry point now, the way #169/#170 did —
**presence + honest refusal, never silent accept-and-ignore, never a discovery claim.** This is a
scope decision recorded here so no reader mistakes it for an observation of the reference.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-14 | The top-level surface advertises `plugin` with the alias `plugins`, described as managing plugins. | pinned entrypoint; non-interactive sweep | `docs/spec/core/cli-surface.md` §4 | `core/cli-help.txt` (`plugin\|plugins`) |
| 2026-10-14 | `plugin` declares 8 subcommands — `disable`, `enable`, `install` (alias `i`), `list`, `marketplace`, `uninstall` (alias `remove`), `update`, `validate`; `install` takes a required plugin, `list` optional `--available`, `uninstall` optional `--keep-data`. | executed `plugin --help` (exit 0) | §2.3 | `core/cli-subcommands-help.txt` |
| 2026-10-14 | `plugin marketplace` is a two-level group declaring 4 children — `add <source>`, `list`, `remove` (alias `rm`) `<name>`, `update [name]`. | executed `plugin marketplace --help` (exit 0) | §2.3 | `core/cli-subsubcommands-help.txt` |
| 2026-10-14 | The top-level `--plugin-dir <path>` flag loads plugins from a directory for one session, repeatable (`--plugin-dir A --plugin-dir B`), default `[]`. | pinned entrypoint; non-interactive sweep | §3 | `core/cli-help.txt` |
| 2026-10-22 | **jack-cli ships the S10 surface (#172) as presence + refusal.** `TopSubcommand::Plugin` is VISIBLE (`visible_alias = "plugins"`), carries `Option<PluginCommand>`, and `plugin_cmd::run` prints a sentence naming the operation and what Jack does instead, exit 1, empty stdout. `plugin marketplace` likewise. `--plugin-dir` is visible in `--help` and REFUSES when supplied. The `command\|plugin`, `flag\|--plugin-dir`, 8 `subcommand\|plugin/*` and 12 `subsubcommand\|plugin/*` declarations are **removed** from `conformance/surface-gaps.txt` — a declaration that outlives its landing is a STALE DECLARATION the gate REDs. | Realization of the sweep above; graded by `crates/jack-cli/tests/cli.rs` (`the_plugin_surface_refuses_by_name`, `plugin_is_a_real_subcommand_in_help`) and unit tests in `crates/jack-cli/src/plugin_cmd.rs` | `docs/spec/core/cli-surface.md` §3, §4 | `conformance/fixtures/core/cli-subcommands-help.txt`, `cli-subsubcommands-help.txt` (static `--help` captures, no runtime case needed) |
| 2026-10-22 | **Disposition vocabulary extended: `surface-only-pending`.** The two rows this MR touches (`--plugin-dir` in §3, `plugin`/`plugins` in §4) are labelled `surface-only-pending` — the surface is present in the parser and its `--help` renders, the runtime behaviour behind it is not established, and the Grounding cell says it REFUSES BY NAME. The token is the umbrella for that class: a row that parses a request and then ignores it (`mcp`'s `remove`/`add-json`/`serve` return `ExitCode::SUCCESS`, `mcp_cmd.rs:115-118`) makes the same claim about the *declaration* and differs only in its response form. It is NOT `dropped-with-ruling`: on this page that token means an operator ruling (`auth`, 2026-10-14) or `#155` bucket D (`install`/`update`/`doctor`/`setup-token`), and no such ruling exists for plugins. `gap` is unavailable too — a `Subcommand` variant now exists, which is the page's own definition of `gap` being falsified. Both disposition paragraphs in `cli-surface.md` define the token. (An earlier revision of this branch minted a second, refuse-only token; it is retired — one semantic class gets one token, and the accept-and-ignore form is measurably not a refusal.) | Milestone 10 Plugins is `active` and #158/#159/#160/#161 are `opened` (project API, read 2026-10-22); `crates/jack-cli/tests/cli_disposition.rs` `DISPOSITIONS` extended from three tokens to four so the golden validator accepts the cells | `docs/spec/core/cli-surface.md` §3, §4 | — |
| 2026-10-22 | **Declared non-coverage (not verified).** (a) **No plugin discovery, installation, enablement, or marketplace** — every leaf refuses; the reference's runtime for these leaves is not in the sweep and Jack claims nothing about it. (b) The per-leaf OPTIONS of the reference (`--all`, `--available`, `--keep-data`, `--json`, `-t`, …) are NOT reproduced: each leaf refuses before evaluating an option, so a refusal never depends on one. (c) The `plugin` / `plugin marketplace` descriptions are Jack's OWN words: the captured sentences describe a third party's plugin registry, and emitting those in Jack's `--help` would RED the Architect-owned `ops/vendor-voice-gate.sh` (direction A) — the same rename #169/#170 applied. (d) The runtime fixture cases stay `pending` in `core/cli-subsubcommands-help.meta.json` until jack-spec activates them. | Design/scope decision in this MR; the captures establish the observed side only | — | — |
| 2026-10-23 | **`--plugin-dir` clause amended (#158).** The flag is no longer refused on every path. The `agents` arm returns at `main.rs:941`, before the refusal block at `main.rs:953-956`, so between 2026-10-22 and this change `--plugin-dir <root> agents` was **accepted-and-ignored** — a worse state than the refusal the 2026-10-22 row claimed, corrected here rather than silently. The `agents` path now consumes the roots and renders a `Plugin agents:` roster (`docs/provenance/plugins/158-plugin-dir-load-path.md`); outside an `agents` invocation the refusal is unchanged. The `plugin`/`plugins` subcommand leaves are untouched and stay `surface-only-pending`. | Supersedes the flag clause of the 2026-10-22 row; graded by `crates/jack-cli/tests/cli.rs` | §3, §4 | `plugins/plugin-dir-load-path.txt` (E2–E4) |

## Why `--plugin-dir` refuses instead of being accepted-and-ignored

The ten bucket-A flags (#155) parse and do nothing, which is honest for a local-gateway build whose
behaviour is genuinely unaffected. `--plugin-dir` is different: honouring it changes which plugin
payloads the session loads, so accepting it silently on a path that does not load them would tell
the caller their directory was used when it was not. The flag therefore refuses by name wherever it
is not consumed.

The refusal is **scoped, not total** (#158, #282). Three classes consume the roots: an `agents`
invocation (a session-only roster input), a **session with no subcommand** (a `-p` turn or the TUI,
where the root's skills/commands/output-styles/hooks are session-scoped inputs, #282), and the five
dump surfaces. Every **acting subcommand leaf** still refuses — the guard is
`if !cli.plugin_dir.is_empty() && cli.command.is_some()` (`main.rs:930` @ `092d8671`), so the
session class is exactly what passes through, and `agents` returns above it. Accepting it silently
on a refusing path would still be the lie described above.
