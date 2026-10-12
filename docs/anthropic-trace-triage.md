# Anthropic-trace triage (issue #131)

Operator request, 2026-10-12: *"check their code for any anthropic traces and fix... we don't
want anthropic trace in jack"*.

This doc is the **sweep**: every tracked file that mentions `anthropic` is classified **keep**
or **change**, with the reason. It is a *judgement* recorded per file, not a proof — see
[Non-coverage](#non-coverage). The mechanical enforcement of the line is the gate wired in the
`anthropic-trace` CI job (script-owned by #130).

## The keep/remove line

"Remove all Anthropic traces" is **half wrong**: some of these names are the wire protocol, and
ripping them out breaks every turn. The authoritative keep-list lives in issue #130; it is:

**KEEP — load-bearing. Removing these breaks the product:**

- `anthropic-version` / `anthropic-beta` header names and their constants
  (`crates/jack-provider/src/wire.rs:27-30`, sent at `:85-86`) and the `/v1/messages` path — the
  **protocol** Jack speaks to the local vLLM gateway, which natively serves the Messages shape.
- the adapter name `anthropic-wire` and the type `AnthropicWire` (`jack-provider`) — naming an
  adapter after the protocol it implements, the way an HTTP client is called an HTTP client.
- everything in `crates/jack-provider/src/egress.rs` — those mentions exist to **refuse**
  Anthropic/Claude hosts. The opposite of a trace.
- `NOTICE:21` — the interop statement; legal text, not branding.
- docs/spec pages and provenance rows citing observations of the reference (plan §2).

**REMOVE / REPLACE — Jack's own surface:**

- env var names Jack reads as its *primary* config (→ #127)
- user-facing error/help text naming a vendor variable as the thing to set (→ #128)
- the identity vacuum — Jack ships no system prompt (→ #129)

## The inventory (re-runnable)

Tracked files only, case-insensitive:

```sh
git ls-files -z | xargs -0 grep -il 'anthropic' | sort
```

Count:

```sh
git ls-files -z | xargs -0 grep -il 'anthropic' | wc -l     # 105
```

Breakdown by extension (re-run: `... | sed 's/.*\.//' | sort | uniq -c | sort -rn`):

| ext | count |
|---|---|
| `.md` | 49 |
| `.rs` | 16 |
| `.json` | 14 |
| `.txt` | 6 |
| `.sh` | 6 |
| `.py` | 6 |
| `.log` | 3 |
| `.toml` | 2 |
| `NOTICE` | 3 |

**105 files**, matching the supervisor inventory of 2026-10-12.

## Classification

Verdict is per file. A file may carry both a kept mention and a change-worthy one; where it does
(`wire.rs`), the row names the change lines and the rest is kept.

### Change (3 files — all deferred to the filed defects)

| file | verdict | reason |
|---|---|---|
| `crates/jack-cli/src/interactive.rs` | **change** | `:105` reads `std::env::var("ANTHROPIC_MODEL")` as *primary* config → #127. `:55`/`:64-71` paint the TUI before resolving the provider and, on failure, name a vendor var the user never set → #128. |
| `crates/jack-cli/src/turn.rs` | **change** | `:393` reads `ANTHROPIC_MODEL` as *primary* config → #127. (The `:3-4` doc-comment naming the `anthropic-wire` adapter is kept — adapter name.) |
| `crates/jack-provider/src/wire.rs` | **change** | `:39` `env::var("ANTHROPIC_BASE_URL")` and `:93` `env::var("ANTHROPIC_API_KEY")` are the *primary* resolvers, with no `JACK_*` chain → #127. **Kept in the same file:** the `ANTHROPIC_VERSION`/`ANTHROPIC_BETA` constants, the `anthropic-version`/`anthropic-beta` header emit, `anthropic-wire`/`AnthropicWire`, and the refusal strings. |

Plus the **identity vacuum** (#129): Jack sends `system: null` and inherits whatever the model
believes it is. This is an *absence*, not a string — it appears in **no** file in this inventory.
Searching for the sentence finds nothing; that is the defect.

### Keep — wire protocol / adapter (load-bearing; renaming breaks every turn)

| file | verdict | reason |
|---|---|---|
| `crates/jack-provider/src/lib.rs` | keep | adapter-per-wire-shape design doc (`anthropic-wire`, `openai-compat`) |
| `crates/jack-provider/src/live.rs` | keep | live transport for `AnthropicWire` (adapter name) |
| `crates/jack-provider/src/event.rs` | keep | neutral types deliberately *not* Anthropic's structs; comments describe the wire shape |
| `crates/jack-provider/Cargo.toml` | keep | doc-comment naming the `ANTHROPIC_BASE_URL` transport feature |
| `crates/jack-cli/Cargo.toml` | keep | doc-comment naming the live `ANTHROPIC_BASE_URL` feature |
| `crates/jack-config/src/lib.rs` | keep | the `first_set` fallback chain **is** `JACK_* → CLAUDE_* → ANTHROPIC_*`; `ANTHROPIC_*` is the documented *last* fallback (plan §4.4) |
| `crates/jack-core/src/session.rs` | keep | wire-shape descriptors ("Anthropic-shaped message", "Anthropic block JSON") |
| `crates/jack-core/tests/anthropic_wire_turn.rs` | keep | tests the `anthropic-wire` adapter by name |
| `crates/jack-tui/src/lib.rs` | keep | `:71` "Mirrors the terminal conditions of the Anthropic Messages wire" |
| `docs/spec/provider/wire-format.md` | keep | spec: header table (`anthropic-version`, `anthropic-beta`, …) |

### Keep — egress guard / refusal mechanism (the *opposite* of a trace)

| file | verdict | reason |
|---|---|---|
| `crates/jack-provider/src/egress.rs` | keep | refuses Anthropic/Claude hosts; purpose tag `inference:anthropic-sdk-client` |
| `crates/jack-sandbox/src/egress.rs` | keep | denylist `anthropic.com`; refusal message builder |
| `crates/jack-tools/src/webfetch.rs` | keep | `BLOCKED_HOSTS` incl. `anthropic.com` |
| `crates/jack-beast/src/wire.rs` | keep | egress tests over `https://anthropic.com` |
| `docs/spec/sandbox/egress-guard.md` | keep | spec of the client-level refusal |
| `docs/spec/bridge/bridges-and-egress.md` | keep | spec of the deny-list refusal strings |
| `docs/spec/tools/webfetch.md` | keep | spec of the WebFetch denylist |
| `conformance/gates/m7-crown-jewels/gate.py` | keep | gate asserting the byte-exact refusal string |
| `conformance/gates/m7-crown-jewels/README.md` | keep | documents check 1 (egress blocks `anthropic.com`) |
| `conformance/gates/m7-crown-jewels/run.sh` | keep | gate runner; endpoint env |
| `conformance/fixtures/egress/guard.json` | keep | refusal-mechanism fixture |
| `conformance/fixtures/egress/provider-allowed.log` | keep | observed `ANTHROPIC_BASE_URL=https://example.com` |
| `conformance/fixtures/egress/provider-denylisted.log` | keep | observed refusal |
| `conformance/fixtures/tools/invoke-webfetch-denylist.meta.json` | keep | fixture: fetch of `https://anthropic.com` |
| `conformance/fixtures/tools/webfetch.json` | keep | fixture: byte-exact refusal string |
| `docs/evidence/m7-crown-jewels/captures/*` | keep | committed byte-exact captures (egress.txt, interaction.txt) |
| `docs/evidence/m7-crown-jewels/report.md` | keep | generated report of those captures |
| `docs/evidence/65-kill-resume.md`, `.sh` | keep | evidence: gateway via `ANTHROPIC_BASE_URL` |

### Keep — spec pages citing observations of the reference (plan §2)

`docs/spec/agents/skills-subagents-teams.md`, `docs/spec/config/config-resolution.md`,
`docs/spec/mcp/mcp-client.md`, `docs/spec/provider/provider-quirks.md`,
`docs/spec/session/session-store.md`, `docs/spec/tools/tool-set.md`,
`docs/spec/tui/interactive.md`, `docs/spec/tui/stream-json.md` — **keep**: each cites an
*execution* of the reference, never its source.

### Keep — provenance (fragments + generated rollups)

`docs/provenance.md`, `docs/provenance/*.md` (rollups), `docs/provenance/*/*.md` (fragments:
`beast/90-m7-gate`, `bridge/92-bridges-and-egress`, `ci/97-clean-container-gate`,
`config/000-legacy`, `core/000-legacy`, `core/95-egress-guard`, `herdr/000-legacy`,
`provider/000-legacy`, `provider/102-provider-egress`, `tools/000-legacy`) — **keep**: plan §2
requires a provenance row per behavior; every row cites a run.

### Keep — conformance fixtures that must match the wire / observed output byte-for-byte

`conformance/fixtures/agents/{README.md,tools-agents.json}`,
`beast/{README.md,vision-bridge.json}`,
`config/{env-vars-present.txt,layer-precedence.json,README.md}`,
`core/{cli-help.txt,cli-subcommands-help.txt}`,
`e2e/{m1-bash-turn.json,m1-deny-turn.json,README.md}`,
`mcp/{handshake.json,m3-gate-transcript.json,probe-server-traffic.log,README.md}`,
`provider/{quirk-no-tool-use-in-stream.json,README.md,request-wire.json}`,
`tools/{README.md,request-shape.json,tools.json}`,
`tui/pty/main-ui.txt` — **keep**: these reproduce observed wire/CLI bytes; `request-wire.json`
in particular carries `anthropic-version`/`anthropic-beta` **byte-for-byte**.

### Keep — clean-room instruments + gate runners

`conformance/tools/capture_gateway.py`, `conformance/tools/wire_capture_proxy.py`,
`conformance/tools/m5_gate.sh`, `conformance/tools/README-m5-gate.md`,
`conformance/tools/side_by_side.py`, `conformance/gates/ip-fixtures/scan.py`,
`ops/m3-mcp-gate.sh`, `ops/m8_clean_container_gate.py`, `ops/m8-clean-container-gate.sh` —
**keep**: instruments that name `ANTHROPIC_BASE_URL` as the *endpoint variable* of the mechanism
they drive (`scan.py:58` even allow-lists it), and the refusal-byte strings they assert.

### Keep — legal / attribution / plan of record

| file | verdict | reason |
|---|---|---|
| `NOTICE` (root) | keep | `:21` interop statement "Jack speaks wire protocols implemented by other projects" |
| `licensing/apache-2.0/NOTICE` | keep | same legal text |
| `licensing/dual-mit-apache-2.0/NOTICE` | keep | same legal text |
| `licensing/README.md` | keep | `:26` reimplements others' wire protocols |
| `docs/operator-decisions.md` | keep | `:82` licensing/patent analysis (Messages API named as material term) |
| `README.md` | keep | `:8` attribution: originally derived from Anthropic's proprietary CLI |
| `JACK_REWRITE_PLAN.md` | keep | plan of record: the clean-room rule, the `JACK_*`/`CLAUDE_*`/`ANTHROPIC_*` fallback design, the egress guard ("crown jewel") |
| `docs/gates/m8-clean-container-gate.md` | keep | documents `ANTHROPIC_BASE_URL` as the endpoint var |

### Keep — agent/plugin + history

| file | verdict | reason |
|---|---|---|
| `.claude-local/…/agents/jack-core.md` | keep | agent def: "the streaming client that speaks the Anthropic Messages wire" |
| `.claude-local/…/hooks/clean-room-guard.sh` | keep | `:79` the guard names the reference tree "Anthropic-derived source" |
| `ops/shift-log.md` | keep | historical log; byte-exact refusal string recorded |

### Keep — test code (exempt from the #127 grep gate)

`crates/jack-cli/tests/held_session.rs`, `crates/jack-cli/tests/sage_turn.rs` — **keep**: these
set `ANTHROPIC_BASE_URL`/`ANTHROPIC_MODEL` to drive the binary's *current* read path. They are
test code, so the #127 gate exempts them; they may migrate to `JACK_*` once #127 lands, but that
is #127's call, not a trace in Jack's shipped surface.

## Summary

- **105 files** mention `anthropic`, case-insensitively.
- **102 keep** — wire protocol, refusal mechanism, spec/provenance/fixture observations, legal,
  clean-room instruments, test code.
- **3 change** (`interactive.rs`, `turn.rs`, `wire.rs`) — all are *primary reads of a vendor
  env var*, and all three are already filed: **#127** (config naming), **#128** (TUI error
  text + ordering). Plus the **identity vacuum** (#129), which is an absence and appears in no
  file.

## Non-coverage

Classification is a judgement call per file and this doc records a judgement, not a proof. The
gate enforces only the subset expressible as a grep.
