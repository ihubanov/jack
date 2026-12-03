# Live self-map (`self_map`) — generated structure + live state

**Issue:** #314. **Status:** contract landed with the generator; the `self_map` tool and its live
overlay are the core lane's half. **All code cites are at `507e2235`** unless stated otherwise.

**Operator request (verbatim, #314):** "Would be nice if it has something like a live map on its
current structure and functionality, so it is more self-aware on how it actually functions."
**Supervisor constraint (verbatim):** "Keep it lean: generated from code, no hand-written map."

**Failure this cures (#312).** Asked "what are you?", Jack answered from `--help` and the
surrounding environment and described itself as a reimplementation. The map must make the true
answer reachable in one tool call: its own tool surface, agent types, provider, permission
posture, and session state.

---

## 1. The artifact

| | |
|---|---|
| Path | `crates/jack-cli/src/generated/self-map.json` |
| Producer | `jack --dump-self-map` (hidden; `crates/jack-cli/src/main.rs`, `crates/jack-cli/src/selfmap.rs`) |
| Regen | `ops/self-map-regen.sh` |
| Drift check | `ops/self-map-regen.sh --check` |
| Consumers | the `self_map` tool embeds it with `include_str!`; no filesystem read at call time |

The artifact is **committed** and **generated**: nothing in it is hand-typed. `ops/self-map-regen.sh
--check` regenerates into a temp file and `cmp`s the committed file, so both a missing artifact and
a stale one are RED. The `cmp` is deliberate — `git diff -- <path>` is blind to an untracked file,
which would let a missing artifact pass the drift check vacuously.

**Feature set is part of the contract.** The tool registry is feature-gated (`grep-tool`,
`webfetch`, …), so a default-feature binary emits a different `tools` section than the shipped one.
The map describes the **shipped** build (`--workspace --all-features`, the release build), and the
drift gate therefore compares against `jack` extracted from the release tarball (`JACK_BIN=…`),
not against a freshly-built default binary. A locally regenerated map from any other feature set
is a false drift, not a true one.

Output form: one JSON object, `{ "schema": 1, "static": { <section>: … } }`; canonical pretty JSON
(2-space indent, LF, UTF-8, trailing newline, keys sorted, arrays sorted by their declared key).
**Determinism rules**, enforced by the generator:

- the same tree in produces byte-identical output (run twice and compare);
- no timestamps, hostnames, cwd, user home, git ref/sha, registry paths, or process-env values;
- tool descriptions are read with `DescriptionEnv::captured()`
  (`crates/jack-tools/src/description.rs:105`), never `from_process` (`:124`) — the latter
  varies with `$SHELL`, cwd, and git presence;
- the `JACK_*` names are source-scanned (see `config` below), and the scan stops at the
  `#[cfg(test)]` that opens the test **module**, so test probes cannot enter the shipped map
  while a test-only `const`/`use`/`fn` early in a file does not truncate its real reads;
  two consequences are deliberate. A test-only item that is not a module — a `#[cfg(test)]`
  `const`, `use`, or `fn` above the module — stays inside the region, so a name appearing only
  there would enter the map; on this tree that is harmless only because the three
  `#[cfg(test)] const` fallbacks in `sage_node.rs` repeat names that have real production reads.
  And a file that declares no test module is scanned whole;
- failure is non-zero with no partial document: an unreadable manifest, a duplicate tool/section
  name, or output over 256 KiB.

## 2. Sections

Each section is emitted by the generator from the code that registers it. No section is a
hand-maintained list.

| Section | Source of truth in code | Static / live |
|---|---|---|
| `crates` | Workspace glob `crates/*` (`Cargo.toml:15`): per crate `name`, `description`, `[features]` keys, and `path = "../…"` dependency edges from its `Cargo.toml`; workspace `version` (`Cargo.toml:18`). | static |
| `tools` | The registered set at its captured environment: `jack_tools::default_set_with_history_in` (`crates/jack-tools/src/lib.rs:337`); SAGE tools via `crate::sage::register` (`crates/jack-cli/src/sage.rs:832`); cli-level launchers via `crate::surface::advertised_tool_definitions` (`crates/jack-cli/src/surface.rs:45`); eager/deferred split `EAGER_CORE` (`crates/jack-tools/src/deferred.rs:79`); summaries are the first line of `Tool::description`, capped at 240 characters. | static (MCP tools are live-only; see §4) |
| `mcp_servers` | `mcp-servers.lock` at the repo root (schema `MCP_SERVERS_SCHEMA`). **The one manifest-sourced section**, because MCP servers are not in the tool registry. | static |
| `agents` | `SUBAGENT_TYPES` (`crates/jack-core/src/agents.rs:900`); per type `when_to_use`, `model`, whether it has its own prompt, and `allowlist` (`:419`, `:235`). | static |
| `permissions` | Vocabulary only: `Decision` (`crates/jack-perm/src/lib.rs:44`), `WorkspaceTrust` (`:65`), the resolved mode spellings `PermissionMode::wire` (`crates/jack-core/src/agents.rs:192`), and the `PermissionRule` field names (`crates/jack-perm/src/lib.rs:103`). | vocabulary static; resolved mode/trust live |
| `stop_conditions` | `TurnOutcome` (`crates/jack-core/src/stop.rs:20`), `StopCondition` (`:77`) with each variant's `plain_english()` (`:63`). | static |
| `providers` | `Quirks::VANILLA` field values (`crates/jack-provider/src/quirks.rs:30`). The adapter **names** are deliberately absent from the published artifact: `ADAPTER_NAMES` (`crates/jack-provider/src/lib.rs:55`) carries a vendor token, and the publish-voice fence refuses any allowlist key under `generated/` — so the artifact carries quirks only, the names stay in code (allowlisted where they are written), and the live gate `ops/openai-adapter-gate.sh` is where both adapters are exercised. | quirks static; adapter names live-only |
| `config` | Home dir name, the four layer paths via `SettingsLayers::resolve` with placeholder (`<cwd>`, `<config-home>`) inputs, `TRUST_RECORD_NAME`, and every `JACK_*` name used in the production region of the shipped sources (`crates/<crate>/src/**` and `build.rs`; `tests/`/`examples/` excluded): one row per distinct `(name, path)` pair, sorted by name then `path`. | names/paths static; resolved values live |
| `skills` | `bundled_names()` (`crates/jack-skills/src/lib.rs:268`), `SKILL_FILE` (`:40`), and the layer labels from `SkillSource::as_str` (`:65`). | bundled names static; loaded set live |
| `commands` | The interactive built-ins, derived from the one command registry `jack_tui::slash_menu::COMMANDS` (`crates/jack-cli/src/slash.rs::interactive_builtins`), the bundled `/orchestrate` (`:51`), and the non-interactive rule (skills only). | built-ins static; loaded plugin commands live |
| `hooks` | The event constants and `FIRING_ORDER` (`crates/jack-hooks/src/lib.rs:50-72`), plus `unsupported_events`: names the reference accepts as `hooks` keys that Jack **can never fire**. Currently `PreCompact` alone — summary compaction is `WONT` (H-04), so there is no trigger to fire it from and none is planned. The list exists so the omission is stated, not silent: a name dropped from `events` with no record would leave a config that still parses and a hook that never runs (#572 §3). | static |

**The tautology rule.** The `tools` section reads the registry at regen time — `EAGER_CORE`,
`default_set_with_history_in`, the SAGE registration, and the advertised surface — never a list
written into the generator, the spec, or a doc. `mcp_servers` is the only section allowed a
manifest as its row source, and only because MCP servers have no registry entry until connected.

**The `JACK_*` scan.** Rust has no reflection over `pub const`, so the env surface is derived by
scanning source text: every string literal matching `^JACK_[A-Z0-9_]+$` in the production region
of every source file the SHIPPED binary is built from — `crates/<crate>/src/**/*.rs` and
`crates/<crate>/build.rs`, collapsed to one row per distinct `(name, path)` pair and sorted by
name then `path`. `tests/`, `examples/` and `benches/` are deliberately NOT scanned: each is a
separate cargo target that `cargo build` never compiles and no release binary links, so a literal
there is not part of the surface this map describes (#742). The `*_KEYS` constants in `crates/jack-config/src/lib.rs:121-222` appear as a
subset; they are not a second source.

**Where the production region ends.** At the `#[cfg(test)]` that introduces a `mod` — not at the
first `#[cfg(test)]` token in the file. A test-only `const`, `use`, or `fn` carries the same
attribute, and cutting at the first one truncates real code: `crates/jack-cli/src/sage_node.rs`
declares three `#[cfg(test)] const` fallbacks at `:76`–`:80` and reads `JACK_NODE_ADDR`,
`JACK_TLS_ADDR`, `JACK_CMT_RPC_ADDR`, `JACK_CMT_P2P_ADDR` at `:175`–`:178`, `JACK_CONFIG_DIR` at
`:358`, and `JACK_SAGE_BIN` at `:439`. On that tree the first-token rule emitted 101 pairs from
34 files and silently dropped all six of those; the module rule emits 107 pairs from 35 files and
removes nothing. A `#[cfg(test)]` quoted inside a comment is skipped too, since it precedes no
item.

**No line number in a row, on purpose.** The earlier shape recorded `path:line` per literal
occurrence. The line is an unrelated edit away from moving, nothing in the tree reads it, and
`--check` is a byte comparison, so every branch that shifted a line anywhere in `crates/` reddened
the drift gate for a change it did not make. The row key is therefore `(name, path)`: a rename, a
removal, or a name **newly appearing in a file** still changes the map and still reds; an
additional use of a name the file already carries does not, and neither does a bare line move.
Dropping the field is not a loss of signal — occurrence counts and positions were never the
contract.

## 3. The `self_map` tool (core lane)

- **Name:** `self_map`; registered on the deferred pool (not `EAGER_CORE`), so its one-line stub is
  the only context cost. A direct call to an unloaded pooled tool is the documented backstop.
- **Input:** `{"section": <one of the section names, or "live">, "format": "json"|"text"}`,
  `additionalProperties: false`.
- **Output:** the tool result `content` is a JSON string. With no `section`, an index (≤ 4 KiB)
  with each section's name, summary, size, and whether it carries live fields. With `section`,
  `{schema, section, data, live, truncated, omitted}`. `data` is copied verbatim from the embedded
  artifact; `live` is collected at call time. They are never merged, so an agent can tell a
  generated fact from a runtime one.
- **Bounds:** index ≤ 4 KiB, one section ≤ 32 KiB, whole response ≤ 64 KiB. Overflow keeps the
  first N sorted entries and sets `truncated: true` with an `omitted` count — never a silent drop.
- **Failure modes:** an unknown section is `Outcome::Error` naming the known sections (never a
  fallback to the index); an unknown `format` is an error; an unavailable live collector yields
  `null` live fields and the call still succeeds.

## 4. Live fields (core lane)

Read from runtime state at call time: `version` (`CARGO_PKG_VERSION`), `provider`, `model`,
`permission_mode`, `trust` + `cwd`, loaded `skills`, loaded plugin `commands`, `session`,
`features`, `counters`, and `mcp_tools` (names + summaries). `build` is **`null`**: no git/build sha
is embedded today, and the map must not invent one.

**Deliberately not live:** SAGE reachability/counts and the dynamic-memory store size. There is no
cached state for them; probing would make `self_map` slow and non-deterministic. That part of
#314's live list is out of this contract's scope and is stated here rather than implied as covered.

## 5. Declared limits

1. **`mcp_servers` drift is manifest → artifact only.** The drift check cannot catch
   "`mcp-servers.lock` says `squire` but the binary never registers it". A green `mcp_servers`
   section is **not** evidence the server exists; existence is covered by #315's own acceptance.
2. **The empty-list arm is retired for a tree that has the manifest.** On any tree carrying
   `mcp-servers.lock`, the section is expected to be non-empty; asserting "empty" would green a
   section policy says should now have a row.
3. **Vocabulary vs resolution.** `permissions` and `config` emit the *names/paths* statically; the
   resolved mode, trust, and values are live fields. A static table cannot witness the runtime
   decision, and the map does not claim it does.
4. **The identity-prompt line is shared with #312 A**, not duplicated: when asked what it is,
   Jack consults `self_map` rather than guessing. The line lands once, under #312's owner.

## 6. Ownership

- **spec lane** — this contract, the generator (`--dump-self-map`, `selfmap.rs`), the regen script,
  and the committed artifact.
- **core lane** — the `self_map` tool, its registration, and the live overlay.
- **architect** — the `self-map-drift` CI job (`.gitlab-ci.yml` is architect-owned; the spec lane
  reports the job block, and the block calls `ops/self-map-regen.sh --check`).
