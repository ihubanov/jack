# Spec: the observed built-in MCP roster (`mcp_servers`)

**Area:** `area::mcp` · **Issue:** #157 · **Status:** observed (M0)
**Reference under test:** `claude-local` @ `77c0428` (see `reference.lock`)
**Oracle:** the observed CLI entrypoint `node dist/cli.mjs -p 'say hi' --output-format stream-json
--verbose`, with a **capture gateway** at `ANTHROPIC_BASE_URL` (so no network is needed), an
**empty** scratch `CLAUDE_CONFIG_DIR` + `HOME`, and a scratch cwd — read the `system`/`init` stream
record's `mcp_servers` and `plugins` fields.

> Clean-room reference material. Every claim cites an **observation** of the running binary; no
> reference source was read. Fixture: `conformance/fixtures/mcp/157-builtin-mcp-roster.json`
> (`mcp-builtin-roster.meta.json`, pending — see §4).

This page answers one question raised by #157's premise — *"code-explorer/sage/squire as built-in
mcps/plugins same we have in claude-local"*: **what does the observed CLI actually ship as a built-in
MCP server, and how does it expose or refuse the three named ones?** (Companion to
`docs/spec/mcp/builtin-mcps.md`, which records the ownership/licence *ruling*; this page records the
*observed behavior* the ruling is about.)

---

## 1. Observed: there is NO built-in MCP server

Run **A** — empty config home, no `--mcp-config`, no cwd `.mcp.json`:

```json
"mcp_servers": [],
"plugins": []
```

The same init record **is** populated for other capability lists — `tools` (27 entries, incl.
`Bash`/`Read`/`Edit`/`find_tools`/…), `slash_commands` (24), `agents` (6) and `skills` (12). So the
empty `mcp_servers` is **"nothing configured"**, not "list not implemented": the observed CLI ships
built-in **tools**, **slash commands**, **agents** and **skills**, and **zero built-in MCP
servers**.

**Observation:** fixture `mcp/157-builtin-mcp-roster.json` → `run_A_empty_config`.

## 2. Observed: the roster is entirely config-supplied, keyed by name

Run **B** — the four names the claude-local config home carries (`appium-mcp` = the Squire package,
`claude-code-explorer`, `numberbox`) **plus** a hypothetical `sage`, each supplied via
`--mcp-config` and pointed at a working stdio server:

```json
"mcp_servers": [
  {"name": "appium-mcp", "status": "connected"},
  {"name": "claude-code-explorer", "status": "connected"},
  {"name": "numberbox", "status": "connected"},
  {"name": "sage", "status": "connected"}
]
```

One `{name, status}` entry per configured server, keyed by the `mcpServers` **name** — the same
`mcp_servers` shape already documented in `mcp-client.md` §4. **Squire (`appium-mcp`) and
`claude-code-explorer` are not built in to the observed CLI**; they appear only because they are
listed in the user's `mcpServers`. The observed CLI today carries **no `sage` server** either — the
name shows up only when supplied from config (SAGE-as-a-built-in is **#147**, not an observed
behavior).

**Observation:** fixture `mcp/157-builtin-mcp-roster.json` → `run_B_configured_names`.

## 3. Observed: exposure status is reachability, not provenance

Run **C** — one configured name (`claude-code-explorer`) whose command does not exist:

```json
"mcp_servers": [
  {"name": "claude-code-explorer", "status": "failed"}
]
```

The observed CLI **accepts the name** and reports `status: "failed"` (the `connected`/`failed`
values already recorded in `mcp-client.md` §4). It applies **no ownership, licence or policy check**
— it does not refuse a server by provenance. The refusal to bundle the third-party explorer is
**Jack's #157 policy decision**, made on licence/clean-room grounds; it is not a behavior of the
observed CLI.

**Observation:** fixture `mcp/157-builtin-mcp-roster.json` → `run_C_unreachable`.

---

## 4. What Jack must reproduce, and the declared divergence (#155)

There is nothing "built in" to reproduce: the observed CLI's roster **is** whatever the user
configures. Jack's gap is only that it cannot yet **emit** a populated `mcp_servers` at all — its
session init hardcodes empty capability lists, so a client cannot tell "nothing configured" from
"not implemented" (`docs/spec/mcp/builtin-mcps.md` §1). That emission is **#155**.

Until #155 lands, the capture is a **pending** conformance case
(`mcp/157-builtin-mcp-roster.meta.json`): listed and counted, never silently skipped, and never
edited to green a suite.

## 5. Non-coverage

- Does **not** restate the ownership/licence ruling or the `jackdaw` refusal test — those are
  `docs/spec/mcp/builtin-mcps.md` (§2–§4).
- Does **not** restate #147's SAGE node lifecycle; SAGE is a built-in to be *created*, not an
  observed behavior recorded here.
- Does **not** grade Jack's `_meta` key divergence (that is `mcp-bridging`).
- Says nothing about MCP **transport** discovery/precedence — `docs/spec/mcp/mcp-client.md`.
