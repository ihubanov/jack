# Jack — clean-room Rust rewrite of claude-local

**Status:** plan of record, 2026-09-30. Supersedes the `feat/rebrand-jack` WIP branch
(rebrand-in-place was considered and dropped as insufficient — see §1).
**Audience:** a fresh session that has never seen this work. Read this top to bottom,
then start at §8.

---

## 0. TL;DR / start here

We are replacing the current fork — a de-minified bundle of Anthropic's proprietary
Claude Code CLI ("claude-local", ~2192 TS/TSX files) — with a **clean-room Rust
implementation** called **Jack**, so the result can be genuinely open-sourced without
IP encumbrance, while gaining startup speed, a single static binary, native sandboxing,
and a provider-agnostic core.

**Decisions already made (do not relitigate):**

| Decision | Value |
|---|---|
| Path | Clean-room rewrite (not in-place rebrand, not building on another OSS base) |
| Language | **Rust** |
| Primary drivers | (1) legal / open-source freedom, (2) speed, (3) functionality & extensibility |
| Config dir | `.jack` / `~/.jack`, sockets under `/tmp/jack-<uid>`. **The code drifted from this** — `DEFAULT_CONFIG_DIR_NAME` is still `.claude-local` and the socket dir is still `/tmp/claude-local-<uid>`, which makes Jack share a config dir and a socket namespace with an unrelated installed tool. That is a collision, not only a name (#153). Legacy read-through is **dropped** with the env fallbacks |
| Env vars | `JACK_*` is the **only** supported surface; the `CLAUDE_*` / `ANTHROPIC_*` fallbacks are **removed** (operator ruling 2026-10-13). Exception, and it is not a fallback: the `anthropic-version` / `anthropic-beta` **HTTP headers** are the Messages API wire format and stay — see the DO-NOT-SCRUB list in #153 |
| Attribution | Keep upstream LICENSE/NOTICE — that is the **whole** attribution surface. Jack's user-facing text names **no** vendor and never calls itself a fork (operator ruling 2026-10-13, `docs/operator-decisions.md`; superseded the earlier "may say 'a fork of Claude Code'" permission, which had put a vendor name in line 1 of `--help`) |
| Naming | product "Jack", binary `jack`, package `@jack-ai-friend/cli` (per prior WIP) |
| **beast / beast-sage** | **CORE — not deferrable, not optional; ships in the public repo** (operator ruling 2026-10-12; the §9 open question is closed) |

**The first five tasks (see §8 for detail):**
1. Create the `dreamteam/jack` repo and stand up the **GitLab board** with the M0…M8
   milestones and labels (§10).
2. Run **M0 / Phase 0** (§7): produce the functional spec + golden wire fixtures.
3. Build the **walking skeleton** (§7 M1): a `jack` binary that completes one streamed
   turn against the local vLLM gateway through `ANTHROPIC_BASE_URL`, with one tool, and
   stand up the conformance harness (§6.4).
4. Stand up **GitLab CI** (§13) and install the **project plugin** (§12) — the plugin is what
   turns five sessions into a team that picks up its own work instead of being driven by hand.
5. **Fire the dev team** (§11) — Architect first, then the other four — once the board, CI,
   and plugin are in place.

### Two product properties (operator requirement, 2026-10-12)

First-class **product** requirements, not features to fold into a component row. Both are
**fork-original**: §2 governs the inherited swarm primitives underneath, not the properties built on
them (see §2 rules 8–9).

- **The free lead.** Jack's **main agent stays free** — it keeps an uninterrupted conversation with
  the user while it orchestrates a team of teammates working in the background. It dispatches, stays
  responsive, and folds in only what a teammate chooses to report; it never goes away to run the
  subtasks and never accumulates their transcripts. **This property is produced by a specific
  layer** — auto-dispatch, idle/liveness reaping, and self-prune, with the SAGE-backed bus/board —
  sitting on **inherited swarm primitives** (team-create, send-message, spawn, the in-process
  runner). The two are **separable**: keep the primitives and drop the layer, and **the lead is no
  longer free**. Re-deriving the swarm core *without* re-deriving the layer reproduces the
  primitives and loses the one property that matters. Requirement stated here; spec detail in #141
  (`docs/spec/agents/orchestration.md`).

- **Jack as a fleet runtime.** Jack is the **runtime for multi-session fleets**: a **conductor**
  session drives a workspace of **role-scoped** Jack sessions, **one per tab**. This is the pattern
  used to build Jack itself, **generalised** — the fleet is a product capability, not a side-effect
  of the dev setup. Its gaps are **tracked, not assumed**: **#140** (no reachable task channel) and
  **#142** (no `--name`, no `--add-dir`).

---

## 1. Why this, and why not the rebrand

The current tree is derived from Anthropic's proprietary CLI. In this fork it is a
**de-minified bundle**, not upstream source. Consequences:

- It cannot be honestly open-sourced — the derivation is the problem, not the strings.
- The rebrand branch (`feat/rebrand-jack`, one WIP commit `f40429e`) renamed strings and
  added `src/constants/product.ts`, but the code underneath is unchanged and still
  derived. It buys a *name*, not freedom or speed.
- Maintaining a decompiled bundle is expensive; every upstream-shaped bug is fought in
  minified-adjacent code.

The three drivers decide the rest:

- **Legal / open-source freedom** → clean-room. Reimplementation must be *behavior-derived*
  from specs and captured traffic, never translated from the bundle (§2).
- **Speed** → Rust, single static binary, tokio async, native sandbox instead of shell-outs.
- **Functionality & extensibility** → provider-agnostic core, MCP-native tools, a
  first-class provider-quirk layer (we already know vLLM streaming drops tool calls —
  that class of bug must be a supported adapter, not a hack), better subagent/team model.

**Non-goals (for now):** hunting the model-quality frontier; **replacing SAGE's own substrate**
(the consensus/ledger node itself — Jack *clients* SAGE; the beast-sage **layer** Jack ships is
core, see §0, and is a different thing from reimplementing the node); building a GUI app (the
web/herdr UIs stay as thin consumers of the core).

---

## 2. Clean-room discipline (read this twice)

This is the whole point. Getting it wrong means the rewrite is as encumbered as the fork.

**What this section binds, and what it does not.** It binds Jack's **wire and contract** surface
absolutely — the whole value of a wire format is that it *matches* (`/v1/messages`, SSE frames, the
MCP handshake, the tool-output shapes). It binds Jack's **own CLI / user-facing surface** only until
an **operator ruling to the contrary** is recorded — see rule 9. It never licenses a session to
diverge on its **own** judgement.

**Rules:**

1. **Spec, don't translate.** Reference material for implementers is *prose specifications,
   CLI help text, and captured wire/socket traffic* — never the fork's TS source. Do not
   read `src/` while writing Rust. If a behavior is unclear, probe the running binary and
   write down what it does; do not open the implementation.
2. **Two roles, separated.** "Spec writers" may run and observe the current CLI; they
   produce only behavioral documents and fixtures. "Implementers" write Rust from those
   documents and never read the fork source. Ideally different sessions/people; at minimum,
   strict separation and a provenance log.
3. **Black-box capture is the source of truth.** Drive the current claude-local against a
   local gateway and record: the exact HTTP request/response bytes (streaming SSE frames
   included), CLI `--help` output and exit codes, config files it writes, and unix-socket
   protocol traffic. These become the **golden fixtures** that the Rust build must satisfy.
4. **Provenance log.** `docs/provenance.md`: for each behavior, cite the *observation*
   that established it (a fixture, a help-text capture, a doc) — never a source file.
5. **Keep upstream attribution.** Retain the upstream LICENSE/NOTICE and a NOTICE line
   stating that Jack is a clean-room reimplementation of observed behavior of Anthropic's
   Claude Code CLI, containing no Anthropic source.
6. **The reference is a behavioral oracle, not a codebase.** Sessions **may RUN the pinned
   claude-local and observe/diff its behavior**; they must **not READ its files**. The
   `clean-room-guard` hook enforces exactly that split — it blocks reads of the reference tree
   (Read/Grep/Glob and source-reading shell commands) but **allows executing** the reference
   CLI (`run.sh`, `dist/cli.mjs`). The exact revision under test is pinned in
   **`reference.lock`**; fixtures are captured against that commit, and if claude-local
   advances, the fixtures must be **re-captured** before Jack is graded against it — that is
   what "stick to our current version, end to end" means concretely.
   *Why:* running a program and learning its behavior is free; reading its source and deriving
   from it is what would make Jack a derivative of Anthropic's code. Observe, don't read.
7. **Scope of "never read": the REFERENCE TREE, not every source anyone has seen.** Rule 6's
   "never READ its files" means the **claude-local reference tree** (the Anthropic fork's TS
   source; the `clean-room-guard` blocks it). It does **not** forbid reading a **third-party
   project's public source in order to interoperate with that third party**. Concretely: **SAGE**
   is a separate project (`l33tdawg/sage`, §7), *not* the reference — reading its public server
   source to speak its wire is **allowed** and does not touch the claim "Jack contains no
   Anthropic source". The duties that *do* apply to third-party source: (a) a provenance row
   resting on it must **say so** — "learned the protocol from <project>'s public source", **never**
   recorded as an observation of the reference; and (b) **learn the protocol, don't copy the
   code** — copying engages that project's licence. *Why:* the strict reading ("never read any
   source whose behaviour you reproduce") would forbid interoperating with any documented service
   whose source anyone had seen, stranding the beast layer and the embedder for **no legal gain** —
   the rule exists to keep Jack free of *Anthropic's* code, not to mandate universal
   source-blindness.
8. **§2 does NOT apply to beast / beast-sage — and "not observed" is not a reason to leave it
   unimplemented.** This whole section governs how Jack reproduces the *reference's* behaviour:
   observe it, then build it, never read its source. beast / beast-sage is **not a reimplementation
   of anything** — it is the operator's own advancement built over Claude Code, with **no reference
   to observe**. So for that layer alone: extending it is **unconstrained by §2**, and "we did not
   observe it" is **not available** as a reason to leave any part of it unimplemented (operator
   ruling 2026-10-12). The §2 inversion still pending for *user-facing* behaviour (#134) is a
   separate question and does not gate beast work. **The exemption covers ONLY the original layer:
   do not invent *reference* behaviour under cover of it** — the wire, CLI, TUI, and MCP behaviour
   remain fully governed by §2. Today's evidence (50 sites where "not observed" quietly became "not
   implemented") is exactly the conflation this rule forbids.
9. **Jack's OWN surface may diverge from the reference — by recorded operator ruling only.** This
   section is about reproducing the *reference's* behaviour. It binds Jack absolutely on the **wire
   formats, protocol shapes, and tool-output contracts** — the things whose value is that they match.
   It does **not** bind Jack's **own CLI / UX surface**: where a reference behaviour is an artefact of
   *its* branding or *its* UX choices, Jack's surface may be Jack's — **but only by an operator
   ruling recorded in `docs/operator-decisions.md`**, with the affected conformance fixture updated
   and a note saying why. **A session may NOT diverge on its own judgement**: "I think this should be
   different" is not a ruling, and a divergence with no entry in the register is a **defect**, not a
   decision. First instance: `--dangerously-skip-permissions` → `--no-guardrails` (#143); the
   register is `docs/operator-decisions.md`. *Why:* the fixtures record what the **reference** does —
   they are not a promise that Jack must do the same on its own surface — but the register is what
   keeps "Jack's surface should be Jack's" from becoming "every session does whatever it likes".

> Legal caution, stated plainly: this is engineering guidance, not legal advice. If the
> project's release posture matters commercially, have counsel review the provenance
> process *before* publishing.

---

## 3. What claude-local does today (the surface to reproduce)

This is a **seed map** — Phase 0 (§7) produces the exhaustive, verified version.

**Subsystems, and whether they are table-stakes or "crown jewels":**

| Subsystem | What it is | Class |
|---|---|---|
| TUI | Interactive terminal UI (React+Ink today) — input, streaming render, diffs, dialogs | Table-stakes, high-effort |
| Agent loop | Prompt → model stream → tool calls → results → repeat; stop conditions | Table-stakes |
| Tool runtime | Bash, Read, Write, Edit, Grep, Glob, WebFetch, Task/subagent, Todo, etc. | Table-stakes |
| Permissions & sandbox | allow/deny/ask, workspace trust, dangerous-pattern detection, sandboxed exec | Table-stakes |
| Model client | Streaming client speaking the **Anthropic Messages** wire format to a local gateway | Table-stakes |
| MCP client | stdio/SSE/HTTP transports; tool + resource discovery | Table-stakes |
| Config & env | `CLAUDE_CONFIG_DIR`-style resolution, settings layers, `.env` profiles | Table-stakes |
| Sessions | Transcript persistence (JSONL), resume/continue, history | Table-stakes |
| Hooks | Lifecycle event hooks (command/prompt/agent/http) — used heavily by beast/beast-sage | Important |
| Skills | Markdown-defined, progressive-disclosure capabilities | Important |
| Subagents / teams | The **swarm primitives** (spawn, teammate bus, SendMessage) — the *property* built on them, **the free lead**, is a first-class product requirement (§0; spec #141) | Important (primitives) / **Crown jewel (the property)** |
| Peering | Cross-session messaging over unix domain sockets | **Crown jewel** |
| herdr | Pane-socket UI stream (`herdr-agent-stream/1`) → web chat | **Crown jewel** |
| beast / beast-sage | Behavioral harness + SAGE-backed learning layer (recall, fitness, curator) | **Crown jewel** |
| Bridges | Vision (image→caption) and document (PDF→text) bridges for text-only models | **Crown jewel** |
| Egress guard | Local-only guard blocking anthropic.com/statsig/sentry | Crown jewel (keep) |

**The crown jewels are Jack's reason to exist** — reproduce them faithfully and early in
the plan. The table-stakes are large but well-trodden; do not over-invest in parity before
the crown jewels have a home.

**Known behavioral landmines to encode as requirements (not bugs to rediscover):**
- vLLM streaming can return `end_turn` + text with **no tool_use**, while non-streaming
  returns the tool call for a byte-identical request (worst on empty-`{}`-arg tools).
  Jack needs a **provider-quirk adapter layer** and a `--no-stream` escape hatch.
- The model sometimes **narrates an action and stops** without calling the tool — needs a
  Stop-gate check, not a second model call.
- Underscore-prefixed shell functions are dropped in some snapshot paths (bash tool).

---

## 4. Fixed contracts (cannot change)

Any implementation must honor these or it stops being a drop-in replacement:

1. **Anthropic Messages wire format.** Local gateways (vLLM/OpenAI-compat shims) expose this
   shape; that's why `ANTHROPIC_BASE_URL` works today. Jack must speak it *and* offer a
   native provider layer beneath it (§5).
2. **MCP** as the extension boundary for tools/resources (so existing servers keep working).
3. **Unix-socket protocols**: the peering frame format and the `herdr-agent-stream/1` pane
   protocol — so existing peers and the herdr-web renderer interoperate.
4. **Config & environment surface**: `JACK_*` with `CLAUDE_CONFIG_DIR` / `CLAUDE_*` /
   `ANTHROPIC_*` fallbacks; config dir `.jack` with read-through of `.claude-local`/`.claude`.
5. **CLI UX expectations**: `jack` with the familiar flags (`-p/--print`,
   `--output-format stream-json`, `--resume`, `--settings`, `--mcp-config`, `--append-system-prompt-file`, …).

---

## 5. Target architecture (Rust)

A Cargo **workspace**; one binary, no runtime dependency.

```
jack/
  crates/
    jack-cli        # arg parsing, wiring, entrypoint -> `jack`
    jack-core       # agent loop, turn engine, stop conditions, context assembly
    jack-provider   # Provider trait + adapters (anthropic-wire, openai-compat) + quirks
    jack-tools      # Tool trait + built-ins (bash, fs, grep, glob, webfetch, task…)
    jack-perm       # permission model, workspace trust, dangerous patterns
    jack-sandbox    # native sandbox (Linux namespaces + landlock + seccomp)
    jack-mcp        # MCP client (stdio/sse/http), discovery, tool/resource bridge
    jack-config     # config-dir/env resolution, layered settings, .env profiles
    jack-session    # transcripts (JSONL), resume, history, project store
    jack-hooks      # hook bus (command/prompt/agent/http)
    jack-skills     # markdown skill loader, progressive disclosure
    jack-agents     # subagents, teams, teammate bus, SendMessage
    jack-peer       # unix-socket peering protocol (wire-compatible)
    jack-herdr      # pane socket protocol + web stream
    jack-bridge     # vision + document bridges
    jack-beast      # behavioral harness + SAGE client (crown jewels)
    jack-tui        # ratatui UI (a consumer of jack-core, not its owner)
  docs/spec/        # Phase 0 output: behavioral specs
  conformance/      # golden fixtures + the harness that replays them
```

**Core abstractions (the seams that make extensibility real):**

- `trait Provider` — `stream(request) -> impl Stream<Item = Event>`; adapters normalize
  wire formats; a `Quirks` descriptor per adapter (e.g. `no_stream_toolcalls`).
- `trait Tool` — name, schema, `call(input, ctx) -> Outcome`; every built-in *and* every
  MCP tool is the same shape, so subagents/MCP/built-ins compose uniformly.
- `HookBus` — typed events; fail-open; the beast layer plugs in here.
- `SessionStore` — append-only transcripts; resume by id; the project/session dir layout.
- `Ui` trait — jack-tui implements it; so could a headless or herdr renderer, without
  jack-core knowing which.

**Non-functional targets (measurable, from driver #2):**
- cold start < 20 ms to first prompt (vs Node's hundreds of ms);
- idle RSS < 30 MB;
- tool spawn latency dominated by the tool, not the harness;
- single ~10–20 MB static binary, no interpreter on the host.

---

## 6. Technology choices

### 6.1 Core crates
| Need | Choice | Note |
|---|---|---|
| Async runtime | `tokio` | streaming, processes, sockets |
| TUI | `ratatui` + `crossterm` | mature; different dev model from Ink |
| JSON | `serde` / `serde_json` (with `json5` for configs) | |
| HTTP + SSE | `reqwest` + `rustls` + `eventsource-stream` | streaming tool-call frames |
| CLI args | `clap` (derive) | parity with expected flags |
| Logging | `tracing` + `tracing-subscriber` | structured, spans for turns |
| Unix sockets | `tokio::net::UnixListener` (+ `interprocess` if cross-platform) | peering/herdr |
| PTY | `portable-pty` / `nix::pty` | bash tool, herdr panes |
| Sandbox | `nix` (namespaces) + `landlock` + `seccompiler` | unprivileged file+syscall restriction |
| Search | `grep`-family crates (`grep`, `ignore`, `globset`) | **ripgrep's own libs — native, no vendored binary** |
| Diff/patch | `similar` / `diffy` | Edit tool semantics |
| File watch | `notify` | skills/config hot-reload |
| MCP | `rmcp` (official Rust SDK) | see risk below |
| Build stamp | `build.rs` | version/`+g<sha>` stamping parity |

### 6.2 Distribution
`cargo build --release` → static binary; `cargo-dist` (or `cargo-binstall`) for
installers; keep the existing GitLab-CI artifact flow (generic package `jack-<tag>-linux-x64.tar.gz`).

### 6.3 Rust-specific risks (mitigations baked into the plan)
- **TUI parity** is the single biggest effort. Mitigate: a `Ui` trait + a headless mode so
  core/tools/testability never wait on TUI; build the real TUI incrementally behind the trait.
- **MCP Rust SDK maturity** (`rmcp` is young). Mitigate: pin a version, keep the MCP client
  behind `jack-mcp`'s own trait so we can swap to a hand-rolled client if it stalls.
- **Sandbox portability**: Landlock/seccomp are Linux-only. Target Linux first (the current
  deployment is Linux); abstract the sandbox trait for future macOS/Windows backends.
- **Scope**: a harness this size is months. Mitigate by the milestone ordering in §7 —
  crown jewels and a runnable skeleton land early; parity polish lands late.

### 6.4 Conformance harness (build in M1, use forever)
A `conformance/` runner that replays captured fixtures against the Rust binary:
- HTTP: recorded gateway request/response streams → assert byte/shape equivalence.
- CLI: recorded `--help`/flags/exit codes → assert parity.
- Sockets: recorded peering/herdr frames → assert wire compatibility.
- Tool: recorded tool invocations + expected effects → assert behavior.
This is *also* the clean-room evidence trail (§2 rule 4).

#### 6.4.1 What makes a gate a gate — it must be shown to FAIL
A check that has only ever been seen to *pass* is not a gate; it is a claim. Three vacuous passes in
one night proved it: an M5 report scored **parity over a zero-byte capture**; the same report was
**hand-writable to green**; and an M7 gate check **matched its own probe**. None could fail, so none
was evidence.

**Rule.** Every gate carries a **demonstrated negative control** — a `--self-test` (or planted input)
that makes it exit non-zero on a real defect, committed and run in CI. Two mandatory properties:

1. **the gate can be shown to FAIL** — a planted bad row/byte/version is rejected (non-zero exit); and
2. the recorded verdict is **generated and drift-checked** — it cannot be hand-edited to green
   (the `m5-report` / `ip-provenance-report` shape).

The gates that hold here hold for exactly that reason: the #98 IP gate (a planted reference-source row
exits non-zero) and the M6 peer gate (a mutated nonce / drifted reference version is rejected). **A
green result is only meaningful once the red is reachable.**

---

## 7. Phased plan

Each milestone: **Goal → Deliverable → Acceptance**. Do not start a milestone before the
previous one's acceptance passes (except where marked parallelizable).

### M0 — Phase 0: functional spec + fixtures
- **Goal:** the clean-room reference material exists and is honest.
- **Deliverable:** `docs/spec/*.md` covering commands/flags, tools + schemas, permission
  model, config/env resolution, session layout, hook events, socket protocols, crown-jewel
  behaviors; plus `conformance/fixtures/*` captured from the running current CLI; plus the
  **project-plugin skeleton** wired project-wide (§12) and a **green GitLab pipeline** (§13).
- **Acceptance:** a spec writer and an implementer independently agree a fixture means the
  same thing; every §3 row has either a spec page or an explicit "not reproduced" decision.

### M1 — Walking skeleton (the "hello, Jack" moment)
- **Goal:** prove the whole spine end-to-end, thin.
- **Deliverable:** `jack` binary → clap args → `jack-provider` streams one turn from the
  local gateway (`ANTHROPIC_BASE_URL`) → one `Bash` tool → a minimal ratatui prompt loop.
- **Acceptance:** `jack -p "!echo hi"`-style single turn completes against the real local
  endpoint; the conformance HTTP fixture replays faithfully; cold start < 20 ms.
- **Parallelizable:** sandbox spike and config/env resolution can proceed alongside.

### M2 — Tool runtime + permissions
- **Deliverable:** `jack-tools` built-ins (Read/Write/Edit/Grep/Glob/WebFetch/Bash/Todo)
  behind the `Tool` trait; `jack-perm` (allow/deny/ask, workspace trust, dangerous patterns);
  `jack-sandbox` v1.
- **Acceptance:** tool fixtures pass; a denied action is denied with the same user-visible
  outcome as today; sandboxed bash cannot escape its declared roots.

### M3 — MCP client + config/env
- **Deliverable:** `jack-mcp` (stdio first, then SSE/HTTP); MCP tools/resources as `Tool`s;
  `jack-config` with `.jack`/`~/.jack` + legacy read-through and `JACK_*`/`CLAUDE_*`/`ANTHROPIC_*`
  precedence.
- **Acceptance:** an existing MCP server (e.g. `claude-code-explorer`) works unmodified;
  a legacy `~/.claude-local/settings.json` is read correctly.

### M4 — Sessions, hooks, skills, subagents
- **Deliverable:** `jack-session` (JSONL transcripts, `--resume`, project store),
  `jack-hooks` bus, `jack-skills` loader, `jack-agents` (subagent spawn + team bus).
- **Acceptance:** resume a captured session transcript; a hook fires on the same event with
  the same payload today's beast layer expects; a skill loads with progressive disclosure.

### M5 — TUI parity
- **Deliverable:** `jack-tui` — streaming render, diffs, permission dialogs, model picker,
  status line, the familiar keybindings.
- **Acceptance:** side-by-side usability pass against current claude-local on a scripted
  session; no core feature requires the old binary.

### M6 — Peering, teams, herdr
- **Deliverable:** `jack-peer` (wire-compatible unix-socket messaging), team addressing,
  `jack-herdr` pane protocol + web stream.
- **Acceptance:** a Jack session and a current claude-local session exchange peer messages;
  herdr-web renders a Jack pane over the stream.

### M7 — Crown jewels: beast / beast-sage / bridges
- **Deliverable:** `jack-beast` (behavioral harness + SAGE client: recall/record, fitness,
  curator) and `jack-bridge` (vision/document bridges) wired through `jack-hooks`.
- **Acceptance:** SAGE recall/record works against the live node; the vision bridge strips
  images at the send site for text-only models; the egress guard blocks anthropic.com etc.

### M8 — Packaging, release, open-source hygiene
- **Deliverable:** static binary + installers; GitLab artifact pipeline; a fresh public repo
  with LICENSE (MIT/Apache-2.0 dual), NOTICE, provenance log, CONTRIBUTING.
- **Acceptance:** a clean machine installs and runs Jack from one artifact; a license/IP
  review of `docs/provenance.md` passes.

### Standing — lane substitution (dogfood, #231)

Runs **beside** the milestone order above, not after it. The operator lifted #231's gate on
2026-10-28: Jack instances replace claude-local dev lanes one at a time so the work is
observable and the gaps get fixed from real use. Tracked on #231 (label `dogfood`); this is
not a milestone and gates nothing.

| Step | Lane | Starts when | Done when |
|---|---|---|---|
| J1 | `jack-trial` (Jack) on a real dev issue | live 2026-10-28 (#354) | its first MR merges green |
| J2 | Jack replaces the **tools** lane | J1 green **and** !842/!846 land | two MRs landed |
| J3 | Jack replaces **core** or **spec** | J1 and J2 have two MRs each | two MRs landed |
| last | architect stays claude-local | — | a Jack lane has run the merge train for a day under supervision |

Rules that make it safe:

- **Dogfood-labelled issues are normal work.** Take them in the train like any other issue;
  the label only says who worked it.
- A Jack lane gets its own branch (`jack-trial/<issue>-<slug>`), one MR titled
  `Relates to #N: …`, its commits co-authored by Jack, and the `by-jack` label. The
  architect reviews and merges — a Jack lane never self-merges.
- Whatever queue is carved out for a new lane is **announced to the lane being replaced**;
  #354 was taken off the tools queue before that lane was told, and it cost a round trip.
- Jack lanes run the newest green main bundle; upgrade between turns, never mid-turn.
- Every problem a Jack lane hits is filed as its own issue (label `dogfood`, observable
  behaviour only) and linked to #231 — that is the point of the exercise.
- The architect is last: the merge train stays claude-local until a Jack lane has shown it
  can run it.

---

## 8. First three tasks (what a fresh session does, in order)

1. **Read** this file and `CLAUDE.md`. Then confirm with the user whether the rewrite repo
   is a **new repository** (`jack`) or a subtree of this one (see §9, open decision #1).
2. **Execute M0.** Systematically capture the current system's behavior into `docs/spec/`
   and `conformance/fixtures/`. Probe the *running* binary — never read `src/` to write the
   spec (see §2). Deliver the spec pages + fixtures and a list of anything that cannot be
   reproduced.
3. **Build the M1 walking skeleton** against the local gateway, and stand up the conformance
   runner. Report the cold-start and RSS numbers against the §5 targets.

---

## 9. Open decisions (need the user before/at M0)

1. ~~**Home for the new code:**~~ **RESOLVED — a new repo `dreamteam/jack` on the existing
   dreamteam GitLab** (see §10). Keeps the clean-room tree's history separate from the fork.
2. **License** for the published project: dual MIT/Apache-2.0 (Rust convention) is my
   default — confirm.
3. ~~**How much of SAGE/beast is in scope for v1** vs deferred~~ — **RESOLVED 2026-10-12:
   beast / beast-sage is CORE.** Not deferrable, not optional, **in v1** (not "v2"). It is the only
   part of Jack that is original work rather than a reimplementation, and it is **exempt from §2**
   (see §2 rule 8). Operator ruling; full text in `docs/operator-decisions.md`.
4. **Platform scope:** Linux-only for v1 (matches today's deployment), or invest in macOS/
   Windows sandbox backends now?
5. **Who are the "two roles"** in practice — one model, two sessions? a human reviewer?
   This affects how strictly clean-room separation can be enforced.

---

## 10. Execution model — GitLab is the source of truth

The work is executed by a fleet of claude-local sessions (see §11). Their coordination
surface is **the existing dreamteam GitLab** — not this repo, not chat.

**Repo:** a **new** repo, `dreamteam/jack`, on the existing GitLab instance (this resolves
§9 decision 1). The claude-local repo stays as reference material only; the clean-room tree
never shares history with the fork's provenance.

**CE constraints (the instance is GitLab CE):** no **Epics** (Premium-only). So the plan
lives in **Milestones + labels + issue boards**:

- **Milestones = the plan phases** — one per `M0 … M8`.
- **Labels** (prefix schema, grouped by colour family):
  - `type::` — `spec` · `feature` · `infra` · `spike` · `test` · `docs` · `release`
  - `area::` — `core` · `provider` · `tools` · `perm` · `sandbox` · `mcp` · `config` ·
    `session` · `hooks` · `skills` · `agents` · `peer` · `herdr` · `bridge` · `beast` · `tui` · `ci`
  - `state::` — `needs-spec` · `ready` · `in-progress` · `in-review` · `blocked` · `done`
  - `clean-room::ok` — **required before any implementation issue may start.** It means the
    issue cites *only* a spec page + a fixture, never fork source.
- **Board columns** (GitLab issue board, one board, milestone-filtered):
  `Triage → Needs-spec → Ready → In-progress → In-review → Done`, plus a persistent **Blocked** lane.

**Definition of Ready** (an issue leaves `needs-spec` only when): acceptance criteria are
written; the `docs/spec/` page and `conformance/fixtures/…` it must satisfy are linked; an
owning role is assigned.
**Definition of Done**: acceptance met; conformance suite green in CI; MR reviewed by ≥1
other role; a provenance line appended to `docs/provenance.md`; the issue is closed **by the
Architect only** (never self-closed).

**Issue template** (every `type::feature` / `type::infra`):

```markdown
## Goal
## Deliverable (crates / files)
## Acceptance criteria
## Spec page:   docs/spec/…
## Fixture:     conformance/fixtures/…
## Blocked by:  #…
## Role:        role/<name>
```

**CI / MR flow:** each session works in its **own git worktree**, pushes a branch, and opens
an MR. The existing `claude-local-runner` executes the conformance suite + `cargo test` +
lint. (The GitLab PAT has no repo-files API scope — push branches; do not commit to `main`
directly.)

**MR ↔ issue linking (required):** reference an issue in an MR description as
**`Relates to #N`** — **never** `Closes #N` (nor `Fixes`/`Resolves`). GitLab auto-closes the
issue on merge for those keywords, which bypasses the Architect-only closure rule (DoD above)
and can mark done a criterion that is unmet. Linking is informational; the **Architect**
closes the issue, and only when the artifact proves the DoD. Note: GitLab's closing pattern is
**case-insensitive and matches anywhere**, so even prose like "…and this closes #78" triggers it —
never write a closing verb next to an issue reference, in a description, a commit, or a merge
message.

**Redaction must not remove function (required).** When a published-surface redaction replaces a
baked-in value with an environment variable, the value is now **externalised** and *someone must
supply it to every consumer*. For each such value: **name the consumers and prove each still
runs** before the redaction lands. A redaction that is correct about the *leak* but silent about
the *dependency* turns a working mechanism into a dead one that still reports success — the MR
reconciler went "0 armed" over a live API this way (#106), and the API token returned `""` for
every caller. Supply the variable at every entry point (the session launcher `run.sh`, CI, the
cron), and make the tool **refuse a placeholder loudly** rather than fall back to it.

**This binds the MERGE COMMIT, not just the description.** GitLab evaluates the closing keywords
against the **merge-commit message** — which it generates from the MR — so a `Closes`/`Fixes`/
`Resolves #N` that reaches the merge commit auto-closes the issue **even when the description
correctly said `Relates to`**. The rule as first written was being followed and defeated at the same
time: issue #78 was auto-closed this way. Concretely: before merging, read the **generated
merge-commit text** (and any custom merge-commit template in project settings) and confirm it
carries no closing keyword; if it does, merge with a hand-set merge message instead. The check is on
the bytes GitLab will evaluate, not on the field you typed.

---

## 11. The dev team — sessions, roles, and how they talk

**Eight roles. Launch five now; phase in three at the marked milestones.** Each role is a
**separate claude-local session**: its own process, its own git worktree, its own SAGE identity.

| # | Session name | Role | Owns (crates / areas) | Fires |
|---|---|---|---|---|
| 0 | `jack-architect` | **Architect / Coordinator** | plan, board, repo skeleton, CI, integration, reviews, milestone gates | **now** |
| 1 | `jack-spec` | **Spec & Conformance** | `docs/spec/`, `conformance/` fixtures + runner, `docs/provenance.md` | **now** (drives M0) |
| 2 | `jack-core` | **Core & Provider** | `jack-core`, `jack-provider`, provider-quirk adapters | **now** |
| 3 | `jack-tools` | **Tools · Permissions · Sandbox** | `jack-tools`, `jack-perm`, `jack-sandbox` | **now** |
| 4 | `jack-tui` | **TUI** | `jack-tui` | **now** |
| 5 | `jack-mcp` | **MCP · Config · Sessions** | `jack-mcp`, `jack-config`, `jack-session`, `jack-hooks` | M2 |
| 6 | `jack-qa` | **QA · Parity · Integration** | side-by-side parity, bug triage, release smoke | M5 |
| 7 | `jack-crown` | **Crown Jewels** | `jack-peer`, `jack-herdr`, `jack-beast`, `jack-bridge` | M6 |

**Naming rules:** each name is a lowercase kebab slug `jack-<role>` and is used **everywhere
it must be unambiguous** — the SAGE principal slug (bus identity), the peer address on the
local socket, the git worktree directory (`/worktrees/jack-architect`), and the branch prefix
(`jack-core/123-…`). Because the plugin's role-agents (§12) carry the **same names**, a
subagent a session spawns shares its session's identity — so `who is who` is never ambiguous
on the bus. A session signs every bus message with its principal, and the Architect broadcasts
a roster on `jack.plan` at launch.

**Never sit on a `wt/` legacy branch (required).** A session must work on a **feature branch
under its own identity** (`jack-core/123-…`), never on the old `wt/<role>` branch. `wt/*` is a
pre-fleet convention that is hundreds of commits behind the default branch — editing there
produces a merge that silently reverts main (it destroyed a commit once), and unlanded work on it
is invisible. The launcher **refuses to start a session whose worktree is checked out on a `wt/`
branch** (see `run-jack-session.sh`); if you find yourself there, branch off the default branch
first. Related: an **unpushed** commit is not landed work — push to your own branch and open an
MR; three sessions sat on unlanded work in one sweep.

**Bus topics ↔ sessions:** everyone subscribes to `jack.plan` and `jack.integration`; the
Architect owns `jack.blocked` triage; review requests go to `jack.review` and are picked up by
the role that owns the crate under review.

**Parallelism — never serialize on a non-blocking task.** The team runs *concurrently*, and the
default failure mode is sessions waiting on each other. Rules (also shipped as the plugin's
`/parallel-work` skill):
- **Contract-first.** Before dependent crates are built in parallel, the owning role publishes
  the trait/interface (`Provider`, `Tool`, `Ui`, `SessionStore`) as a small PR; everyone codes
  against it.
- **Stub over wait.** Need a function another crate hasn't written? Code against the trait with
  a local stub — never idle.
- **`Blocked by:` means truly blocked** (a dependency that does not exist yet). "That session is
  busy" is **not** a blocker.
- **The bus is async, not RPC.** Post to `jack.plan` / `jack.review` / `jack.blocked` and *keep
  working*; never send-and-block.
- **Worktree isolation** means zero file-level contention; the Architect resolves merges.
- **`/next` pulls only `state::ready`** issues — things startable *now*.
- **M0 (spec) goes wide first** so many crates can start behind interfaces at once; the
  Architect serializes only what genuinely must be serial.

**Per-role charter (owns → delivers → definition of done):**

- **Architect** — the only role that *assigns* work and *closes* issues/milestones. Owns the
  repo, CI, and the board's honesty. → reviews every MR; keeps the board current. **DoD:**
  the milestone's acceptance criteria are green and verified, not claimed.
- **Spec & Conformance** — probes the **running** current CLI (never reads `src/`) and turns
  behavior into `docs/spec/` pages + golden fixtures; owns the conformance runner and the
  provenance log. → the M0 deliverable. **DoD:** every §3 subsystem has a spec page or an
  explicit "not reproduced" decision.
- **Core & Provider** — the agent loop, streaming, and the provider-quirk layer (vLLM
  no-tool-use-in-stream, narrate-and-stop, etc.). → M1 skeleton. **DoD:** one turn streams
  against the local gateway; the conformance HTTP fixture replays faithfully.
- **Tools · Permissions · Sandbox** — the `Tool` trait + built-ins, the permission model,
  the native Linux sandbox. → M2. **DoD:** tool fixtures pass; a denied action is denied with
  the same user-visible outcome as today; a sandbox-escape test fails to escape.
- **TUI** — ratatui behind the `Ui` trait; **headless mode first** so the core is never
  blocked on the UI. → M1 shell, M5 parity. **DoD:** side-by-side usability pass vs current.
- **MCP · Config · Sessions** — MCP client, config/env resolution with legacy read-through,
  JSONL sessions/resume, hook bus. → M3–M4. **DoD:** an existing MCP server runs unmodified;
  a legacy `~/.claude-local/settings.json` is read correctly.
- **QA · Parity · Integration** — adversarial testing against the current binary, bug triage,
  release smoke. → M5–M8. **DoD:** the parity matrix is green; no P0 open at a release gate.
- **Crown Jewels** — wire-compatible peering, herdr stream, beast/SAGE, bridges. → M6–M7.
  **DoD:** a Jack session and a claude-local session exchange peer messages; herdr-web renders
  a Jack pane.

**How they talk — the SAGE message bus:**

- Each session registers its **own SAGE principal**; the bus is the auditable
  inbox/outbox/pipe. Enable with `BEAST_SAGE_MSG_BUS=1`.
- **Topics:** `jack.plan` (Architect broadcasts — new spec pages, priority shifts),
  `jack.review` (review requests), `jack.blocked` (escalations), `jack.integration`
  (cross-crate breakage), plus direct role→role messages.
- **Message types:** `claim` (issue #N), `handoff`, `review-request`, `blocked`, `question`,
  `done` (with the evidence link).
- **Working agreements:** one issue = one owner; **claim on the bus before starting**; PR-only
  merges; every PR links its spec page + fixture; **implementers never read `src/`**;
  blocked >30 min → post to `jack.blocked`; only the Architect closes.
- **Known caveat (real):** per-agent SAGE identities are subject to the **operator approval
  gate** (app-v23 `pending_review`, an operator/dashboard action). Until an identity is
  approved, delivery **falls through to local** (peering / `SendMessage`). So step 0 of the
  launch is: register every identity and request approval; treat the local peering bus as the
  fallback transport meanwhile.

**How they're fired:** each session = `run.sh --beast-sage` in its **own worktree**, with
`BEAST_SAGE_MSG_BUS=1` and its identity env set. Start the **Architect first** — it opens the
board and seeds the M0 issues — then fire the other four. All of them get their roles,
workflows, and guards from the **project plugin** (§12).

---

## 12. The project plugin — the autonomy harness

Every team session runs *inside the jack repo*, so a **project-scoped claude-local plugin**
equips all of them at once with the roles, workflows, and machine-enforced guards that let the
plan run end-to-end with minimal human input. This is the difference between "five sessions I
have to babysit" and "a team that picks up its own work."

**Install — project-wide.** It lives under `.claude-local/` (claude-local loads project config
from `.claude-local/`, never `.claude/`) and is enabled in `.claude-local/settings.json`, so
**any** session started in the repo gets it automatically — no per-session setup.

```
.claude-local/
  settings.json                     # enables the jack-dev plugin project-wide
  plugins/jack-dev/
    .claude-plugin/plugin.json      # manifest
    agents/                         # the §11 roles, one file each (tool allowlists baked in)
      architect.md  spec-writer.md  core-dev.md  tools-dev.md
      tui-dev.md    mcp-dev.md      qa.md        crown-jewels.md
    commands/    next.md  claim.md  work-issue.md  standup.md  gate.md
    skills/
      next/SKILL.md              # pick the top Ready issue in your area and begin
      work-issue/SKILL.md        # claim -> spec -> implement -> conformance -> MR
      write-spec/SKILL.md        # probe the RUNNING reference CLI -> docs/spec page
      capture-fixture/SKILL.md   # record wire / CLI / socket behavior -> conformance/fixtures
      clean-room-check/SKILL.md  # audit a diff for source-citation + provenance violations
      milestone-gate/SKILL.md    # run acceptance, close the milestone (architect only)
    hooks/
      hooks.json
      clean-room-guard.sh        # PreToolUse (Read/Grep/Glob/Bash): deny the reference tree
      main-protect.sh            # PreToolUse (Bash): block commit/push to main
      pr-citation.sh             # verify spec + fixture cited before an MR
      claim-check.sh             # block work on an issue not claimed on the bus
      provenance-remind.sh       # PostToolUse: nudge the provenance log
    tasks/                       # scheduled (cron) helpers
      board-sync.sh  ci-watch.sh  standup.sh
```

**The "tricks" — what makes it autonomous:**

- **`clean-room-guard`** — a PreToolUse hook that *denies* read access to the claude-local
  source tree from any session in the jack repo. This turns §2 from discipline into a
  machine guarantee: implementers physically cannot read the fork source. The running
  reference **binary** stays allowed (spec writers probe it).
- **`/next`** — a worker session's first move: read the board for the top `state::ready` issue
  in its `area::`, claim it on the SAGE bus, load its spec + fixture, begin.
- **Board↔bus bridge** — hooks keep GitLab and the SAGE bus in sync (`claim` -> label
  `state::in-progress`; MR opened -> `state::in-review`; merged -> `state::done`).
- **Scheduled tasks** — `standup` and `ci-watch` post a roll-up to `jack.plan` and surface red
  CI, so the Architect never has to poll the board by hand.
- **`/gate`** — the Architect's milestone gate: run acceptance (conformance green), then close.
  The only path to `state::done`.

**Built as work, not before it:** the plugin *skeleton* (manifest, settings wiring, the
`clean-room-guard` + `main-protect` hooks, `/next` and `/work-issue`) is an **M0/M1
deliverable** — it's what makes the team autonomous, so it ships early. Each role's agent file
and its role-specific skills are added as that role fires (MCP-dev's skills at M2, crown-jewels'
at M6, and so on).

---

## 13. CI/CD — build on GitLab, not the laptop

**Principle: the laptop is a thin client.** Compiles, tests, conformance, release builds, and
packaging all run on **GitLab runners**. Developers run at most `cargo check` / `cargo clippy`
for fast feedback; anything *authoritative* is CI. Slow, CPU-heavy work never lands on a local
machine, and "green" means something verifiable.

**Definition of a gate (required) — it does not count until someone has watched it FAIL.** A
check is a gate only if its **negative control is demonstrated**: a reviewer must have seen it go
**red** on a case that deserves red. A gate written by the implementer and validated only on its
happy path is a screenshot, not evidence. Three times in one night a "green" gate was vacuous — M5
scored 23 PARITY against a zero-byte capture; the M7 crown-jewels check 2 returned **PASS** on a
run where the assistant answered `NOTHING` (it matched the probe the gate itself put in the
prompt); the M6 harness scored an empty frame as parity. Every gate that *held* had a demonstrated
negative: the IP scan's **planted reference-source row** exits non-zero; the M6 peer gate
**rejects a mutated nonce**; the M8 clean-container gate **fails on a zero-byte artifact and on a
toolchain-present run**. So each gate ships a `--self-test` (or equivalent) that **executes the
negative and exits non-zero**, CI runs it, and the closure note **names the negative it was watched
to fail on**. "It passed" is not a gate; "I watched it fail on X" is.

**Definition of a closure (required) — a closure is a BEHAVIOUR claim, not a presence claim.** The
closure-side twin of the gate rule: an issue does not close because the **code exists**, a MR
merged, or a file is on the default branch — it closes when the **behaviour the issue promised** has
been observed. `captured ≠ wired`: #108 was closed because `sage_recall` existed, then reopened
because `--sage-recall` still reported the wire was never captured; #97 was closed on a PASS from a
tree the later redaction made stale. Before closing, **run the thing**: the binary, the gate, the
installer — and state in the note **which tree and which path** the verdict came from. "The code is
there" is not a closure; "I ran it and it did X on tree Y" is.

**MSRV evidence (required).** The evidence for a `rust-version` claim is a **build on that declared
toolchain** — a green pipeline is not it, because CI's image is *newer* than the floor the claim is
about (#111: the declared 1.75/1.87 floor, while CI runs 1.98). Two consequences: (a) **no
`rust-version` number may exceed the OLDEST toolchain anyone has actually built** — declaring 1.75
while testing only 1.87 re-creates the same defect one version down; and (b) the durable guard is a
**CI job that builds BOTH the default and the `live-transport` feature sets on the declared floor**,
because no job currently builds with the floor at all — which is why an MSRV break survived until
someone tried to run the binary. The *declared* floor is operator-reserved; what the fleet owes is
the build that proves whatever it says.

**Runner (provisioned).** A **group runner** `jack-group-runner` (id 4) is registered on the
GitLab host `kai-v2` and runs as the container `jack-runner` on the `services_web` network, with
the docker executor (image `rust:1-bookworm`). Facts learned the hard way — keep them:
- **Register against the internal URL `http://gitlab/`** (the docker-network name), **not** the
  public `<internal-gitlab-host>`. The public hostname resolves to Cloudflare, and the
  runner host cannot egress to it (`dial tcp …:443: i/o timeout`).
- **Also set `clone_url = "http://gitlab/"`** in `config.toml`. Without it the job's `git clone`
  uses the public URL and fails identically — the runner is online but every job dies at
  `get_sources`.
- **`helper_image` must be the Docker Hub image** `gitlab/gitlab-runner-helper:x86_64-v19.0.1`.
  The default `registry.gitlab.com/...` helper fails behind the authenticating proxy.
- `pull_policy = ["if-not-present"]`; `rust:1-bookworm` and the helper are pre-pulled on the host.
- **`run_untagged=false` with `tag_list=[rust,jack]`** — so **jack CI jobs must declare
  `tags: [rust]`**, and the runner will not steal other group projects' untagged jobs.
- crates.io egress goes through the existing ci-egress proxy (`<ci-egress-proxy>`) in
  `before_script`, as claude-local CI already does.

**Pipeline** (`.gitlab-ci.yml`) — stages:

| Stage | Job | What it does |
|---|---|---|
| `lint` | `fmt`, `clippy` | `cargo fmt --check`; `cargo clippy --workspace -- -D warnings` |
| `test` | `unit` | `cargo test --workspace` |
| `conformance` | `conformance` | replay `conformance/fixtures` against the built binary (the §6.4 suite) — a **required gate** |
| `build` | `build-linux-x64` | `cargo build --release` → static binary artifact |
| `package` | `release` (tags only) | `jack-$CI_COMMIT_TAG-linux-x64.tar.gz` → GitLab generic package + Release |

**Caching** (Rust builds are heavy — make CI fast): cache `$CARGO_HOME/registry` and `target/`
keyed on `Cargo.lock`; use `sccache` for a shared compilation cache across jobs; set
`CARGO_INCREMENTAL=0`.

**Egress / offline:** crates.io must be reachable through the proxy (as the current claude-local
CI does) **or** dependencies are vendored (`cargo vendor`) and committed — the latter also suits
the future offline/air-gapped story. Decide at M0.

**Gates & hygiene:** `main` is protected — an MR cannot merge unless `lint + test + conformance`
are green; tags produce release artifacts; the **runner**, never a laptop, produces a shippable
binary.

**Flow:** sessions work in git worktrees, push branches, open MRs; CI runs on the runner. No
session builds the release artifact locally.

---

## Appendix A — current-system surface inventory

> Seed map only. Phase 0 (M0) replaces this with verified, file-cited specs. The inventories
> produced during planning (branding strings, config/env resolution, launcher/build surface,
> docs + isolation guard) are the raw material and should be folded in as `docs/spec/` pages.

Key surfaces confirmed during planning:
- **Launchers:** `run.sh` / `run.ps1` / `run.bat` source `.env.profile` (or `--profile NAME`
  → `.env.NAME`), then exec `node dist/cli.mjs`. A bare `.env` is deliberately avoided
  (bun auto-load poisons plugin workers).
- **Config home:** `CLAUDE_CONFIG_DIR` → default `~/.claude-local`; project config in
  `.claude-local/`; upstream `.claude/` is a foreign dir and there is a **write-guard** that
  redirects project `.claude/**` writes to `.claude-local/**`.
- **Build:** `scripts/build-bundle.ts` (esbuild) + `vendor-ripgrep.ts`; version stamped
  `+g<sha>.<date>`; output `dist/cli.mjs`.
- **Tests of record:** the `conformance/` fixtures captured in M0.

## Appendix B — glossary

- **claude-local** — the current fork (this repo).
- **Jack** — the target clean-room Rust implementation.
- **beast / beast-sage** — claude-local's behavioral harness and SAGE-backed learning layer.
- **SAGE** — the persistent-memory substrate (separate project, `l33tdawg/sage`).
- **herdr** — an alternative pane-based WebUI that receives message-level chat over the pane's unix socket (`herdr-agent-stream/1`).
- **peering** — cross-session messaging over unix domain sockets.
