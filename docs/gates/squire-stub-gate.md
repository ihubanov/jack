# SQUIRE STUB GATE — the built-in roster is advertised, and one of its tools is callable

**Issue:** #431 (J2 parity census, note 26309) · **Area:** `area::mcp` · **Owner:** jack-trial
**Subject:** `crates/jack-cli/builtin/squire-tools.json` + `crates/jack-cli/src/builtin_mcp.rs`
**Runner:** `crates/jack-cli/tests/squire_stub_431.rs` (four scenarios, `--features live-transport`)
**Stub:** `conformance/tools/squire_stub_server.py` (stdio JSON-RPC, no browser, no network)
**Spec:** `docs/spec/mcp/builtin-mcp-squire.md`
**Provenance:** `docs/provenance/mcp/431-squire-stub-gate.md`

> **Why this exists.** The census graded Squire **UNMEASURED** on `a63b5722`: the 32-tool manifest is
> in the tree, but no CI job ever launched the built-in and nothing asserted that a session offers
> or can call one of its tools. A committed descriptor file proves that a file exists. It does not
> prove that a model can reach a browser tool, and the #431 census was right to refuse to carry it
> as done on that basis.

---

## 1. What is asserted

| Arm | Scenario | Assertion |
|---|---|---|
| roster | `the_shipped_roster_is_advertised_and_nothing_is_spawned` | every name in the manifest is OFFERED to the model — as a full definition in `tools` or a one-line stub in `<available-deferred-tools>` — and no child process started |
| callable | `a_call_reaches_a_local_stub_and_its_answer_reaches_the_model` | a model `tool_use` for `mcp__squire__select_platform` is dispatched to a local stdio server, and that server's sentinel comes back in that same round's `tool_result` |
| control (i) | `a_server_that_advertises_nothing_offers_no_squire_tools` | an override advertising no tools yields no squire name — the roster assertion reads the server, not a constant |
| control (ii) | `a_failing_stub_call_does_not_produce_the_sentinel` | a server answering `isError` never yields the sentinel in the `tool_result` |

The negative controls are not decoration. Without them, arm 1 could be satisfied by a compiled-in
manifest and arm 2 by a string that happens to appear in a request body. Each control fails on the
exact perturbation that would otherwise be invisible.

## 2. Why the roster arm and the call arm are TWO scenarios

`builtin_mcp.rs::setting` resolves the layered settings to `Default`, `Disabled`, or
`Overridden(entry)`. `Default` offers the manifest descriptors and spawns nothing;
`Overridden` REPLACES them with whatever the named server advertises and connects eagerly
(`turn.rs`, the `Setting::Overridden` block). So a session either carries the shipped roster or a
stub's own `tools/list` — never both. A single turn asserting "manifest advertised" and
"call answered by the stub" would have to fail on a correct product; the honest split is two runs
with two different settings.

## 3. The one command

```
cargo test -p jack-cli --features live-transport --test squire_stub_431
```

CI runs it in the named `squire-stub-gate` job (which also refuses a harness-only PASS when
`target/debug/jack` is absent) and again inside `feature-live-transport`, whose
`cargo test -p jack-cli --features live-transport` picks the target up for free.

Everything is local:

- the model endpoint is a loopback scripted-SSE server opened by the test (`TcpListener` on
  `127.0.0.1:0`), so no gateway and no `JACK_BASE_URL` from the environment;
- the Squire server is `conformance/tools/squire_stub_server.py` over stdio;
- the roster arm puts a recording fake `npx` first on `PATH`, so "nothing spawned" is observed as a
  marker file that must NOT exist.

## 4. What this gate does NOT assert — read this before quoting it as coverage

- **Not** the shipped launch. `npx -y @sniffski/squire@1.31.2` is never executed: it needs Node and
  registry access, and a network-dependent CI gate is the reason `ops/m3-mcp-gate.sh` is
  manual-only. The pin itself is covered by a unit test in `builtin_mcp.rs`.
- **Not** the Node floor, the first-call timeout, or the `starting Squire` notice — those belong to
  the `npx` launch this gate deliberately bypasses.
- **Not** any real browser behaviour. The stub answers `select_platform` with a sentinel; it opens
  nothing. Whether the real server drives a browser is not measured here and is not claimed.
- **Not** the 32 manifest schemas' correctness. Arm 1 asserts each name is offered; it does not
  grade the `inputSchema` the live server would send.

A green run therefore says exactly one thing: **the built-in roster reaches a model, at least one
of its tools completes a call round trip against a real MCP stdio server, and neither fact depends
on anything beyond the machine.** That is what "no longer UNMEASURED" means for this build.
