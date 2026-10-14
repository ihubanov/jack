# Spec: CLI surface — commands, flags, exit codes, `--help`

**Area:** `area::core` · **Issue:** #1 · **Status:** M0 observation
**Reference under test:** `claude-local` @ `77c0428` (see *Reference revision* below)
**Oracle:** the running reference CLI entrypoint `dist/cli.mjs`, executed directly
(`node dist/cli.mjs …`). See *Method* for why the launcher is not the oracle.

> This page is clean-room reference material. Every claim below is backed by an **observation**
> of the running binary — never by reading the reference source tree (`JACK_REWRITE_PLAN.md` §2).
> The cited fixtures live in `conformance/fixtures/core/`.

---

## 1. Invocation and program name

The reference is a single Node entrypoint `dist/cli.mjs`. Its usage banner names the program
**`claude`** (not `claude-local`, not `jack`):

```
Usage: claude [options] [command] [prompt]
```

**Observation:** `--help` stdout, first line. Fixture `cli-help.txt`.

**Consequence for Jack:** the binary is `jack`; the `Usage:` line must read `Usage: jack
[options] [command] [prompt]`. Everything else in the argument grammar is reproduced verbatim.
This is the **only** intentional divergence: a pure program-name substitution. Jack does **not**
attempt to answer to the name `claude` (no alias) unless a later spec says otherwise — see
*Open questions*.

A default invocation with **no command and no `-p`** starts an interactive session
(`Claude Code - starts an interactive session by default, use -p/--print for non-interactive
output`). **Observation:** `--help` stdout, description paragraph. Fixture `cli-help.txt`.

---

## 2. Positional argument: `[prompt]`

Positional arguments are **not** validated against a command list. An unrecognized first token
is treated as a **prompt** and the CLI proceeds into a normal (non-interactive-capable) turn.

**Observation:** executed `node dist/cli.mjs frobnicate` with stdin closed. Result:
- exit code **0**
- stdout: `"frobnicate" isn't a task I can act on. What would you like me to do?`
- (this ran a real model turn against the configured gateway, not a parser error)

Fixture `cli-exit-codes.json` case `unknown-subcommand`.

**Consequence for Jack:** do **not** implement "unknown subcommand → error". Unknown leading
tokens fall through to the prompt. This is a deliberate behavioural requirement, not an
oversight — reproducing it is required for drop-in parity.

---

## 3. Options

The full option list is captured verbatim in `conformance/fixtures/core/cli-help.txt`
(`--help` stdout). It is reproduced here as the authoritative flag surface; the notes column
records what the help text states about each flag.

> **Intentional divergence from the reference (operator ruling 2026-10-12).** Two rows below are
> **Jack's own**, not the reference's: `--no-guardrails` and `--allow-no-guardrails` replace the
> reference's `--dangerously-skip-permissions` / `--allow-dangerously-skip-permissions`, which Jack
> **removed** (not aliased). The ruling is recorded in `docs/operator-decisions.md`; the reference's
> verbatim names remain in git history and in `ops/shift-log.md`. The precedent covers Jack's own
> CLI surface only — wire formats, protocol shapes and tool-output contracts stay parity-bound, and
> generic flag names (`--name`, `--add-dir`, `--model`, `--verbose`) are NOT renamed.

