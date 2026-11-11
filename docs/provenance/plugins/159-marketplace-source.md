Capture for issue #159 (the plugin marketplace **source**): spec-first, and **Jack's own design**.

Every row is one of exactly two kinds, and the distinction is load-bearing on this issue:

- **OBSERVED** — an execution of the shipped Jack binary (`jack 0.2.0`,
  `/home/sniffski/.local/opt/jack-trial-3f63/bin/jack`), stdin closed, `timeout 20`. This is the
  refusal surface, and it is all that exists to observe.
- **DESIGN** — a contract Jack defines. **No implementation exists**, so there is nothing to
  observe; these rows record a decision and its reasoning, not a measurement.

**No reference capture, and that is deliberate.** #159's hard constraint is *"Jack defines its own —
do NOT copy the reference's marketplace."* The reference CLI does ship a marketplace and this fleet's
own manifest is on disk at
`.claude-local/plugins/jack-marketplace/.claude-plugin/marketplace.json`, but that is **environment,
not source of truth**: not one byte of its schema is transcribed into the spec page or fixture, and
no reference execution was performed for this page. Provenance for a design that must not copy
cannot cite the thing it must not copy.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-11 | **OBSERVED — every `plugin marketplace` leaf refuses, exit 1, naming the replacement.** Five leaves: bare, `add <loc>`, `list`, `remove <id>`, `update <id>`. Shared tail is the constant `WHAT_JACK_DOES` ("Jack runs the tools and commands it ships"); the three argument-taking leaves echo `(requested: <arg>)` unchanged, so nothing parses the location before refusing. | five one-shot executions of `jack 0.2.0` with `</dev/null` under `timeout 20` (E1–E5) | §1 | `plugins/marketplace-source.txt` (E1–E5) |
| 2026-11-11 | **OBSERVED — the leaves need no session, so workspace trust is not a precondition.** The same invocation from `/tmp` (untrusted) produced output **byte-identical** to the trusted-directory run (`diff` empty; `md5 cc05c2a37084bbbbd8229349812c9822` both), exit 1. Recorded because an expectation captured only from a trusted dir would leave open whether a trust refusal was being mistaken for the marketplace refusal. | the same command run from two directories + `diff`/`md5sum` (E0) | §1 | `plugins/marketplace-source.txt` (E0) |
| 2026-11-11 | **DESIGN — a source is recorded in `<config-home>/plugins/marketplaces.json`; installs in `installed.json`.** Jack has exactly one config home (`resolve_config_home()`, `crates/jack-config/src/lib.rs:92-97`, #153). The names differ deliberately from the forward pin in `ops/plugin-confinement-gate.sh:18-22` (`known_marketplaces.json`/`installed_plugins.json`); that comment itself calls the pin a *destination* #160 must honour and says changing it deliberately is exactly how it is revised — on-disk names are part of the copied surface #159 forbids. | tree read of `resolve_config_home` and the confinement gate's forward-pin comment; **no implementation, so no observation** | §2.1 | — (design; unmeasurable) |
| 2026-11-11 | **DESIGN — two source kinds only (`dir`, `https`); `http`/`file`/`git`/`ssh` refused by name before I/O.** A catalog is parsed strictly as data and nothing fetched is executed at fetch time. | design decision; **no fetcher exists** — `plugin marketplace add` refuses before reading its argument (E2) | §2.2 | `plugins/marketplace-source.txt` (UNMEASURED block) |
| 2026-11-11 | **DESIGN — the catalog is one JSON document with `schema`, `name`, `plugins[]` carrying `name`/`version`/`source` and optional `digest`.** `version` is required because #160's lockfile pins resolved versions; a duplicate `plugins[].name` **refuses the catalog**, deliberately unlike dispatch's "list both" rule, because an install must resolve to exactly one target. | design decision; **no catalog has ever been parsed by Jack** | §2.3 | `plugins/marketplace-source.txt` (UNMEASURED block) |
| 2026-11-11 | **DESIGN — selection is `install <name>[@<source-id>]`; zero or ≥2 matches refuse, naming the qualified form.** Never a silent pick, never last-wins. | design decision; `plugin install` refuses today | §2.4 | `plugins/marketplace-source.txt` (UNMEASURED block) |
| 2026-11-11 | **DESIGN — composition: an installed entry resolves to a plugin ROOT and goes through the SAME loader and the SAME `<plugin>:<command>` namespace.** `--plugin-dir`'s session-scoped, record-free contract (`plugin-load-path.md` §2.4, §3 step 5) is **not** weakened; loading is read-only w.r.t. both records, so mutations happen only in the install/remove/update verbs. | design decision reconciled against `plugin-load-path.md` and `plugin-command-dispatch.md` (tree reads) | §3 | — (design; unmeasurable) |
| 2026-11-11 | **DESIGN — every write stays inside the config home; a fetched catalog is not enabled by installing it.** Confinement is #161's acceptance line and the same rule `ops/plugin-confinement-gate.sh` asserts as a positive tripwire. Installing does not enable a plugin's `hooks/`, and `digest` is integrity, not authenticity — there is no signing in this version. | design decision + tree read of `ops/plugin-confinement-gate.sh` (its colourless-today status: nothing writes yet) | §4 | — (design; unmeasurable) |
| 2026-11-11 | **DECLARED NON-COVERAGE.** No fetcher, catalog parser, store, installer or digest verification exists; `http`/redirect handling, zero/≥2-match selection, `id` collision recovery, concurrency and cache eviction are all unmeasured. `state::ready` for #159 is a board act by the Architect, not a claim this page makes. | absence of any implementation (tree read of `crates/jack-cli/src/plugin_cmd.rs`) | §6 | `plugins/marketplace-source.txt` (UNMEASURED block) |
