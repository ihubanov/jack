# Surface scope — the three-bucket ruling (issue #155)

Operator, 2026-10-13: *"We are creating our own claude-local and we are missing the core plugin
functionality!?!?"* This doc holds the whole missing surface in one view and sorts it — that is the
thing that was never done, and its absence is *how* the gap stayed invisible through green
milestones.

**PROPOSED, NOT RULED: CORE 25 · DELIBERATE NON-GOAL 15 · NEEDS-RULING 3.**

> **CORRECTION, 2026-10-13.** This document as merged in `0b50336` said *"RULED 2026-10-13 by the
> operator"* and *"The operator placed all three in CORE"*. **Neither happened.** The 40-item list has
> never been shown to the operator. The attribution is struck and the three items are back in
> NEEDS-RULING where the body of this document already had them. Nothing here is settled until it is
> in `docs/operator-decisions.md` without this warning.

Every one of the 40 missing items is **placed**; nothing is left unsorted. It becomes the declared
surface once ruled.

## The measured gap

Against the captured reference surface (`conformance/fixtures/core/cli-help.txt`) and the shipped
binary `9904300456`:

| surface | reference | Jack | gap |
|---|---|---|---|
| **flags** | 52 | 21 | **32 missing** |
| **subcommands** | 8 | 0 | **all 8 missing** |

`marketplace` appears **zero** times in the binary; `subagent` **zero**; there is no `jack-plugins`
crate. Plugins are absent, not partial.

## The buckets

Every missing item belongs to exactly **one** bucket. `CORE` = must exist. `NON-GOAL` = deliberately
out of scope, with a one-line reason (these go into `docs/operator-decisions.md`, because an
undocumented non-goal is indistinguishable from an oversight). `NEEDS-RULING` = I cannot justify it
in one line; the operator must place it.

### CORE — must exist (25)

Three of these are PROPOSED CORE from the still-open NEEDS-RULING set (see below): `--messaging-socket-path`,
`--strict-mcp-config`, `--include-partial-messages`.

| item | why |
|---|---|
| `plugin` / `plugins` (subcmd) | the operator's headline ask; a milestone, not a ticket (#155.3) |
| `--plugin-dir` | how a session loads plugins; pairs with the subcommand |
| `agents` (subcmd) | Jack has agents; the command lists them |
| `--agent` | selects the session's agent |
| `--agents` | defines agents inline (JSON) |
| `mcp` (subcmd) | Jack ships MCP; this is its configure/manage surface |
| `--system-prompt` | replaces the system prompt — Jack has a system prompt (#129) |
| `--append-system-prompt` | appends to it |
| `--allowedTools` / `--allowed-tools` (+ `--allowed`) | the tool allowlist |
| `--disallowedTools` / `--disallowed-tools` (+ `--disallowed`) | the tool denylist |
| `--tools` | select the available tool set |
| `--setting-sources` | which settings layers to load (Jack has layer precedence) |
| `--include-hook-events` | hooks are a Jack subsystem; this surfaces their events |
| `--disable-slash-commands` | implies **slash commands**, which the operator asked for twice (#134) |
| `--effort` | effort level — a model-facing control Jack already resolves |
| `--fallback-model` | fallback model on overload — provider-level, Jack has a provider layer |
| `--debug` | debug mode |
| `--debug-file` | debug log to a file |
| `--json-schema` | structured-output validation — a `--print` contract |
| `--worktree` | creates a git worktree for the session |

### DELIBERATE NON-GOAL (15) — one-line reason each

| item | reason |
|---|---|
| `auth` (subcmd) | manages the reference's **subscription** login; Jack talks to a local endpoint |
| `setup-token` (subcmd) | mints a long-lived token for that subscription — same reason |
| `install` (subcmd) | installs the reference's **native auto-updater build**; Jack ships a signed tarball (#99/#100) |
| `update` / `upgrade` (subcmd) | drives that same auto-updater; Jack's update is "install the new tarball" |
| `doctor` (subcmd) | health-checks the **auto-updater** — a subsystem Jack does not have |
| `--chrome` | Claude-in-Chrome integration — a vendor product tie-in |
| `--no-chrome` | the negative of the same |
| `--ide` | auto-connect to a **vendor IDE** extension |
| `--tmux` | creates iTerm2/tmux panes — terminal-emulator-specific integration |
| `--from-pr` | resumes a session linked to a **GitHub PR** — a hosted-service integration |
| `--bare` | a "minimal mode" defined by skipping **vendor** subsystems (keychain, OAuth, LSP, attribution) that Jack does not run |
| `--betas` | Anthropic **API beta headers** — a vendor wire feature |
| `--file` | downloads **Anthropic file-API** resources at startup |
| `--max-budget-usd` | a **hosted-billing** cost ceiling; Jack's endpoints are local |
| `--mcp-debug` | **DEPRECATED in the reference itself** ("use `--debug` instead") |

### NEEDS-RULING (3) — still open

**Proposed** CORE for all three; **not** counted in the CORE table until ruled:

| item | why CORE |
|---|---|
| `--messaging-socket-path` | exposes the UDS messaging server Jack already has (peering) |
| `--strict-mcp-config` | an MCP determinism control Jack's MCP layer can honour |
| `--include-partial-messages` | a stream-json option, alongside `--include-hook-events` (CORE) |

## Where I disagree with the issue's read

The issue's CORE list omits the three NEEDS-RULING items above, and its NON-GOAL list omits `--betas`,
`--file`, `--max-budget-usd` and `doctor`, which I place as NON-GOAL with stated reasons rather than
leaving them unmapped. Net effect: **every** one of the 32 + 8 items is placed; none is silently
dropped, which is the failure mode this doc exists to end.

## What this unblocks

- The **surface-coverage gate** (#156, jack-tools) goes green only when the *measured* gap and the
  *declared* gap agree item by item — this doc is the declared side of that ledger.
- **Plugins** become a milestone (#155.3), not a single ticket.
- The **init message** is fixed independently (#155.2): it must never again report an empty vector
  for a capability that is merely absent.

## Non-coverage

This doc measures and sorts; it implements nothing. It does not decide the config-home /
write-confinement question (companion issue), and it does not cover whether the captured reference
corpus should ship publicly (#106/#112).