| Flag (aliases) | Argument | Help-text semantics |
|---|---|---|
| `--add-dir` | `<directories...>` | Additional directories to allow tool access to |
| `--agent` | `<agent>` | Agent for the current session. Overrides the `agent` setting |
| `--agents` | `<json>` | JSON object defining custom agents |
| `--allow-no-guardrails` | — | Enable bypassing all permission checks as an option, without it being enabled by default |
| `--allowedTools`, `--allowed-tools` | `<tools...>` | Comma/space-separated list of tool names to allow |
| `--append-system-prompt` | `<prompt>` | Append a system prompt to the default system prompt |
| `--bare` | — | Minimal mode: skip hooks, LSP, plugin sync, attribution, auto-memory, background prefetches, keychain reads, and CLAUDE.md auto-discovery. Sets `CLAUDE_CODE_SIMPLE=1` |
| `--betas` | `<betas...>` | Beta headers to include in API requests (API key users only) |
| `--chrome` / `--no-chrome` | — | Enable / disable Claude in Chrome integration |
| `-c`, `--continue` | — | Continue the most recent conversation in the current directory |
| `--no-guardrails` | — | Bypass all permission checks |
| `-d`, `--debug` | `[filter]` | Enable debug mode with optional category filtering |
| `--debug-file` | `<path>` | Write debug logs to a file (implicitly enables debug mode) |
| `--disable-slash-commands` | — | Disable all skills |
| `--disallowedTools`, `--disallowed-tools` | `<tools...>` | Comma/space-separated list of tool names to deny |
| `--effort` | `<level>` | Effort level (low, medium, high, max) |
| `--fallback-model` | `<model>` | Auto fallback model when default is overloaded (only with `--print`) |
| `--file` | `<specs...>` | File resources to download at startup (`file_id:relative_path`) |
| `--fork-session` | — | When resuming, create a new session ID (with `--resume`/`--continue`) |
| `--from-pr` | `[value]` | Resume a session linked to a PR by number/URL, or open picker |
| `-h`, `--help` | — | Display help for command |
| `--ide` | — | Auto-connect to IDE if exactly one valid IDE is available |
| `--include-hook-events` | — | Include hook lifecycle events in the output stream (only with `--output-format=stream-json`) |
| `--include-partial-messages` | — | Include partial message chunks (only with `--print` + `--output-format=stream-json`) |
| `--input-format` | `<format>` | `text` (default) or `stream-json` (only with `--print`) |
| `--json-schema` | `<schema>` | JSON Schema for structured output validation |
| `--max-budget-usd` | `<amount>` | Max dollar spend on API calls (only with `--print`) |
| `--mcp-config` | `<configs...>` | Load MCP servers from JSON files or strings |
| `--mcp-debug` | — | **[DEPRECATED. Use `--debug` instead]** |
| `--messaging-socket-path` | `<path>` | Unix domain socket path for the UDS messaging server |
| `--model` | `<model>` | Model alias (`sonnet`, `opus`) or full name |
| `-n`, `--name` | `<name>` | Display name for this session |
| `--no-session-persistence` | — | Disable session persistence (only with `--print`) |
| `--output-format` | `<format>` | `text` (default), `json`, or `stream-json` (only with `--print`); choices enforced |
| `--permission-mode` | `<mode>` | choices: `acceptEdits`, `bypassPermissions`, `default`, `dontAsk`, `plan` |
| `--plugin-dir` | `<path>` | Load plugins from a directory for this session only (repeatable); default `[]` |
| `-p`, `--print` | — | Print response and exit. Workspace trust dialog skipped in this mode |
| `--replay-user-messages` | — | Re-emit user messages from stdin (with `--input-format=stream-json` + `--output-format=stream-json`) |
| `-r`, `--resume` | `[value]` | Resume by session ID, or open picker |
| `--session-id` | `<uuid>` | Use a specific session ID (must be a valid UUID) |
| `--setting-sources` | `<sources>` | Comma-separated setting sources to load (user, project, local) |
| `--settings` | `<file-or-json>` | Path to a settings JSON file or a JSON string |
| `--strict-mcp-config` | — | Only use MCP servers from `--mcp-config`, ignoring all others |
| `--system-prompt` | `<prompt>` | System prompt to use for the session |
| `--tmux` | — | Create a tmux session for the worktree (requires `--worktree`) |
| `--tools` | `<tools...>` | List of available built-in tools (`""` = none, `default` = all, or names) |
| `--verbose` | — | Override verbose mode setting from config |
| `-v`, `--version` | — | Output the version number |
| `-w`, `--worktree` | `[name]` | Create a new git worktree for this session (optional name) |

**Observation for the whole table:** `--help` stdout. Fixture `cli-help.txt`.

