# Spec: plugin-format interop — installing plugins published in the Claude Code format

**Area:** `plugins` · **Issues:** #159 (marketplace source) and #160 (install / update / uninstall +
lockfile), taken together by operator ruling. **This page narrows both**; it does not replace them.
**Status:** **MIXED, and the split is load-bearing.** §2 is **OBSERVED** — executions of the shipped
Jack binary against a real installed plugin root on this machine. §4 is **OBSERVED** — the on-disk
format, read from this machine's filesystem. §5–§8 are **DESIGN** and marked as such.
**Fixtures:** `conformance/fixtures/plugins/plugin-format-interop.txt` (I1–I9, the observed payload
accounting and the format shapes; plus a declared **UNMEASURED** block for the design half).

> **Why this page exists.** Operator ruling, Ivo 2026-11-13: *"we need to have plug-ins from claude
> working in jack."* An issue target is named: `squire@squire`. The ruling is narrower than "support
> the other product" and wider than a single plugin: Jack must **install, update and remove** plugins
> published in that format, from that format's marketplace sources, with **Jack's own** marketplace
> and lockfile (#159, #160) still governing, and **every write confined to `~/.jack`**.
>
> **The finding that shapes this page.** Jack is **not** starting from nothing. Its own `--plugin-dir`
> loader already reads a real interop plugin root — manifests, `agents/`, `skills/`, `hooks/` — and
> renders them correctly (§2). The interop gap is therefore **not** "parse the format". It is
> **acquire, pin and enable**: fetching a source, resolving and pinning a version, and turning on the
> two payload kinds a session cannot use from `--plugin-dir` today (`hooks/` beyond accounting, and
> `.mcp.json`). This page specs that gap and nothing else.

> **Naming exception — operator ruling, Ivo 2026-11-13, the second application of the `/takeover`
> precedent.** Public Jack may name **Claude Code**, its **format names** (`.claude-plugin`,
> `plugin.json`, `CLAUDE_PLUGIN_ROOT`) and its docs **for this reader only**. It is a deliberate,
> limited hole in the no-vendor-wording rule (`ops/publish-voice-gate.sh`, denylist term `claude`),
> **confined to the format reader**, not a loosening of it. Every byte must be attributable to this
> page: if a reviewer cannot trace a literal to the plugin-format reader, it does not belong.
>
> **This page is inside the exception.** `docs/spec/` is pruned from the public export
> (`ops/publish-exclude.txt:73`), so naming the product here is both permitted and invisible to the
> export gate — exactly as `docs/spec/tools/takeover.md` already does. What **ships** is the code,
> and §9 pins how the code carries the literal: one captured identifier per concept, allowlisted by
> exact line, no orphans.

> **Clean-room.** §2 is measurement of **Jack's own binary**. §4 records an **installed product's
> on-disk format**, read directly from this machine's filesystem. No reference source was read and no
> reference CLI was executed for this page.

---

## 1. The one rule that decides the rest

The ruling keeps **two** formats in play and they must not be conflated:

| | owner | this page's relation |
|---|---|---|
| Jack's marketplace source + lockfile (`marketplaces.json`, `installed.json`) | #159 / #160 | **consumed unchanged** — this page adds a source *kind* and a version *precedence*, nothing more |
| The Claude Code plugin/marketplace format (`.claude-plugin/marketplace.json`, `.claude-plugin/plugin.json`) | the interop reader | **this page defines the read contract** |

So an interop marketplace is **a source**, in exactly #159's sense. `install <name>@<source-id>`
resolves through it, the payload lands in #160's cache path, and #160's lockfile pins the version.
This page does not invent a second store, a second lockfile or a second selection grammar.

---

## 2. What Jack already does (OBSERVED)

Binary: `jack 0.2.0`, `/home/sniffski/.local/opt/jack-trial-23f5/bin/jack`. One-shot invocations,
stdin closed, `timeout 30`. The root under test is a **real** installed marketplace plugin:
`~/.claude/plugins/marketplaces/squire/plugin`.

| argv | observed | exit |
|---|---|---|
| `--plugin-dir <M> agents` | `Plugin agents:` → `squire:browser-driver · inherit`, `squire:presenter · inherit`; `Built-in agents:` 6 rows; header `8 active agents` | 0 |
| `--plugin-dir <M> --dump-skills` | `bundled=5 managed=0 user=0 project=0 plugin=5`, then `plugin<TAB>squire:android-driving`, `squire:captcha-dial`, `squire:presenting`, `squire:release`, `squire:web-driving` | 0 |
| `--plugin-dir <M> --dump-commands` | `commands=0` | 0 |
| `--plugin-dir <M> --dump-output-styles` | `output_styles=0` | 0 |
| `--plugin-dir <M> --dump-hooks` | `plugin<TAB>squire<TAB>SessionEnd<TAB><TAB>bash ${CLAUDE_PLUGIN_ROOT}/hooks/cleanup-idle-browsers.sh` | 0 |
| `--plugin-dir <cache> agents` | identical roster rows to the marketplace copy | 0 |

**Observation (I1–I4).** The existing loader (#158, #282, #388) already reads the interop manifest,
`agents/*.md`, `skills/<name>/SKILL.md` and `hooks/hooks.json` from a real interop root, and renders
the `<plugin>:<name>` namespace #159 §3 assumes. **Interop for payload kinds is shipping.**

**Observation (I2a).** `squire` ships **no** `commands/` directory, so `commands=0` is the *correct*
result, not a failure. A conformance check that expects a non-zero command count from this plugin
would be measuring the fixture, not Jack. `commands/` is exercised against a plugin that has one
(§10).

**Observation (I5) — the flag is global, and that is a measurement trap.** `jack agents --plugin-dir X`
is a **parse error**: `error: unknown option '--plugin-dir'`, because `--plugin-dir` is declared on
the top-level command (`crates/jack-cli/src/main.rs:694`), not on `agents`. The correct argvs are the
ones tabulated above, where the flag precedes the subcommand. Recorded because the first capture
attempt for this page hit it and read as "the flag does not exist".

---

## 3. The interop gap (DESIGN, derived from §2)

Four things `--plugin-dir` cannot give a user, and each is a rung of this issue:

1. **Acquisition.** `--plugin-dir` reads a path the user already has. Nothing fetches a marketplace
   source or a plugin payload, and there is no cache.
2. **Pinning.** No record of *which version* of *what bytes* a user has. #160 supplies the lockfile;
   this page supplies the version **precedence** interop needs (§4.7).
3. **Enabling.** `--dump-hooks` proves the hook block is **parsed**; §2 does not show it firing. A
   plugin's hooks and MCP servers must be separately switched on (§8).
4. **MCP.** `.mcp.json` at the plugin root **is read** — a plugin's servers are bridged into a turn
   under the qualified name `plugin_<plugin>_<server>` (#159/#160), discovered for every launch path
   through the one shared builder and reported by `--dump-mcp` (#917), so a plugin whose whole value
   is its MCP server contributes its tools from `--plugin-dir`. An earlier revision of this page
   listed this as the single largest functional gap ("not read at all"); that reading is superseded,
   and the acceptance check it turned on (§10) now passes on the shared builder.

---

## 4. The format, as observed on disk (OBSERVED)

Read from `~/.claude/plugins/marketplaces/squire/` (the marketplace), its child `plugin/` (the
publisher's source), and `~/.claude/plugins/cache/squire/squire/0.9.3/` (an installed copy). Six
marketplace manifests were read in total to separate field *rules* from one publisher's habits.

### 4.1 The marketplace manifest

`<source-loc>/.claude-plugin/marketplace.json`:

```json
{
  "name": "squire",
  "owner": { "name": "ihubanov" },
  "autoUpdate": true,
  "plugins": [
    { "name": "squire", "source": "./plugin",
      "description": "Squire — desktop/browser automation …", "version": "0.9.3" }
  ]
}
```

Top-level keys observed across the six: `name`, `owner`, `plugins` always; `$schema`, `description`,
`renames`, `autoUpdate` sometimes. **`name` is the source identity** and is what `@<source-id>`
matches; `owner` is display data and is never a trust anchor.

### 4.2 `plugins[].source` has two shapes

| shape | example | meaning |
|---|---|---|
| **string**, relative path | `"./plugin"`, `"./plugins/medusa-dev"` | a directory inside the marketplace checkout |
| **object** | `{"source":"git-subdir","url":"https://…/claude-plugins.git","path":"plugins/api-security-testing","ref":"v1.5.5","sha":"faf5305…"}` | a subdirectory of another git repo, pinned by `ref`/`sha` |

Both were observed in a single catalog (`claude-plugins-official`, 317 entries). The object form is
the one that makes a version **unavailable from the marketplace** — it carries a `sha`, not a
semantic version.

### 4.3 The plugin root

A root is a directory holding `.claude-plugin/plugin.json` with payload directories beside it — the
same root `plugin-load-path.md` §2.1 already defines, so **no second root concept is introduced**:

```
plugin/
  .claude-plugin/plugin.json    {"name":"squire","version":"0.9.3","description":"…","author":{"name":"ihubanov"}}
  agents/                       browser-driver.md, presenter.md
  skills/<name>/SKILL.md        web-driving, captcha-dial, presenting, android-driving, release
  hooks/hooks.json              {"hooks":{"SessionEnd":[{"matcher":"","hooks":[{"type":"command","command":"bash ${CLAUDE_PLUGIN_ROOT}/hooks/cleanup-idle-browsers.sh"}]}]}}
  .mcp.json                     {"mcpServers":{"squire":{"command":"npx","args":["-y","@sniffski/squire@1.34.5"],"env":{…}}}}
```

`manifest.name` is the `<plugin>` in `<plugin>:<name>`; `manifest.version` is the semantic version the
lockfile wants. Payload directories are **optional and independent** — this plugin has no
`commands/`, another in the same fleet does; §2's loader already treats an absent directory as
contributing nothing, not an error.

### 4.4 `.mcp.json` — the plugin's MCP declaration, and its tool namespace

```json
{ "mcpServers": { "squire": { "command": "npx", "args": ["-y", "@sniffski/squire@1.34.5"],
                              "env": { "NODE_ENV": "production",
                                       "APPIUM_MCP_CDP_ENDPOINT": "http://localhost:9222" } } } }
```

This is the **same `mcpServers` shape** `jack-mcp` already deserializes
(`crates/jack-mcp/src/lib.rs:78`), so a plugin server needs no new transport concept — only a
discovery point.

**The tool namespace is plugin-qualified, and this is not cosmetic.** The plugin's own agent declares
its tools as `mcp__plugin_squire_squire__create_session`, `…__playwright_navigate`, and so on. So the
model-facing name shape for a plugin-provided server is

```
mcp__plugin_<plugin>_<server>__<tool>
```

Jack's own unprefixed shape is `mcp__<server>__<tool>` (`crates/jack-mcp/src/lib.rs:59`). A plugin
server bridged under the unprefixed shape would leave every `tools:` list in that plugin's agents
**unresolvable** — the agent would advertise a tool the session never registered. Jack already knows
this prefix exists: `crates/jack-core/src/dispatch.rs:833` carries `mcp__plugin_squire_squire__`.

### 4.5 `hooks.json` and `${CLAUDE_PLUGIN_ROOT}`

The observed command is `bash ${CLAUDE_PLUGIN_ROOT}/hooks/cleanup-idle-browsers.sh`. Jack's hook bus
already expands exactly this variable: `const PLUGIN_ROOT_ENVS: [&str; 2] = ["CLAUDE_PLUGIN_ROOT", "JACK_PLUGIN_ROOT"]`
(`crates/jack-core/src/hooks.rs:313`), and it accepts the `$NAME` and `${NAME}` spellings. A
plugin's hooks therefore need the **root** to be set for that plugin when the command is expanded —
the one requirement this page adds is that the root is the **installed cache path**, not the source.

### 4.6 Install layout and the records it produces

`~/.claude/plugins/cache/<source>/<plugin>/<version>/` holds a full copy of the root, including
`.mcp.json`, plus a `.in_use/<pid>` marker directory. Comparing the cache copy with the source copy:
**every file is identical except `.in_use/`** — no rewriting, no manifest flattening. The sidecar
records are `known_marketplaces.json` (`{id: {source, installLocation, lastUpdated}}`) and
`installed_plugins.json` (`{"version":2,"plugins":{"<plugin>@<source>":[{scope, installPath, version,
installedAt, lastUpdated, gitCommitSha}]}}`).

**These two file names are the product's, and #159 forbids copying it.** Jack uses
`marketplaces.json` / `installed.json` (#159 §2.1, #160 §2). What this page takes from §4.6 is the
**layout discipline**, not the names: one directory per resolved `<source>/<plugin>/<version>`, a
byte-faithful copy, and no rewriting of the payload. `gitCommitSha` is worth keeping as a **field**,
because it is the only identifier an object-shaped source can offer (§4.7).

### 4.7 Version: the one field that cannot be read the way #159 assumes

#159 §2.3 makes `version` **required** on a catalog entry. Measured over the official catalog:
**14 of 317** entries carry one; **303 do not**. `squire`, `thedotmack/claude-mem` and the local
marketplaces do; the bulk do not. Requiring it as #159 does would **refuse most real sources** — the
interop reader would be correct and useless.

**DESIGN delta (declared, and it scopes #159 rather than discarding it).** For an **interop source**,
the resolved version is the first of:

| # | source of truth | when |
|---|---|---|
| 1 | catalog `plugins[].version` | present — authoritative, exactly as #159 says |
| 2 | the plugin root's `.claude-plugin/plugin.json` `version` | catalog omits it (the 303 case) |
| 3 | the source's pinned commit (`sha`/`ref` from a `git-subdir` source, else the resolved HEAD) | the manifest carries no version either |
| 4 | **REFUSE**, naming what was missing | none of the above resolve |

So `version` stays **required for a resolvable pin**, and *where* it may come from is what widens.
Nothing is ever pinned to "unknown" or to `HEAD` moving underneath a user. #159's requirement is
untouched for Jack's own catalogs and is **scoped** for interop sources — the same
revise-by-decision discipline #160 used on the confinement gate pin.

---

## 5. The reader, and the exact scope of the exception (DESIGN)

The clean-room exception is **confined to the format reader**: the directory and file names the
reader must open to recognise a plugin or a marketplace. It buys **names, not implementation** —
nothing about how the other product *behaves* is claimed, and no source is consulted.

**Inside the exception** (may be named in shipped code, one captured identifier each):

| identifier | value | why it must exist |
|---|---|---|
| manifest directory | `.claude-plugin` | every root and marketplace locates its manifest through it |
| marketplace manifest file | `marketplace.json` | the catalog's file name |
| plugin manifest file | `plugin.json` | the plugin's file name |
| MCP declaration | `.mcp.json` | the plugin's server declaration |
| root variable | `CLAUDE_PLUGIN_ROOT` | already shipped in `PLUGIN_ROOT_ENVS` (`hooks.rs:313`) |

**Outside the exception** — refused, and each already has a Jack name: the sidecar record file names
(§4.6, Jack uses its own), the product's on-disk cache layout *names*, and any user-facing string that
says the other product's name. Those use Jack's vocabulary.

`const PLUGIN_MANIFEST_DIR: &str = ".claude-plugin"` (`crates/jack-cli/src/plugin_cmd.rs:228`) is
already the shipped precedent and the voice allowlist already pins that exact line.

---

## 6. Composition with #159 and #160 (DESIGN)

- **Source kind.** An interop marketplace is a `dir` or `https` source in #159's sense; its catalog is
  parsed by the interop reader instead of #159's `schema`-versioned catalog. **Selection grammar is
  unchanged** — `install <name>[@<source-id>]`, zero or ≥2 unqualified matches refuse naming the
  qualified form (§159 §2.4). `squire@squire` is the qualified form working as designed.
- **Payload.** An entry resolves to a plugin **root**, loaded by the **same loader** (§2). No second
  root concept, no second `<plugin>:<name>` namespace.
- **Cache and pin.** Payload writes to #160's cache path; the pin goes in `installed.json` and carries
  `version` plus, when the source is object-shaped, the commit `sha` (§4.7 row 3).
- **Verbs.** `install`, `update`, **`uninstall`** — the shipped `plugin`-level grammar has no `remove`
  (§160 §0: `plugin remove` is a clap parse error; `MarketplaceCommand` declares `Remove` one level
  down). The operator ruling says "remove"; **it means `uninstall`** at this level, exactly as #160
  recorded. This page adds no verb.
- **`update` never runs implicitly.** A catalog may declare `autoUpdate: true` (§4.1). Jack **ignores
  it**: only an explicit `plugin update` moves a pin (#160 §3). An interop source telling Jack to
  auto-update is data, not an instruction.

---

## 7. Writes, confinement, and what install does *not* do (DESIGN)

Every write lands under the config home — `resolve_config_home()`
(`crates/jack-config/src/lib.rs:92-97`), i.e. `<config-home>/plugins/` and `cache/` — the rule
`ops/plugin-confinement-gate.sh` asserts as a positive tripwire. **Nothing is written into the
marketplace source**, which for a `dir` source is the user's own working tree.

**Install is inert** (extends #159 §4, which says installing does not enable a plugin's hooks):

- `install` writes the payload and the pin. It does **not** execute anything from the payload.
- A fetched `.mcp.json` is **data until enabled**: the `command` in it is executed only once the
  plugin is enabled **and** a session starts, never at fetch or install time.
- `hooks/` are **parsed, not fired**, until enabled — matching what `--dump-hooks` already does.
- **Enabling is an explicit act** (`plugin enable`, which the shipped grammar already lists). Enabling
  a plugin is consenting to run its hooks and its MCP command; the ruling's acceptance check
  (§10) performs it deliberately.

Confinement is testable as a fact, not a promise: a test hashes the source tree before and after
install/update/uninstall and asserts it is unchanged, and traces the process for write-flag syscalls
outside the config home (the gate's existing shape).

---

## 8. MCP: discovery, naming, and the trust it implies (DESIGN)

1. **Discovery.** A plugin root's `.mcp.json` is read at **session load**, from the installed cache
   root — never from the marketplace source at fetch time.
2. **Naming.** Servers are bridged under `mcp__plugin_<plugin>_<server>__<tool>` (§4.4). The
   unprefixed `mcp__<server>__<tool>` is **not** used for a plugin server, because the plugin's own
   agents reference the qualified name and must resolve.
3. **Root variable.** Hook and MCP commands are expanded with the plugin's own root, so
   `${CLAUDE_PLUGIN_ROOT}` resolves to the cache copy (§4.5).
4. **Trust.** Running a plugin's MCP server executes a third party's command line, with a
   third-party-supplied `env`. That is the same class of decision as the source's `permissions` and
   is exactly why enabling is separate from installing (§7). A plugin that is installed but not
   enabled contributes **no** MCP tools and fires **no** hooks.
5. **Failure is fail-open, per server.** A `.mcp.json` that will not parse, or a server that will not
   start, contributes nothing and does not abort the session — the posture `jack-mcp` already takes,
   and the one #282's payload loader already takes for an unreadable directory.

---

## 9. How the code carries the literal (DESIGN — the gate discipline)

`ops/publish-voice-gate.sh` denylists `claude` case-insensitively, and its allowlist is
**exact path + exact full line + reason** — never a path glob, never a line number. One pin excuses
one occurrence. So the exception cannot be expressed as "this file is exempt"; it must be **a handful
of exact lines**.

The rule the implementation is held to, adopted verbatim from `docs/spec/tools/takeover.md` §8:

1. Each denylisted literal lives in **one captured identifier per concept**, in one small module —
   never inline in prose, never repeated at each use site. (`PLUGIN_MANIFEST_DIR` is the precedent.)
2. The allowlist grows by a **handful of exact lines**, each with a reason naming this reader, and
   **no orphans**.
3. **A commit message must not contain the denylisted word** — a message hit is never excusable. The
   subject and body say "the plugin-format reader" and cite the issue. A squash-merge takes the MR
   title as the commit subject, so **the MR title obeys the same rule**.
4. **Generated files are never allowlistable.**

`docs/spec/` never reaches the gate, so **this page** is outside it — the gate constrains the shipped
code and the commit messages.

---

## 10. Conformance tests (what the two MRs must prove)

The observable surface splits into what a **shipped binary** can already be measured against (§10.1,
available now) and what the implementation must add (§10.2, red until it lands).

### 10.1 Reader conformance — measurable against today's binary

1. `--plugin-dir <interop root> agents` lists the plugin's agents as `<plugin>:<agent>` (I1).
2. `--plugin-dir <interop root> --dump-skills` accounts them as `plugin=<n>` with `<plugin>:<name>`
   rows (I2).
3. **A root with no `commands/` reports `commands=0` and does not fail** (I2a) — asserted explicitly,
   because "0 is correct" is the assertion most likely to be broken by a helpful future change.
4. `--dump-hooks` reports the plugin's `SessionEnd` hook with `${CLAUDE_PLUGIN_ROOT}` **unexpanded at
   accounting time** (I4) — expansion happens at fire time, and a fixture that demanded expansion here
   would pin the wrong moment.
5. The `agents --plugin-dir` mis-placement is a parse error (I5), so future harnesses do not
   re-discover it.
6. A plugin that **does** ship `commands/` reports them — exercised against a plugin that has one, so
   §10.1(3) is not vacuous. **No such plugin exists in the interop sources read for this page**;
   the fleet's own local plugin has `commands/`, and the fixture uses it with that provenance stated.

### 10.2 Installer conformance — written now, red until the second MR lands

7. **Fetch** a `dir` source and an `https` source; refuse `http`/`file`/`git`/`ssh` by name before I/O.
8. **Version precedence** (§4.7): a catalog entry with `version` wins; entry without it falls back to
   the plugin manifest; with neither, to the pinned `sha`; with none, **refuse**. Four cases, each a
   test, because the 303/317 measurement is the reason the rule exists.
9. **Confinement:** source tree hashes unchanged across install/update/uninstall; no write-flag
   syscall outside the config home.
10. **Install is inert:** after install, nothing from the payload has executed — no hook fired, no MCP
    command run. Asserted by installing a payload whose hook and MCP command each touch a sentinel file
    and asserting the sentinel **does not exist**.
11. **Pin discipline** (#160 §3): same version/different digest **REFUSES**; older **REFUSES**;
    `install` never moves a pin; `update` does, and reports `old → new`.
12. **`uninstall` leaves the subscription** — never removes the source from `marketplaces.json`.

### 10.3 The live acceptance check (the ruling's definition of done)

Into a **fresh** `JACK_CONFIG_DIR`, with no pre-existing state:

1. add the `squire` marketplace source and `install squire@squire`;
2. a session shows the plugin's **skills** (`squire:web-driving`, …) and its **MCP tools** resolving
   under `mcp__plugin_squire_squire__*` after enabling;
3. `installed.json` pins the resolved version (`0.9.3`);
4. `plugin update squire@squire` reports no-op against an unchanged catalog, and advances when the
   catalog moves;
5. `plugin uninstall squire@squire` removes the payload and the pin, leaving the source subscribed.

**One honest catch the acceptance text invites.** The ruling says "its commands, skills and MCP server
work". **`squire` ships no `commands/`** — `--dump-commands` returning `0` is correct for it (§2,
I2a). A check that demands commands from this plugin would fail a correct install. §10.3(2) therefore
asserts skills + MCP for `squire`, and the **command** surface is exercised against a plugin that has
one (§10.1(6)). This is flagged rather than silently satisfied by a plugin substitution.

---

## 11. Accepted deltas, and what is deliberately unmeasured

**Deltas, each declared where it lands:**

| # | delta | why |
|---|---|---|
| 1 | Interop sources resolve `version` by the §4.7 precedence, scoping #159 §2.3 | 303/317 real entries carry no version; the strict rule would refuse most sources |
| 2 | `mcpServers` are bridged under `mcp__plugin_<plugin>_<server>__<tool>` | the plugin's own agents reference that name (§4.4) |
| 3 | `autoUpdate` in a catalog is **ignored** | only an explicit `update` moves a pin (#160 §3) |
| 4 | "remove" in the ruling means the shipped verb **`uninstall`** | #160 §0: `plugin remove` is a parse error |

**UNMEASURED, stated rather than glossed:** no fetcher, catalog parser or installer exists, so
fetch/redirect handling, digest computation, concurrency, cache eviction and version drift are
unmeasured. **No reference source was read and no reference CLI was executed**; §2 is Jack's own
binary and §4 is an installed product's on-disk files. **Authenticity is not claimed**: `digest` is
integrity, not a signature, and a plugin's `owner` is display data, never a trust anchor (§4.1).
