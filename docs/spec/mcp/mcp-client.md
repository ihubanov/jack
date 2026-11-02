# Spec: MCP client behavior (transports, discovery, bridging)

**Area:** `area::mcp` · **Issue:** #7 · **Status:** M0 observation
**Reference under test:** `claude-local` @ `77c0428` (see `docs/spec/core/cli-surface.md` §8)
**Oracle:** the observed CLI entrypoint `dist/cli.mjs` pointed at a tiny **stdio MCP server**
(`conformance/tools/mcp_probe_server.py`) that logs every JSON-RPC line it receives, plus the
capture gateway at `ANTHROPIC_BASE_URL` to read the model-facing tool surface.

> Clean-room reference material. Every claim cites an **observation** of the running binary; no
> reference source was read. Fixtures in `conformance/fixtures/mcp/`.

---

## 1. Configuring a server, and the transport shapes

Servers are declared under **`mcpServers`** (a JSON object keyed by a server **name**). The same
shape is accepted by the `--mcp-config <json-or-file>` flag and appears as `mcpServers` in
`settings.json` / `.claude.json`.

Transport shapes observed:

| Transport | Config |
|---|---|
| **stdio** | `{ "command": "python3", "args": ["<server.py>"] }` (a child process) |
| **SSE** | `{ "type": "sse", "url": "http://host/sse" }` |
| **HTTP** | `{ "type": "http", "url": "http://host/mcp" }` |

**Observation:** fixture `mcp/discovery.json` (`transport_config_shapes_observed`).

---

## 1b. Where server config is discovered — `.mcp.json` / `.mcp-local.json` (#58)

Besides `--mcp-config` and `mcpServers` in the settings layers, the observed CLI discovers servers
from **two project files in the cwd**, both using the same `{"mcpServers":{…}}` shape:

| File | Read? (observed) |
|---|---|
| `<cwd>/.mcp.json` | yes — the observed CLI connects its servers |
| `<cwd>/.mcp-local.json` | yes — the observed CLI connects its servers |

**Merge vs override (observed):** servers from all sources are **merged by name**; on a **name
collision** the higher-precedence source wins.

