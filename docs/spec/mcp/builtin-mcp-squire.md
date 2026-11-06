# Spec: the built-in Squire roster is advertised without a spawn, and callable on demand

**Status:** implemented and gate-measured on jack 0.2.0 at `a63b5722`. This page records what the
build DOES and the observation that established each claim; it is not a request for a change.
**Gate:** `docs/gates/squire-stub-gate.md` · **Runner:** `crates/jack-cli/tests/squire_stub_431.rs`
**Manifest:** `crates/jack-cli/builtin/squire-tools.json` · **Launch:** `crates/jack-cli/src/builtin_mcp.rs`

---

## 1. The roster is a committed manifest, and it costs no process

The built-in server's descriptors come from a file compiled into the binary
(`include_str!("../builtin/squire-tools.json")`), not from a live `tools/list`. Each entry becomes a
`ToolDefinition` named `mcp__squire__<name>`, and the session advertises them through the deferred
layer (§7 of the harness spec) like any other pooled tool: loaded names travel as full definitions
in the request's `tools` array, the rest as one-line `<available-deferred-tools>` stubs.

This is the whole point of the manifest: discovery happens before any tool call, so if the
descriptors came from the server, the server would have to start at session start. It does not.

**Observation.** `the_shipped_roster_is_advertised_and_nothing_is_spawned` runs one headless turn
with a recording fake `npx` first on `PATH`; the request offers all 32 manifest names and the
marker file the fake would write is absent.

## 2. A settings override repoints the built-in at any stdio command

`mcpServers.squire` in a settings layer (`local` → `project` → `user`, first decision wins) replaces
the shipped launch. The built-in then behaves as an ordinary configured server: it connects eagerly,
and **its roster is the server's `tools/list`, not the manifest**. `disabledMcpServers: ["squire"]`
silences it entirely.

The override is what makes an offline measurement possible at all: point `squire` at a local stdio
script and the whole dispatch path — `tools/call`, the answer back to the model — is exercised with
no Node, no browser, and no network.

**Observation.** `a_call_reaches_a_local_stub_and_its_answer_reaches_the_model` writes
`{"mcpServers":{"squire":{"command":"python3","args":["…/squire_stub_server.py","--tool",
"select_platform"]}}}`, and the request then offers exactly the stub's one tool rather than the
manifest's 32.

## 3. An overridden built-in is a FULL definition, not a pooled stub

The deferred hint of §3 of the roster spec ("was not loaded in this turn") belongs to the **`Default`
(lazy)** path. On the **`Overridden`** path the built-in connects eagerly, its tools arrive through
`mcp_defs`, and the model's very first `tool_use` is dispatched immediately — no hint round, one
round per call.

**Observation.** The first `tool_use` of `mcp__squire__select_platform` on the overridden path
returns the stub's sentinel `SQUIRE-STUB-431:select_platform` in that same round's `tool_result`.
The turn then completes on the second request. An earlier version of this arm asserted the hint came
first and measured the sentinel instead — the measurement, not the assumption, is recorded here.

## 4. The launch is pinned, and the pin lives in the crate

The shipped launch is `npx -y @sniffski/squire@1.31.2` as a stdio child. `bundle.lock` carries no
`SQUIRE_TAG`, so the pin is a crate constant and a unit test reds if the lock ever gains one —
an unpinned `npx -y` resolves `latest` on a cold cache, which is the failure that motivated the pin.
The Node floor (>= 22.12) and the 300-second first-call timeout belong to that launch.

**Not measured by the gate.** The gate bypasses this launch on purpose (§2 of the gate doc): it
needs Node and registry access. The pin's own contract is pinned by unit tests in `builtin_mcp.rs`,
not by the stub gate.

## 5. Non-coverage

- Says nothing about any real browser-driving behaviour; the stub answers with a sentinel and opens
  nothing.
- Does not grade the manifest's `inputSchema` entries against what the live server would send. The
  manifest deliberately carries one-line descriptions and permissive schemas; a later follow-up may
  re-advertise mid-session with the server's exact schemas.
- Says nothing about the `jack-mcp` transport itself — `docs/spec/mcp/mcp-client.md` — or about the
  resource tools (#431's sibling concern) — `docs/spec/mcp/builtin-mcp-roster.md` §3.
