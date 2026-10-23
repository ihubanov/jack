# Spec: CLI non-interactive surface — observation sweep (#164–#172)

**Area:** `area::core` · **Issues:** #164 #165 #166 #167 #168 #169 #170 #171 #172
**Reference under test:** `claude-local` @ `g77c04285d` — the running bundle reports
`1.0.0-local+g77c04285d.dirty.20261005 (Claude Code)` (see *§5 Revision* for the date-suffix note).
**Oracle:** the entrypoint `node dist/cli.mjs …`, executed directly — **not** the `run.sh`
launcher. Every row below is an **execution** of the running reference; no reference source was
read (the project's clean-room methodology).

> **Scope.** This page is the **non-interactive** half of the surface sweep. The rendered-frame /
> TUI half is `jack-tools`'s; the two halves share ONE table (format proposed in *§4*).

---

## 1. Method — how the observed CLI is driven

1. **Entrypoint, not launcher.** `run.sh` (reached via `probe-reference.sh`) **mangles argv and
   suppresses stderr** — `probe-reference.sh mcp --help` prints the *top-level* help, and bare words
   become MCP-config paths. The launcher is not the oracle. (Corroborates `cli-surface.md` §7; the
   argv-mangling detail is new.)
2. **No auto-update, no build.** Every capture ran with `CLAUDE_LOCAL_NO_AUTO_UPDATE=1`, which
   short-circuits `run.sh` before any fetch/build; the on-disk bundle (`dist/cli.mjs`, built
   2026-10-05) is a prebuilt artifact — running it is not a build.
3. **stdout/stderr captured separately**, exit code recorded per invocation.

**Observation:** all of §1. (No fixture owed for the launcher's argv behaviour — it is an
artefact of *our* probe path, not the CLI.)

---

## 2. Enumeration checklist (execution output — clean-room legal)

### 2.1 Top-level surface
`node dist/cli.mjs --help` → 61 lines, exit 0, stderr clean. **1 program name (`claude`), 50 option
entries, 8 subcommand entries.** Full text is the committed fixture `core/cli-help.txt`.

### 2.2 Subcommands (`<cmd> --help`, each exit 0)
`agents`, `auth`, `doctor`, `install`, `mcp`, `plugin` | `plugins`, `setup-token`,
`update` | `upgrade`. Committed fixture `core/cli-subcommands-help.txt`.

### 2.3 Sub-subcommands (newly enumerated this sweep — NOT in any committed fixture yet)

| Parent | Sub-subcommands (from `<cmd> --help`) |
|---|---|
| `mcp` | `add`, `add-from-claude-desktop`, `add-json`, `get`, `list`, `remove`, `reset-project-choices`, `serve`, `help` |
| `plugin` | `disable`, `enable`, `install`\|`i`, `list`, `marketplace`, `uninstall`\|`remove`, `update`, `validate`, `help` |
| `plugin marketplace` | `add`, `list`, `remove`\|`rm`, `update`, `help` |
| `auth` | `login`, `logout`, `status`, `help` |

Each `<cmd> <sub> --help` was executed and captured (exit 0). **→ needs jack-spec**: a new fixture
`core/cli-subsubcommands-help.txt` (same `===== … =====` shape as the subcommand fixture).

### 2.4 Slash commands / skills
In the non-interactive (`-p`) surface a leading `/name` is resolved as a **skill**:

| Invocation | exit | stdout |
|---|---|---|
| `-p "/help"` | 0 | `Unknown skill: help` |
| `-p "/"` | 0 | ``Commands are in the form `/command [args]` `` |
| `-p "/definitely-not-a-skill"` | 0 | `Unknown skill: definitely-not-a-skill` |
| `-p "skills"` (no slash) | 0 | **a model turn** (dead gateway → hangs, exit 124) — *not* a client list |

**There is no non-interactive `/help` or built-in slash-command listing.** `-p "/help"` is a skill
lookup that fails, exit 0. The authoritative built-in slash list is a **TUI** artifact → `jack-tools`.
The `-p "skills"`/`-p "agents"` listings are **model answers over the harness system prompt**, not
client-side enumerations (proved: with `ANTHROPIC_BASE_URL` pointed at a dead port they hang, exit
124, whereas the real `agents` subcommand answers instantly).

---

## 3. Observed behaviour by issue group

Each row is an execution. `ec` = exit code.

### #164 — tool allow/deny: `--tools` / `--allowed[-tools]` / `--disallowed[-tools]`
| Invocation | ec | Observed |
|---|---|---|
| `--tools nosuchtool -p hi` | 0 | accepted, **no validation**; a turn runs |
| `--allowedTools …` / `--disallowedTools …` | — | variadic free-form tool names; help: "Comma or space-separated list of tool names to allow/deny" |

`--tools` help: `Use "" to disable all tools, "default" to use all tools, or specify tool names`.

### #165 — debug: `--debug` / `--debug-file`
| Invocation | ec | stderr (exact) |
|---|---|---|
| `--debug-file /nonexistent-dir-xyz/x.log -p hi` | **1** | node crash — `Error: ENOENT: no such file or directory, open '/nonexistent-dir-xyz/x.log'` … `at logForDebugging` … `Node.js v26.5.0` |

**A bad `--debug-file` directory is an uncaught startup crash**, not a friendly diagnostic. `--debug`
takes an optional `[filter]` (`-d, --debug [filter]`, e.g. `api,hooks`).

### #166 — stream extras: `--include-hook-events` / `--include-partial-messages` / `--json-schema`
| Invocation | ec | Observed |
|---|---|---|
| `--include-partial-messages -p hi` | **1** | `Error: --include-partial-messages requires --print and --output-format=stream-json.` |
| `--include-hook-events -p hi` | **0** | **no guard** — accepted and a turn runs (asymmetric with the sibling above) |
| `--json-schema notjson -p hi` | **124 (hang)** | stderr `Unhandled promise rejection (continuing): SyntaxError: Unexpected token 'o', "notjson" is not valid JSON` … **the process does NOT exit** |

**Two real defects to reproduce/decide:** (a) `--include-hook-events` enforces no prerequisite while
`--include-partial-messages` does; (b) an invalid `--json-schema` logs and **hangs** instead of
exiting non-zero.

### #167 — `--effort` / `--fallback-model` / `--worktree`
| Invocation | ec | Observed |
|---|---|---|
| `--effort bogus -p hi` | **1** | `error: option '--effort <level>' argument 'bogus' is invalid. It must be one of: low, medium, high, max` (note the **`It must be one of:`** phrasing — *not* commander's `Allowed choices are`) |
| `--fallback-model nosuchmodel -p hi` | 0 | accepted, no model-name validation; a turn runs |
| `--worktree -p hi` | 0 | accepted with `-p` (no worktree created in this mode) |

### #168 — config/socket: `--setting-sources` / `--strict-mcp-config` / `--messaging-socket-path`
| Invocation | ec | Observed |
|---|---|---|
| `--setting-sources bogus -p hi` | **1** | `Error processing --setting-sources: Invalid setting source: bogus. Valid options are: user, project, local` |
| `--strict-mcp-config -p hi` | 0 | accepted; a turn runs |
| `--messaging-socket-path /nonexistent-dir-xyz/s.sock -p hi` | 0 | **path not validated**; a turn runs |

### #169 — `agents` subcommand + `--agent` / `--agents`
`claude agents` is a **real client-side subcommand** (answers with a dead gateway):
```
30 active agents

User agents:
  <name> · <model>          (e.g. beast-belief-auditor · inherit)
Plugin agents:
  jack-dev:jack-core · inherit
Built-in agents:
  claude-code-guide · haiku
  Explore · haiku
  general-purpose · inherit
  Plan · inherit
  statusline-setup · sonnet
```
Three groups: `User agents:` / `Plugin agents:` / `Built-in agents:`, each `  <name> · <model>`.
`agents --setting-sources bogus` → exit 1, the §#168 error. `agents list` → exit 1,
`error: too many arguments for 'agents'. Expected 0 arguments but got 1.`

| Invocation | ec | Observed |
|---|---|---|
| `--agent nosuchagent -p hi` | 0 | **ignored** — no error; a turn runs |
| `--agents notjson -p hi` | 0 | **bad JSON silently ignored**; a turn runs (the #193 shape: missing/bad input reported as success) |
| `--agents '{"r":{"description":"d","prompt":"p"}}' -p hi` | 0 | accepted |

### #170 — `mcp` subcommand
| Invocation | ec | Observed |
|---|---|---|
| `mcp list` | 0 | `Checking MCP server health...` then one line per server `<name>: <cmd> - ✓ Connected` (spawns stdio servers) |
| `mcp get nosuch` | 1 | `No MCP server found with name: nosuch` |
| `mcp add` (missing args) | 1 | `error: missing required argument 'name'` |
| `mcp reset-project-choices` | 0 | `All project-scoped (.mcp.json) server approvals and rejections have been reset.` + `You will be prompted for approval next time you start Claude Code.` |
| `--mcp-config /nonexistent-xyz.json -p hi` | 1 | `Error: Invalid MCP configuration:` / `MCP config file not found: /nonexistent-xyz.json` |

`mcp add` options: `-t/--transport <stdio|sse|http>`, `-s/--scope <local|user|project>`,
`-e/--env`, `-H/--header`, `--client-id`, `--client-secret`, `--callback-port`. `mcp serve`:
`-d/--debug`, `--verbose`.

### #171 — slash commands with `--disable-slash-commands`
Help text: `Disable all skills`. **Observed effect** (dead gateway, so no side effects):
| Invocation | ec | stdout |
|---|---|---|
| `-p "/update-config"` *without* the flag | 0 | (skill **resolves**; the run needs the gateway — empty stdout on a dead one) |
| `--disable-slash-commands -p "/update-config"` | 0 | `Unknown skill: update-config` |

So the flag makes a real skill **resolve as unknown** — the skill registry is emptied. (An
`/update-config` is a real, listed skill name; `/help` is not.)

### #172 — `plugin` / `plugins` + `--plugin-dir`
| Invocation | ec | Observed |
|---|---|---|
| `plugin list` | 0 | `Installed plugins:` then `❯ <name>@<marketplace>` / `Version:` / `Scope:` / `Status: ✔ enabled|✘ disabled` |
| `plugin marketplace list` | 0 | `Configured marketplaces:` then `❯ <name>` / `Source: GitHub (<owner>/<repo>)\|Directory (<path>)` |
| `plugin install nosuchplugin` | 1 | `✘ Failed to install plugin "nosuchplugin": Plugin "nosuchplugin" not found in any configured marketplace` |
| `plugin validate /nonexistent-xyz` | 1 | `Validating plugin manifest: /nonexistent-xyz` / `✘ Found 1 error:` / `❯ file: File not found: /nonexistent-xyz` / `✘ Validation failed` |

`plugin install` options: `-s/--scope <user|project|local>` (default `user`). `plugin marketplace`
sub-subcommands: `add`, `list`, `remove`|`rm`, `update`. `plugins` is an exact alias of `plugin`.

---

## 4. The ONE gap table (shared format — proposed for `jack-tools` to adopt)

**Shared file (proposed):** `docs/spec/core/surface-observation-table.md` — one table, both halves.
`jack-tools` appends rows with `surface = interactive`; this sweep owns `surface = non-interactive`.
The numeric fold stays in `conformance/surface-gaps.txt` (declared) + `ops/surface-coverage-gate.sh`
(measured) — see §6.

| Column | Meaning |
|---|---|
| `entry` | the flag / command / slash-command / keybinding token |
| `surface` | `non-interactive` \| `interactive` |
| `reference behaviour` | the **observed** execution result (exit + stream shape + exact string) |
| `jack behaviour` | what the Jack artifact does (or `artifact needed`) |
| `status` | `implemented` \| `missing (core-planned #N)` \| `missing (non-goal)` \| `mismatch` \| `unverified` |

> **Epoch of the `jack behaviour` column — a claim about main, corrected per-row.**
> Each cell says what Jack does at the revision it is read against; the column is not pinned to
> one binary. The numeric fold in the artifact note below — **22 of 52 reference flags**, **0 of
> 8 reference commands**, **0 of 19 subcommands** — measures the shipped artifact
> `jack-v0.2.0-gde33324` (build 26504, pipeline 3859, sha `de33324`) and is kept as **labelled
> provenance**, never restated as a current measurement; an official number moves only on a
> fresh `ops/surface-coverage-gate.sh` run against a then-current artifact.
> On main at `092d8671` the `agents` and `mcp` rows below are epoch cells, not today's: `agents`
> ACTS (`crates/jack-cli/src/main.rs:916`, `return dump::agent_roster(&cli.plugin_dir);`) and
> `mcp` ACTS under `live-transport` (variant `main.rs:717-721`, dispatched `:975`, with the
> refusal path asserting it at the `unreachable!` arm `:805-809`). A `--plugin-dir` root reaches
> a session (launch `:1347`/`:1483`, skills discovery `:1397`/`:1429`), the argument-valid
> `agents` arm (`:916`), and the five dump surfaces that take it (`--dump-skills` `:1157`,
> `--dump-hooks` `:1160`, `--dump-commands` `:1163`, `--dump-output-styles` `:1166`,
> `--dump-system-prompt` `:1182`; `--dump-mcp` `:1154` does not). Every acting subcommand leaf
> still refuses by name (`:930-931`), because the guard now carries `&& cli.command.is_some()`.

**Gap table (non-interactive — the #164–#172 items):**

| entry | reference behaviour | Jack behaviour | status |
|---|---|---|---|
| `agents` | client-side list, 3 groups, exit 0 | not in Jack's `--help` | missing (core-planned #169) |
| `--agent <a>` | accepted; unknown agent **ignored**, turn runs | absent | missing (core-planned #169) |
| `--agents <json>` | accepted; **bad JSON ignored** (turn runs) | absent | missing (core-planned #169) |
| `--tools <…>` | variadic; `""`=none, `default`=all; no name validation | absent | missing (core-planned #164) |
| `--allowedTools`,`--allowed-tools` | variadic allow list | absent | missing (core-planned #164) |
| `--disallowedTools`,`--disallowed-tools` | variadic deny list | absent | missing (core-planned #164) |
| `--debug [filter]` | optional category filter | absent | missing (core-planned #165) |
| `--debug-file <path>` | enables debug; **bad dir → uncaught ENOENT crash, exit 1** | absent | missing (core-planned #165) |
| `--include-hook-events` | **no prerequisite enforced** | absent | missing (core-planned #166) |
| `--include-partial-messages` | `requires --print and --output-format=stream-json`, exit 1 | absent | missing (core-planned #166) |
| `--json-schema <json>` | invalid JSON → logged, **process hangs** (no exit) | absent | missing (core-planned #166) |
| `--effort <lvl>` | choices; bad → `It must be one of: low, medium, high, max`, exit 1 | absent | missing (core-planned #167) |
| `--fallback-model <m>` | accepted; no validation | absent | missing (core-planned #167) |
| `--worktree [name]` | accepted (with `-p`) | absent | missing (core-planned #167) |
| `--setting-sources <s>` | bad → `Invalid setting source: <x>. Valid options are: user, project, local`, exit 1 | absent | missing (core-planned #168) |
| `--strict-mcp-config` | accepted | absent | missing (core-planned #168) |
| `--messaging-socket-path <p>` | accepted; **path not validated** | absent | missing (core-planned #168) |
| `mcp` | full subcommand tree (§2.3, §#170) | absent | missing (core-planned #170) |
| `plugin`/`plugins` | full subcommand tree (§2.3, §#172) | absent | missing (core-planned #172) |
| `--plugin-dir <path>` | repeatable; session-only plugin dir | **present and consumed** — a session, the argument-valid `agents` arm, and five dump surfaces take the roots; every acting subcommand refuses by name | implemented (#158, #282) |
| `--disable-slash-commands` | empties the **skill** registry (`/skill` → `Unknown skill`) | absent | missing (core-planned #171) |
| slash `/name` (non-interactive) | skill lookup; unknown → `Unknown skill: <name>`, exit 0; no built-in `/help` | absent | missing (core-planned #171) |
| `auth`, `doctor`, `install`, `setup-token`, `update`/`upgrade` | subcommands exist (§2.2) | absent | missing (non-goal) |

> **Artifact note.** No **current** Jack artifact was handy *when this table was first written*:
> the newest local build (`target-core*/debug/jack`) was **stale** — `jack 0.1.0`, no subcommands,
> and the pre-#146 banner that named the vendor. The `jack behaviour` column is therefore
> taken from the **declared ledger** (`conformance/surface-gaps.txt`) and marked `artifact needed`
> where the binary's behaviour (not its presence) is the claim.
>
> **Re-measured against the shipped CI artifact** `jack-v0.2.0-gde33324` (build job 26504, pipeline
> 3859, sha `de33324`), by `ops/surface-coverage-gate.sh` (wired in !291): the shipped binary
> implements **22 of 52 reference flags, and 0 of 8 reference commands** — measured as `flags:
> implemented 22 | missing 30 | extra 2` and `commands: implemented 0 | missing 8 | extra 0` (the
> two extra flags are Jack's own `--dump-config` and `--trust-workspace`, reported `ok`). Level 2:
> **0 of 19** subcommands. The two CORE flags the artifact gained since this sweep
> (`--system-prompt`, `--append-system-prompt`, #146) were removed from the declared ledger above;
> the declared and measured gaps now agree item by item, so the gate is GREEN at this artifact.

---

## 5. Revision

`reference.lock` pins version string `1.0.0-local+g77c04285d.20261004`. The **running** bundle
reports `1.0.0-local+g77c04285d**.dirty.20261005**`. The **commit** (`g77c04285d`) matches the pin;
only the date suffix differs (a dirty build one day later). Behavioral oracle commit is unchanged;
**flagging the suffix** so a future `reference.lock` reader is not surprised.

**Update 2026-10-14 — the running bundle has since ADVANCED past the pin.** Newer captures from the
same entrypoint (`node dist/cli.mjs`) observed **`1.0.0-local+gfc2a543f4.dirty.20261014`** (and
`gb9a9adacf.dirty.20261014` earlier the same day) — a **different commit**, not merely a later date
suffix. So `reference.lock`'s `g77c04285d` is now **stale relative to the running reference**: the
captures in this page were taken against `g77c04285d`, while the `--flag` captures in
`docs/provenance/core/164-tool-flags.md` are against `gfc2a543f4`. Consequence for readers: the
observed CLI is a **moving local working tree**, so **every capture must name the vintage that produced
it**, and any claim resting on the running reference must say which. (Raised to the architect — the
pin/re-capture decision is theirs, not this note's.)

---

## 6. What needs `jack-spec` (fixtures/spec) and what needs the Architect

- **jack-spec — fixtures:** `core/cli-subsubcommands-help.txt` (the §2.3 tree), plus
  `core/cli-subcommands-runtime.json` for the §#170/#172/#169 runtime outputs (`agents`,
  `mcp list`, `plugin list`, `plugin marketplace list`) and the §#164–#168 error strings.
  Do **not** duplicate `core/cli-help.txt` / `core/cli-subcommands-help.txt`.
  *Landed 2026-10-20:* `core/cli-subcommands-runtime.json` (+ `.meta.json`) — the §#169/#170/#172
  runtime cases, captured against a controlled scratch config (sibling meta `setup`); every case is
  `pending` until its issue lands (see `docs/provenance/core/250-subcommands-runtime-fixture.md`).
  The `cli-cases` driver now honours a manifest `setup` tree (#251, `runner.py` `materialize_setup`,
  shared with the single-case driver), so activation needs no driver change; the only residual is the
  sibling meta's relative `installed_plugins.json.installPath`, to be interpolated to the real
  config_home when a config-dependent case first flips active.
- **Architect — CI wiring (resolved):** `ops/surface-coverage-gate.sh` **is now wired** as the
  `surface-coverage-gate` job (`.gitlab-ci.yml:1118`, extending `.artifact-gate`), which runs its
  `--self-test` and then the gate against the shipped artifact — the declared-gap accounting is
  therefore enforced in CI. (This supersedes the earlier "invoked nowhere" note, a repeat of the
  #136 defect that is no longer true.)
- **Numeric fold (§6/§7):** the enumerated gaps are folded into `conformance/surface-gaps.txt`
  (declared) and measured by `ops/surface-coverage-gate.sh`; the count can only go down as items
  land.