**`--name` / `--add-dir` divergence (jack's own, #142).** Both flags keep the reference's exact
names, but Jack deliberately does **not** add the reference's `-n` short alias for `--name`
(operator ruling 2026-10-12, `docs/operator-decisions.md` commit `f7d000a`: generic flag names are
shared vocabulary, not borrowed branding — but a *short alias* is an addition, not reproduced).
Jack's `--add-dir` is a **scope** gate independent of the permission bypass (§3): it widens what a
read may reach, and `--dangerously-skip-permissions` does not widen it.

### 3.1 `--version` aliases `-v` **and** `-V`

Help documents only `-v, --version`. Executing `-V` **also** prints the version.

**Observation:** `node dist/cli.mjs -v` and `node dist/cli.mjs -V` each print the version string
to stdout, exit 0. Fixture `cli-exit-codes.json` cases `version-long`/`version-short-v`/`version-short-V`.

**Consequence for Jack:** accept both `-v` and `-V` (and `--version`) as version.

### 3.2 Held session — `--print --input-format stream-json`

`--input-format <format>` accepts `text` (default) or `stream-json`. Invalid choices and missing
arguments use the standard commander diagnostics (§6):

| Invocation | stderr (exact) | exit |
|---|---|---|
| `--input-format xml -p hi` | `error: option '--input-format <format>' argument 'xml' is invalid. Allowed choices are text, stream-json.` | 1 |
| `--input-format` | `error: option '--input-format <format>' argument missing` | 1 |

`stream-json` input **requires** `stream-json` output — the check is on `--output-format`, not on
`--print` (a held session runs even without `-p`):

| Invocation | stderr (exact) | exit |
|---|---|---|
| `--input-format stream-json` (any output format other than `stream-json`) | `Error: --input-format=stream-json requires output-format=stream-json.` | 1 |

With both formats `stream-json`, the process becomes a **long-lived session**: it reads
newline-delimited JSON user frames from stdin, runs a turn per frame, writes the `stream-json`
event stream to stdout, and stays alive until stdin reaches EOF (then exits `0`). This is what the
M6 peer gate (#82) drives.

**Observed input frame** (one JSON object per line; `content` is a content-block array):

```
{"type":"user","message":{"role":"user","content":[{"type":"text","text":"…"}]}}
```

**Observed output framing** (two live turns): each turn emits its own frame group — one
`system`/`init`, one `assistant`, one terminal `result`/`success` — and the `session_id` is stable
across turns, so a second `system`/`init` leads every turn (not just the first). With
`--replay-user-messages`, each stdin user frame is re-emitted before the turn's `assistant` as
`{"type":"user","message":{…},"session_id":…,"parent_tool_use_id":null,"uuid":…,"timestamp":…,"isReplay":true}`.

**Observation:** reference entrypoint, `--print --input-format stream-json --output-format
stream-json --verbose --bare`, two user frames written to stdin, then stdin closed; stdout captured
line-by-line. The stream-json payload shapes are `docs/spec/tui/stream-json.md`; reproduced by
`crates/jack-cli/tests/held_session.rs`.

### 3.3 `--effort <level>` — the session effort level (#167)

`--effort` takes one of **four** levels — `low`, `medium`, `high`, `max` (the pinned `--help` reads
`Effort level for the current session (low, medium, high, max)`). The **default** (flag absent) is
**`high`**.

| Invocation | observed result |
|---|---|
| `--effort low` / `medium` / `high` / `max` | accepted; the level is used as given |
| `--effort bogus` | stderr `error: option '--effort <level>' argument 'bogus' is invalid. It must be one of: low, medium, high, max`, **exit 1** |
| `--effort` (no value) | `error: option '--effort <level>' argument missing`, exit 1 (§6) |

The rejection phrasing is **`It must be one of:`** — *not* commander's `Allowed choices are` (the
one place this flag diverges from the other choice flags, per the #164–#172 sweep).

The **wire effect** is a request-body field: the resolved level is sent as
`output_config: {"effort": "<level>"}` in the Messages request (§2 of
`docs/spec/provider/wire-format.md`). Absent → the body carries `output_config.effort: "high"`
(observed in the pinned `provider/request-wire.json`).

**Observation:** the **fork** (`claude-local`, the oracle — see §1 note and
`docs/spec/core/cli-surface.md:4-6`; a direct `claude-local --help` at vintage
`1.0.0-local+gb9a9adacf.dirty.20261014` re-confirms the four-level string) plus
`conformance/fixtures/core/cli-help.txt` (line 25);
`docs/spec/core/observation-sweep-noninteractive.md` §3 #167 (the exit-1 rejection); and the
request-body field in `provider/request-wire.json`. Provenance:
`docs/provenance/core/167-effort-flag.md`. Jack reproduces the four-level set, the default `high`,
the exit-1 rejection, and emits `output_config.effort`; its resolved value is observable via
`jack --dump-effort`.

> **Not the oracle: the official binary.** The operator's `~/.local/bin/claude` (the **official
> Anthropic Claude Code `2.1.299` ELF**) lists a fifth level `xhigh` and **warns** on an unknown
> value instead of erroring. That binary is **not** the reference — the oracle is the `claude-local`
> **fork** (`~/.local/bin/claude-local` → `tools/claude-local/run.sh` → `node dist/cli.mjs`, per
> §1). Its four-level / exit-1 behaviour, recorded here, is authoritative.

---

## 4. Commands (subcommands)

`--help` lists the subcommands. Each has its own `--help`:

| Command | Purpose |
|---|---|
| `agents [options]` | List configured agents |
| `auth` | Manage authentication (`login`, `logout`, `status`, `help`) |
| `doctor` | Check the health of the auto-updater |
| `install [options] [target]` | Install native build (`stable`, `latest`, or specific version) |
| `mcp` | Configure and manage MCP servers (`add`, …) |
| `plugin` \| `plugins` | Manage plugins (`install`/`i`, `enable`, `disable`, …) |
| `setup-token` | Set up a long-lived authentication token |
| `update` \| `upgrade` | Check for updates and install if available |

**Observation:** each `<command> --help` executed and captured; exit 0 for all.
Fixture `cli-subcommands-help.txt`. The top-level command list is in `cli-help.txt`.

**Consequence for Jack:** reproduce the command surface and their `--help`; command behaviour
itself (auth flow, updater, install) is **out of scope for this page** — their flags and
semantics are pinned by their own `--help` captures and are tracked separately (see *Open
questions* — the CLI surface page pins the grammar; each command's runtime behaviour needs its
own spec if Jack is to implement it rather than stub it).

---

## 5. Exit codes

All observed invocations fall into a small, deterministic set:

| Situation | Exit code | Stream |
|---|---|---|
| Successful parse-and-run (`--version`, `--help`, a `-p` turn, unknown-token-as-prompt) | `0` | result on stdout |
| Unknown option | `1` | diagnostic on **stderr** |
| Option argument missing | `1` | diagnostic on **stderr** |
| Option argument fails the choice set | `1` | diagnostic on **stderr** |

**Observation:** fixture `cli-exit-codes.json` (every case records `exit`, `stdout`, `stderr`
captured separately).

**Note (not yet established):** exit codes for *runtime* failures (model/API error, tool
failure, mid-turn cancellation) are **not reproduced** on this page — they belong to the agent
loop / provider specs. This page pins the **parser** exit-code contract only.

---

## 6. Error diagnostics (byte-exact)

Diagnostics are written to **stderr**, prefixed `error: `, and the process exits `1`. Exact
strings observed:

| Invocation | stderr (exact) |
|---|---|
| `--badflag` | `error: unknown option '--badflag'` |
| `--output-format xml -p hi` | `error: option '--output-format <format>' argument 'xml' is invalid. Allowed choices are text, json, stream-json.` |
| `--effort bogus -p hi` | `error: option '--effort <level>' argument 'bogus' is invalid. It must be one of: low, medium, high, max` |
| `--model` | `error: option '--model <model>' argument missing` |
| `--effort` (no value) | `error: option '--effort <level>' argument missing` |

**Observation:** fixture `cli-exit-codes.json` cases `unknown-flag`, `invalid-choice`,
`missing-arg`. The `error: …` form and the "Allowed choices are …" phrasing are the tell-tale
signature of the `commander` argument parser; Jack must match the *observable strings*, not any
library choice (the plan picks `clap`).

---

## 7. Method — why the entrypoint, not the launcher, is the oracle

The sanctioned probe (`…/tasks/probe-reference.sh`) execs the reference `run.sh`, which sources
an env profile and launches the entrypoint. `run.sh` **suppresses the CLI's stderr**: running
`run.sh --badflag` yields exit `1` but **no** `error: unknown option` line, whereas
`node dist/cli.mjs --badflag` yields the diagnostic.

**Observation:** `probe-reference.sh --badflag` → exit 1, stderr contains only the `[beast-sage]`
and `[peering]` harness banners, no CLI diagnostic. Direct entrypoint → diagnostic present.
Recorded in `cli-exit-codes.json` (`via: "entrypoint"`) and this page.

**Consequence:** all parser-surface fixtures are captured by **executing the entrypoint
directly**. For behaviour that depends on the env profile (gateway URL, config dir), the launcher
path remains the correct oracle — noted here so future spec writers do not mistake the
suppression for CLI behaviour.

---

## 8. Reference revision (⚠ discrepancy to escalate)

`reference.lock` pins `claude-local` @ **`a0e912ac`** (2026-09-30). The **running** reference is
@ **`77c0428`** (2026-10-04).

**Observation:**
- `--version` embeds `…+g77c04285d…` → the running build's commit is `77c0428`.
- `git -C <reference tree> rev-parse HEAD` → `77c04285d2e48c3cc1f7aa08d6bd65918097e9d8`
  (`feat(dynMem): gated dynamic-memory AUGMENT harness — core (default-off)`, 2026-10-04). *(Read
  only as git metadata; no source read.)*

**Consequence:** fixtures on this page were captured against **`77c0428`**, the binary that
actually runs. Per `JACK_REWRITE_PLAN.md` §2 ("if claude-local advances, the fixtures must be
re-captured … that is what 'stick to our current version' means"), `reference.lock` has been
re-pinned to `77c0428` in this change so the lock matches the oracle. **Escalate to the
Architect** — other sessions building against the old pin should know the oracle moved, and any
fixtures captured before this date need re-capture.

---

## 9. Open questions / not reproduced

- **`claude` alias.** Must Jack answer to `claude`? *(Assumed no; Jack is `jack`. Needs a
  decision if drop-in argv-compatibility with the name matters.)*
- **Subcommand runtime behaviour** (`auth login`, `doctor`, `install`, `update`,
  `setup-token`, `mcp add`, `plugin install`, `agents`) — pinned only as *grammar + `--help`*
  here. Implementing vs stubbing each is a scoping decision for the Architect.
- **Runtime (non-parser) exit codes** — not reproduced; see §5 note.
- **Interactive-mode behaviour with no args** (TUI) — observed only that it *starts* an
  interactive session; its behaviour is the TUI spec's job.
