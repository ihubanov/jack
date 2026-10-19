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

Count (a snapshot — the set grows as the repo does; re-run to reproduce the number at your rev):

```sh
git ls-files -z | xargs -0 grep -il 'anthropic' | wc -l
```

- **105** at the supervisor's dispatch (2026-10-12).
- **110** at this MR's head. The +5 are exactly the five files this sweep and the #130 gate add —
  `docs/anthropic-trace-triage.md`, `docs/provenance/ci/130-anthropic-trace-gate.md`,
  `docs/provenance/ci/131-anthropic-trace-triage.md`, `ops/anthropic-trace-gate.sh`, and
  `.gitlab-ci.yml` — every one a **keep** (classified below).

Breakdown by extension at this MR's head (re-run: `... | sed 's/.*\.//' | sort | uniq -c | sort -rn`):

| ext | count |
|---|---|
| `.md` | 52 |
| `.rs` | 16 |
| `.json` | 14 |
| `.sh` | 7 |
| `.txt` | 6 |
| `.py` | 6 |
| `.log` | 3 |
| `.toml` | 2 |
| `NOTICE` | 3 |
| `.yml` | 1 |

## Classification

Verdict is per file. A file may carry both a kept mention and a change-worthy one; where it does
(`wire.rs`), the row names the change lines and the rest is kept.

### Change (5 files, 6 sites — all direct vendor env reads, all deferred to #127)

The removable class — the greppable one — is a **direct read of a vendor env var as Jack's own
config**. Six such reads exist on the tree today, across five files; all six are scheduled to move
onto `jack_config::first_set` (JACK_* first) by **#127**, and two also feed **#128**.

| file | verdict | reason |
|---|---|---|
| `crates/jack-provider/src/wire.rs` | **change** | `:39` `env::var("ANTHROPIC_BASE_URL")` + `:93` `env::var("ANTHROPIC_API_KEY")` — the *primary* base-url/key resolvers, no `JACK_*` chain → #127 (2 sites). **Kept in the same file:** the `ANTHROPIC_VERSION`/`ANTHROPIC_BETA` constants, the `anthropic-version`/`anthropic-beta` header emit, `anthropic-wire`/`AnthropicWire`, and the refusal strings. |
| `crates/jack-cli/src/turn.rs` | **change** | `:393` `env::var("ANTHROPIC_MODEL")` as *primary* config → #127. (The `:3-4` doc-comment naming the `anthropic-wire` adapter is kept — adapter name.) |
| `crates/jack-cli/src/interactive.rs` | **change** | `:105` `env::var("ANTHROPIC_MODEL")` as *primary* config → #127. `:55`/`:64-71` paint the TUI before resolving the provider and, on failure, name a vendor var the user never set → #128. |
| `crates/jack-cli/src/dump.rs` | **change** | `:70` `env::var("CLAUDE_CONFIG_DIR")` as a *primary* config-dir read → #127. |
| `crates/jack-core/src/session.rs` | **change** | `:113` `env::var("CLAUDE_CONFIG_DIR")` as a *primary* config-dir read → #127. |

Plus the **identity vacuum** (#129): Jack ships no system prompt and inherits whatever the model
believes it is. Two observations, same defect, different artifacts: the operator's 2026-10-12
capture read `"system": null`, while Jack's own `encode_request` omits the key entirely (it cannot
write `null`) — see `docs/spec/core/system-prompt.md` §3. This is an *absence*, not a string — it
appears in **no** file in this inventory. Searching for the sentence finds nothing; that is the defect.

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

### Keep — this sweep's own artifacts + the #130 gate (the +5)

| file | verdict | reason |
|---|---|---|
| `docs/anthropic-trace-triage.md` | keep | this doc — the judgement itself |
| `docs/provenance/ci/130-anthropic-trace-gate.md` | keep | provenance fragment for the #130 gate |
| `docs/provenance/ci/131-anthropic-trace-triage.md` | keep | provenance fragment for this sweep |
| `ops/anthropic-trace-gate.sh` | keep | the #130 gate script; its `env::var("ANTHROPIC_…")` mentions are the *pattern it detects*, not a trace Jack consumes |
| `.gitlab-ci.yml` | keep | the `anthropic-trace` job + its comment |

## Summary

- **110 files** mention `anthropic`, case-insensitively (105 at dispatch; the +5 are this sweep's
  own artifacts and the #130 gate — see above).
- **105 keep** — wire protocol, refusal mechanism, spec/provenance/fixture observations, legal,
  clean-room instruments, test code, and the +5 sweep/gate artifacts.
- **5 change** (`wire.rs` ×2, `turn.rs`, `interactive.rs`, `dump.rs`, `session.rs` — 6 direct
  vendor-env reads) — all are *primary reads of a vendor env var*, and all are filed: **#127**
  (config naming; the two `interactive.rs` concerns also feed **#128**). Plus the **identity
  vacuum** (#129), which is an absence and appears in no file.

## Non-coverage

Classification is a judgement call per file and this doc records a judgement, not a proof. The
gate enforces only the subset expressible as a grep.

## Addendum (#146) — the emitted-string rule, a SECOND greppable class

The `#130` gate scanned **env reads only**, so a vendor name inside a user-facing **string
constant** sailed past it — and one shipped: the `#129` identity fix put `You are not Claude and
you are not made by Anthropic` into `jack_core::JACK_SYSTEM_PROMPT`, the one string Jack sends
every turn. That is a trace in Jack's own voice, in a product that talks to a local model where
neither name belongs, and the negation compounds it (a negative instruction keeps the negated
entity in context). #146 rewrites the constant and adds **rule B** to `ops/anthropic-trace-gate.sh`:
a vendor NAME (`Anthropic`/`Claude` as a whole **word**, case-sensitive, on a NON-COMMENT Rust
line) now fails the run.

**Change — Jack's own emitted strings (#146, removed):**

| site | verdict | reason |
|---|---|---|
| `crates/jack-core/src/agent.rs` `JACK_SYSTEM_PROMPT` | **change** | the `#129` negation + project trivia → rewritten to a positive, vendor-free statement of who Jack is |
| `crates/jack-cli/src/main.rs` clap `about` | **change** | `Jack, a fork of Claude Code` (help text, from the founding skeleton `704eee7`) → `Jack, a local-first agentic coding CLI` |

**Keep — rule B's string keep-list (rule A never needed these; it is the same keep-by-KIND line):**

- `crates/jack-sandbox/src/egress.rs`, `crates/jack-tools/src/webfetch.rs` — the **byte-exact
  observed egress refusal** ("…refuses to connect to Anthropic/Claude hosts…"). Already keep for
  the same reason under the refusal-mechanism heading above.
- `crates/jack-peer/src/registry.rs` — the reference's **no-peers sentence** ("No other Claude Code
  sessions are running on this machine."), reproduced byte-for-byte.
- `crates/jack-core/src/session.rs` — the reference's **peer-message warning** ("…arrived from
  another Claude Code session…"), reproduced as the observed contract.
- `crates/jack-provider/src/wire.rs` — the `anthropic-wire` adapter's in-crate **test** string.

Rule B is case-sensitive on the whole word, which is why the wire-protocol literals stay invisible
to it: `anthropic-version` / `anthropic-beta` / `/v1/messages` / `api.anthropic.com` are lowercase,
and the adapter identifier `AnthropicWire` has no word boundary before `Wire`. See the gate script's
header for the rule and its non-coverage.