- `.mcp.json` vs the **user settings** `mcpServers` (same name): the **`.mcp.json`** server
  connected (settings' did not) ⇒ `.mcp.json` **overrides** settings `mcpServers`.
- `.mcp-local.json` vs `.mcp.json` (same name): the **`.mcp-local.json`** server connected
  ⇒ `.mcp-local.json` **overrides** `.mcp.json`.
- `.mcp.json` + `.mcp-local.json` (different names): **both** connected (union).

**Precedence (highest → lowest), for a colliding name:**
**`.mcp-local.json` > `.mcp.json` > settings `mcpServers`.** (Mirrors the settings naming: the
fork-private "*‑local*" overrides the shared file.)

**Observation:** fixture `mcp/discovery-merge.json` (a logging stdio probe server configured in
competing sources; which one connected is read from its log).

**Not established:** whether `.mcp-local.json` (and `.mcp.json`) are also looked up under the
**user/config-home** (only `<cwd>` was tested); the exact precedence when the settings layer is
non-user (project settings' `mcpServers` vs `.mcp.json`); and `--mcp-config` / `--strict-mcp-config`
interaction with these files (still §7).

---

## 2. Connect + handshake (stdio, byte-exact)

The client spawns the server and speaks **newline-delimited JSON-RPC 2.0** over its stdin/stdout.
The observed sequence:

```
client → initialize            (id 0)
server → initialize result
client → notifications/initialized   (notification, no id)
client → tools/list            (id 1)
client → prompts/list          (id 2)
client → resources/list        (id 3)
```

The **`initialize` request** (exact):

```json
{ "method": "initialize",
  "params": {
    "protocolVersion": "2025-11-25",
    "capabilities": { "roots": {}, "elicitation": {} },
    "clientInfo": { "name": "claude-code", "title": "Claude Code",
                    "version": "1.0.0-local+g77c04285d.20261004",
                    "description": "Anthropic's agentic coding tool",
                    "websiteUrl": "https://claude.com/claude-code" } },
  "jsonrpc": "2.0", "id": 0 }
```

**Observation:** fixture `mcp/handshake.json` + raw `mcp/probe-server-traffic.log`.

**Consequence for Jack:** the MCP client identifies itself as **`claude-code`** with the build-stamped
version. Jack's client info (name/branding) is a decision for the Architect, but the
**protocolVersion**, **capability set** (`roots`, `elicitation`), the ids, and the list order are
reproduced as observed.

---

## 3. Discovery — what it asks, and the result shapes

After `initialize`, the client calls **`tools/list` → `prompts/list` → `resources/list`** (in that
order). Result shapes observed:

| Call | Result key | Entry shape |
|---|---|---|
| `tools/list` | `tools` | `{ "name", "description", "inputSchema": {"type":"object","properties":{…},"required":[…] } }` |
| `prompts/list` | `prompts` | `{ "name", "description" }` |
| `resources/list` | `resources` | `{ "uri", "name", "mimeType" }` |

**Observation:** fixture `mcp/discovery.json` (`discovery_calls`); the probe server advertised
`tools`/`resources`/`prompts` capabilities, and all three list calls were made.

**Note (not reproduced):** `resources/templates/list` was not observed; whether the client calls
it when a server advertises resource templates is not established here.

---

## 4. Connection status reporting

The `system` / `init` stream record (see `hooks/hook-events.md` §4 for the stream shape) carries an
**`mcp_servers`** array, one entry per configured server:

```json
[ { "name": "probe", "status": "connected" },
  { "name": "sse1",  "status": "failed" },
  { "name": "http1", "status": "failed" } ]
```

**Observation:** fixture `mcp/discovery.json` (`init_mcp_servers_field`). A reachable stdio server
reports `connected`; unreachable SSE/HTTP endpoints report `failed` (and no extra error text on
stderr in this run).

---

## 5. Bridging into the model tool surface

Two facts, both surprising and important:

1. **Naming.** An MCP tool is exposed to the model as **`mcp__<server>__<tool>`** — double
   underscores between the `mcp` prefix, the server name, and the tool name
   (e.g. `mcp__probe__probe_echo`).
2. **Deferred, not top-level.** Adding an MCP server does **not** change the top-level model
   `tools` array (observed still **29** built-ins — the same set as the no-MCP baseline for #4).
   MCP tools are **deferred**: the model loads them on demand with **`find_tools`**, after which
   they are callable by their `mcp__…` name.

**Observation:** fixture `mcp/bridging.json`. The captured model request (via the gateway) held 29
tools and no `mcp__*` entry; in the real-gateway run the model called `find_tools` with query
`probe echo`, received
`Now available (call them by name): mcp__probe__probe_echo`, then called
`mcp__probe__probe_echo { "text": "hello-from-model" }`.

---

## 6. Call translation (model → MCP)

A model tool call to `mcp__<server>__<tool>` is forwarded to the server stripped of the prefix:

| Model side | MCP wire |
|---|---|
| `name: "mcp__probe__probe_echo"` | `tools/call` with `params.name = "probe_echo"` |
| `input: { "text": "hello-from-model" }` | `params.arguments = { "text": "hello-from-model" }` |
| — | `params._meta = { "jack/toolUseId": "<tool_use id>", "progressToken": <n> }` |

The server's result `content` array is passed back to the model verbatim:
`[{ "type": "text", "text": "echo:hello-from-model" }]`.

**Observation:** fixture `mcp/bridging.json` (`call_translation`); the probe server logged the
exact `tools/call` it received.

**INTENTIONAL DIVERGENCE (#153 class 5, operator ruling 2026-10-13).** The observed CLI's captured
`_meta` key is `claudecode/toolUseId`; Jack emits `jack/toolUseId`. This is a deliberate interop
break (Jack has no users yet). The capture `mcp/bridging.json` is EVIDENCE and is NOT edited; the
divergence is declared in `mcp/bridging.meta.json`. An MCP server written against the observed CLI
that keys on `claudecode/toolUseId` will not find Jack's tool-use id; it must key on
`jack/toolUseId`.

---

## 6b. Resource tools (model → `resources/list` / `resources/read`) — #431

Two MCP-backed tools reach **resources** rather than tools. Their **definitions** (name,
description, `input_schema`) are the captured `tools` entries in
`conformance/fixtures/tools/tools.json`; their **behaviour** is taken from the **published MCP
specification at revision `2025-11-25`** (`PROTOCOL_VERSION`), because the reference was never
observed calling either one.

| Model side | MCP wire |
|---|---|
| `ListMcpResourcesTool { server? }` | `resources/list` with `params: {}` against the named server, or every connected server |
| `ListMcpResourcesTool` result | each `Resource` (`uri`, `name`, optional `mimeType`, optional `description`) plus a `server` field naming the server that advertised it |
| `ReadMcpResourceTool { server, uri }` | `resources/read` with `params: { "uri": "<uri>" }` |
| `ReadMcpResourceTool` result | `ReadResourceResult.contents`: one or more of `{ uri, mimeType?, text }` or `{ uri, mimeType?, blob }` (base64) |

Rules applied:

- **Only when a server connected.** With no MCP server, neither tool is registered or advertised —
  a tool whose only possible answer is "nothing to read" is not offered.
- **A `-32601` answer to `resources/list` means "no resources"**, not a failure (§3's rule for an
  optional capability).
- **A `resources/read` result with no `contents` array is a protocol error**, not an empty read;
  reporting "empty" for a malformed answer would tell the model the resource itself is empty.
- **One failing server does not hide another's resources.** The listing reports the failure
  alongside the resources that succeeded, and errors only when nothing could be listed.
- **An unknown `server` name is an error** naming what *is* connected, so the model can retry.

**Declared limit — the lazily-started built-in is not covered.** The resource tools are registered
for servers that have **connected**. The built-in Squire roster is the opposite shape: it starts its
child on the **first call** (#315), so at the moment the tool set is built nothing has connected and
it contributes no resources — a session with only the built-in gets neither tool. Wiring it would
mean `ListMcpResourcesTool` starting a browser-driving process merely to enumerate resources its
manifest does not carry, which is a behaviour decision this change does not take. `--mcp-config`
servers (explicit or via the `Overridden` setting) are connected eagerly and **are** covered.

**NOT OBSERVED — no parity claimed for the result text.** Neither tool's model-facing result string
was captured. Jack's wording for both results is its own (a one-line-per-resource listing, and the
resource's chunks in order with a blob labelled as base64). The structured `data` payload carries
the spec's fields verbatim; the prose does not claim to reproduce anything.

**Observation that established the definitions:** `conformance/fixtures/tools/tools.json` (the
captured `tools` array, both entries verbatim; no declared voice substitution applies).

---

## 7. Open questions / not reproduced

- **SSE and HTTP transports** — only *config shapes and failure status* are observed; a live
  SSE/HTTP session (headers, framing, auth) is not exercised.
- **Auth / OAuth** for remote servers — not observed.
- **Reconnection / server crash**, and how a tool call behaves when the server dies mid-session.
- **Non-text tool result content** (`image`, `resource` blocks) → model representation.
- **`resources/templates/list`** and **prompts invocation** (`prompts/get`) — not observed.
- **The resource tools' invocation and result text** (#431) — neither call was captured; the wire
  shapes above come from the specification, not from an observation (§6b).
- **Server → client requests/notifications** (`sampling`, `roots/list`, log notifications) — the
  advertised `roots`/`elicitation` client capabilities imply support; the exchange is not observed.
- **Multiple servers with the same tool name** — collision/resolution rules not observed.
- **`--strict-mcp-config`** (`cli-surface.md` §3) — its effect (ignore all but `--mcp-config`) is
  not separately re-probed here.
