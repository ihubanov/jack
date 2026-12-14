# Spec: CLI surface — commands, flags, exit codes, `--help`

**Area:** `area::core` · **Issue:** #1 · **Status:** M0 observation
**Reference under test:** `claude-local` @ `77c0428` (see *Reference revision* below)
**Oracle:** the running reference CLI entrypoint `dist/cli.mjs`, executed directly
(`node dist/cli.mjs …`). See *Method* for why the launcher is not the oracle.

> This page is clean-room reference material. Every claim below is backed by an **observation**
> of the running binary — never by reading the observed CLI source tree (the project's clean-room methodology).
> The cited fixtures live in `conformance/fixtures/core/`.

---

## 1. Invocation and program name

The observed CLI is a single Node entrypoint `dist/cli.mjs`. Its usage banner names the program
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
oversight: Jack's argument parser must reproduce it.

---

## 3. Options

The full option list is captured verbatim in `conformance/fixtures/core/cli-help.txt`
(`--help` stdout). It is reproduced here as the authoritative flag surface; the notes column
records what the help text states about each flag.

> **Intentional divergence from the observed CLI (operator ruling 2026-10-12).** Two rows below are
> **Jack's own**, not the observed CLI's: `--no-guardrails` and `--allow-no-guardrails` replace the
> observed CLI's `--dangerously-skip-permissions` / `--allow-dangerously-skip-permissions`, which Jack
> **removed** (not aliased). The ruling is recorded in `docs/operator-decisions.md`; the observed CLI's
> verbatim names remain in git history and in `ops/shift-log.md`. The precedent covers Jack's own
> CLI surface only — wire formats, protocol shapes and tool-output contracts stay parity-bound, and
> generic flag names (`--name`, `--add-dir`, `--model`, `--verbose`) are NOT renamed.

> **Hidden compatibility flags (operator requirement, #312 B, 2026-10-25).** Thirteen
> accept-and-ignore flags (`--chrome`, `--no-chrome`, `--ide`, `--tmux`, `--from-pr`,
> `--max-budget-usd`, `--betas`, `--file`, `--bare`, `--mcp-debug`, `--agent`, `--agents`,
> `--worktree`) remain **accepted** and keep the dispositions below, but they no longer appear in
> any `--help` surface. The Help-text column is the observed CLI's wording, kept here as
> provenance; it is not what Jack prints for these flags any more. The surface ledger
> (`conformance/surface-gaps.txt`) declares them `hidden`, and `ops/surface-coverage-gate.sh`
> proves by execution that each still parses.

> **Jack-only flags — absence from the reference is a decision, not drift (#277).**
> `--max-turns <n>` (and its state surface `--dump-max-turns`, hidden) is a **Jack-only flag with no
> reference counterpart to measure**: the observed CLI's turn bound is a harness config value with
> no observable CLI surface. It therefore cannot appear in
> `conformance/fixtures/core/cli-help.txt` and `ops/surface-coverage-gate.sh` — which compares
> reference→Jack — cannot see it (extra flags are outside its axis). Nothing REDs when a flag like
> this is added, which is exactly why it must be recorded here: a Jack-only flag no gate can see and
> no page records is one the next surface audit finds by accident.
>
> This entry is prose, not a §3 table row, by construction:
> `crates/jack-cli/tests/cli_disposition.rs::every_fixture_flag_has_a_row_and_every_row_a_fixture_flag`
> asserts that the §3 row set **equals** the fixture's flag set (pinned `EXPECTED_FLAGS = 52`) in
> both directions, so a row the
> reference fixture cannot carry would be a red, and adding the flag to the fixture would be
> editing a capture to green a suite. The prose paragraph is the enforcement point instead.
>
> Semantics (#277, opt-in only): absent ⇒ the turn loop has **no bound** and every run is
> byte-identical to the pre-#277 tree; `--max-turns <n>` stops the lead loop at `n` turns with the
> `max_turns` outcome. `--dump-max-turns` prints `unbounded` when absent and the value when set
> (JSON `{"max_turns":null}` / `{"max_turns":n}`). Read on `jack-core/277-max-turns` (`crates/jack-cli/src/`):
> `main.rs:406` (parser field), `turn.rs:103` (`Launch.max_turns`), `dump.rs:755`
> (`dump_max_turns`). `jack --dump-effort` (§3.3) is the same class of Jack-side state surface;
> the `--no-guardrails` / `--allow-no-guardrails` rows (#143) are Jack's own flags that happen to
> need no such carve-out because the pinned fixture carries them. Provenance:
> `docs/provenance/core/277-cli-max-turns.md`.

| Flag (aliases) | Argument | Help-text semantics | Disposition | Grounding |
|---|---|---|---|---|
| `--add-dir` | `<directories...>` | Additional directories to allow tool access to | implemented | `main.rs:410` |
| `--agent` | `<agent>` | Agent for the current session. Overrides the `agent` setting | implemented | `main.rs:295` — accepted, no-op (#169): an unknown agent name is NOT an error |
| `--agents` | `<json>` | JSON object defining custom agents | implemented | `main.rs:302` — accepted, no-op (#169): a non-JSON value is silently ignored |
| `--allow-no-guardrails` | — | Enable bypassing all permission checks as an option, without it being enabled by default | implemented | `main.rs:604` (Jack's own flag, #143) |
| `--allowedTools`, `--allowed-tools` | `<tools...>` | Comma/space-separated list of tool names to allow | implemented | `main.rs:310` (kebab long + visible camelCase alias, #164) |
| `--append-system-prompt` | `<prompt>` | Append a system prompt to the default system prompt | implemented | `main.rs:288` (#155 S1) |
| `--bare` | — | Minimal mode: skip hooks, LSP, plugin sync, attribution, auto-memory, background prefetches, keychain reads, and CLAUDE.md auto-discovery. Sets `CLAUDE_CODE_SIMPLE=1` | implemented | `main.rs:671` — accepted, no-op (#155 bucket A) |
| `--betas` | `<betas...>` | Beta headers to include in API requests (API key users only) | implemented | `main.rs:663` — accepted, no-op (#155 bucket A) |
| `--chrome` / `--no-chrome` | — | Enable / disable Claude in Chrome integration | implemented | `main.rs:642` / `main.rs:645` — accepted, no-op (#155 bucket A) |
| `-c`, `--continue` | — | Continue the most recent conversation in the current directory | implemented | `main.rs:608` |
| `--no-guardrails` | — | Bypass all permission checks | implemented | `main.rs:599` (Jack's own flag, #143) |
| `-d`, `--debug` | `[filter]` | Enable debug mode with optional category filtering | implemented | `main.rs:259` (#165) — the sink line shape is `<rfc3339-millis>Z [DEBUG] [#<n>] <message>` (#504, §3.4) |
| `--debug-file` | `<path>` | Write debug logs to a file (implicitly enables debug mode) | implemented | `main.rs:265` (#165); append-mode, one `write_all` per line (#292), per-file sequence field (#504, §3.4) |
| `--disable-slash-commands` | — | Disable all skills | implemented | `main.rs:274` (#171) — empties the skill registry (`slash-dispatch.md` §1.4); built-ins disabled too as a Jack design choice (§3.5) |
| `--disallowedTools`, `--disallowed-tools` | `<tools...>` | Comma/space-separated list of tool names to deny | implemented | `main.rs:323` (kebab long + visible camelCase alias, #164) |
| `--effort` | `<level>` | Effort level (low, medium, high, max) | implemented | `main.rs:363` (#167) |
| `--fallback-model` | `<model>` | Auto fallback model when default is overloaded (only with `--print`) | implemented | `main.rs:371` parser field, carried to the turn (#167) — an OVERLOADED primary call (`529`/`503`) is retried once against this model; the name is NOT validated (observed) |
| `--file` | `<specs...>` | File resources to download at startup (`file_id:relative_path`) | implemented | `main.rs:667` — accepted, no-op (#155 bucket A) |
| `--fork-session` | — | When resuming, create a new session ID (with `--resume`/`--continue`) | implemented | `main.rs:620` |
| `--from-pr` | `[value]` | Resume a session linked to a PR by number/URL, or open picker | implemented | `main.rs:655` — accepted, no-op (#155 bucket A) |
| `-h`, `--help` | — | Display help for command | implemented | `clap` built-in (`Cli` derive, `main.rs:226`) |
| `--ide` | — | Auto-connect to IDE if exactly one valid IDE is available | implemented | `main.rs:648` — accepted, no-op (#155 bucket A) |
| `--include-hook-events` | — | Include hook lifecycle events in the output stream (only with `--output-format=stream-json`) | implemented | `main.rs:337` (#166) |
| `--include-partial-messages` | — | Include partial message chunks (only with `--print` + `--output-format=stream-json`) | implemented | `main.rs:347` (#166) |
| `--input-format` | `<format>` | `text` (default) or `stream-json` (only with `--print`) | implemented | `main.rs:242` |
| `--json-schema` | `<schema>` | JSON Schema for structured output validation | implemented | `main.rs:357` (#166) |
| `--max-budget-usd` | `<amount>` | Max dollar spend on API calls (only with `--print`) | implemented | `main.rs:659` — accepted, no-op (#155 bucket A) |
| `--mcp-config` | `<configs...>` | Load MCP servers from JSON files or strings | implemented | `main.rs:549` |
| `--mcp-debug` | — | **[DEPRECATED. Use `--debug` instead]** | implemented | `main.rs:675` — accepted, no-op (#155 bucket A) |
| `--messaging-socket-path` | `<path>` | Unix domain socket path for the UDS messaging server | implemented | `main.rs:586` (#168). **Held-session-only** (Jack-implementation fact, not a captured help qualifier): `turn.rs:45-49` at `82082856` — only the held session binds an inbox, and a plain `-p` turn ignores the value. The interactive launch (`main.rs:1515-1532`) passes 16 arguments, none of them this field, so an interactive session ignores it too |
| `--model` | `<model>` | Model alias (`sonnet`, `opus`) or full name | implemented | `main.rs:278` |
| `-n`, `--name` | `<name>` | Display name for this session | implemented | `main.rs:403` (#142; no `-n` alias, by ruling). **Held-session-only** (Jack-implementation fact): `turn.rs:60-62` at `82082856` — the identity feeds the held session's discovery entry and peer wire name; the interactive launch (`main.rs:1515-1532`) does not pass it |
| `--no-session-persistence` | — | Disable session persistence (only with `--print`) | implemented | `main.rs:624` |
| `--output-format` | `<format>` | `text` (default), `json`, or `stream-json` (only with `--print`); choices enforced | implemented | `main.rs:238`; choice check `main.rs:1003` |
| `--permission-mode` | `<mode>` | choices: `acceptEdits`, `bypassPermissions`, `default`, `dontAsk`, `plan` | implemented | `main.rs:592`; choice check `main.rs:1027` |
| `--plugin-dir` | `<path>` | Load plugins from a directory for this session only (repeatable); default `[]` | implemented | read at `092d8671`: `main.rs:558` `#[arg(long = "plugin-dir", value_name = "path")]` on `plugin_dir: Vec<PathBuf>` (`:559`) — each occurrence is ONE plugin root, repeatable. **Four arms, named separately:** (1) a **session** with no subcommand (a `-p` turn or the TUI) CONSUMES the roots as session-scoped inputs (`main.rs:1347`, skills discovery `:1429`); (2) the **`agents`** arm CONSUMES them for the roster, but only when argument-valid — a stray positional refuses at `:897-903` and a bogus `--setting-sources` at `:907-915`, both *before* the roster is built (`:916` → `dump.rs:846` `agent_roster` → `plugin_cmd.rs::plugin_agents`; `Plugin agents:` group, #158 E2–E4: no recursion, names never shadow); (3) five **dump** surfaces CONSUME them — `--dump-skills` `:1157`, `--dump-hooks` `:1160`, `--dump-commands` `:1163`, `--dump-output-styles` `:1166`, `--dump-system-prompt` `:1182` — while `--dump-mcp` `:1154` does **not** (its signature is `(json_out, mcp_config, strict)`, `dump.rs:243`); (4) every acting **subcommand leaf** REFUSES BY NAME — the guard is `if !cli.plugin_dir.is_empty() && cli.command.is_some()` (`main.rs:930-931`, `plugin_cmd.rs::plugin_dir_refused`), and `agents` returns above it. `cli.command.is_some()` is the hinge that lets the no-subcommand session class through while `sage`/`mcp`/`plugin`/bucket-D leaves still refuse (#280, #282). The `plugin` *subcommand* leaves are unchanged and stay `surface-only-pending` |
| `-p`, `--print` | — | Print response and exit. Workspace trust dialog skipped in this mode | implemented | `main.rs:234` |
| `--replay-user-messages` | — | Re-emit user messages from stdin (with `--input-format=stream-json` + `--output-format=stream-json`) | implemented | `main.rs:247` |
| `-r`, `--resume` | `[value]` | Resume by session ID, or open picker | implemented | `main.rs:612` |
| `--session-id` | `<uuid>` | Use a specific session ID (must be a valid UUID) | implemented | `main.rs:616` |
| `--setting-sources` | `<sources>` | Comma-separated setting sources to load (user, project, local) | implemented | `main.rs:568`; validation `main.rs:1522` (#168) |
| `--settings` | `<file-or-json>` | Path to a settings JSON file or a JSON string | implemented | `main.rs:545` |
| `--strict-mcp-config` | — | Only use MCP servers from `--mcp-config`, ignoring all others | implemented | `main.rs:579` (#168) |
| `--system-prompt` | `<prompt>` | System prompt to use for the session | implemented | `main.rs:283` (#155 S1) |
| `--tmux` | — | Create a tmux session for the worktree (requires `--worktree`) | implemented | `main.rs:651` — accepted, no-op (#155 bucket A) |
| `--tools` | `<tools...>` | List of available built-in tools (`""` = none, `default` = all, or names) | gap | no parser field; declared `core-planned` — `surface-gaps.txt:37` (#155). **Observed contract:** accepted with **no validation** (`--tools nosuchtool -p hi` → exit 0, a turn runs) — sweep §#164; the *selection* effect (empty/`default`/subset on the wire) is unprobed and declared non-coverage in `docs/spec/tools/tool-set.md` §5 |
| `--verbose` | — | Override verbose mode setting from config | implemented | `main.rs:252` |
| `-v`, `--version` | — | Output the version number | implemented | `main.rs:414` (`-v`, `-V`, `--version`, §3.1) |
| `-w`, `--worktree` | `[name]` | Create a new git worktree for this session (optional name) | implemented | `main.rs:378` parser field (#167) — accepted; under `--print` NO worktree is created (observed). **Interactive path (#431 T2-4, Jack's own design):** `run_interactive` grows `<cwd>/.jack/worktrees/<name>` on branch `jack-wt-<pid>-<name>` **before the screen grab** and runs the whole session there — the #397 subagent convention, so the machine has one worktree convention, not two. `-w` with no name uses `session-<pid>`; a name that is not a single directory component, or a cwd that is not a repository, is **refused** (exit 1, flag + reason) rather than silently running in the shared tree; a clean checkout is removed on exit, a dirty one kept and named. Location, branch and wording are Jack's own — the reference's are unobserved |

**Observation for the whole table:** `--help` stdout. Fixture `cli-help.txt`.

**Jack-tree anchor (both §3 and §4).** Every `main.rs:NNN`, `dump.rs:NNN` and `plugin_cmd.rs:NNN`
cite on this page is a line number in `main` at **`7480d43b`** (paths under `crates/jack-cli/src/`).
Re-verify by reading the cited line's *content*, never by trusting the number: one insertion above
a cite shifts every cite below it, and a uniform offset across a whole column means one stale
epoch, not many separate errors.

**Disposition column (H-05S).** Every cell is **grounded**, never assigned by judgement:

- `main.rs:NNN` cites the `#[arg(...)]` attribute that defines the flag in Jack's parser
  (`crates/jack-cli/src/main.rs`); the flag is parsed by the shipped binary.
- **`implemented` (accept-and-ignore)** — ten flags parse and deliberately no-op; the disposition
  is `implemented` because the parse is real and the surface gate counts them present
  (`docs/surface-plan.md` bucket A, `docs/surface-scope.md` non-goal list). The `— accepted, no-op`
  grounding names the ruling so the no-op is not mistaken for the observed CLI behaviour.
- **`gap`** — the observed CLI has the flag, no parser field exists anywhere under `crates/`, and it is
  declared item-by-item in `conformance/surface-gaps.txt` as `core-planned` (tracked under #155).
  A flag that were neither in the parser nor declared would still be a `gap`; none is.
- **`surface-only-pending`** — a surface is present in the parser and its `--help` renders, but no
  runtime behaviour behind it is established; the row's Grounding cell says **how** it responds —
  **refuses by name**, or **accepted-and-ignored** — the same token, because it makes one claim
  about the *declaration*, not about the response. It asserts **no** ruling, unlike
  `dropped-with-ruling`; the tracking milestone and issues are cited per row (milestone 10 Plugins,
  #158–#161). No flag row carries it at this revision: `--plugin-dir` moved to `implemented` when
  the `agents` load path landed (#158); §4's `plugin`/`plugins` row still does.
- This page records no `dropped-with-ruling` **flag** row: the two reference flags Jack dropped by
  ruling (`--dangerously-skip-permissions` / `--allow-dangerously-skip-permissions`) were *replaced*
  in the surface by `--no-guardrails` / `--allow-no-guardrails` (§3 note above), so the ruling is
  carried by the note rather than by a surviving row. `dropped-with-ruling` appears on the §4
  command rows only.

**`--name` / `--add-dir` divergence (jack's own, #142).** Both flags keep the observed CLI's exact
names, but Jack deliberately does **not** add the observed CLI's `-n` short alias for `--name`
(operator ruling 2026-10-12, `docs/operator-decisions.md` commit `f7d000a`: generic flag names are
shared vocabulary, not borrowed branding — but a *short alias* is an addition, not reproduced).
Jack's `--add-dir` is a **scope** gate independent of the permission bypass (§3): it widens what a
read may reach, and `--dangerously-skip-permissions` does not widen it.

**Interactive-mode flag honouring — behaviour pinned at `c05ab967`.** The `file:line` cites in this
note were read at `c05ab967` and are relative to that commit, not to this page's own anchor; all
paths are under `crates/jack-cli/src/`. The interactive launch — no positional prompt and not the
held session — forwards neither flag below (`main.rs:1515-1532`).

- **`--fallback-model` — captured contract is `--print`-only; Jack diverges on the held path.**
  The §3 Description cell is the captured reference help, `(only with --print)`
  (`conformance/fixtures/core/cli-help.txt:26`), and it stays verbatim. The interactive TUI
  honours that — `interactive.rs:592-596` is the `AgentConfig` literal, it sets neither field,
  and the file carries zero `fallback_model`/`json_schema` references. The **held** stream-json
  session does not: the shared `prepare()` (`turn.rs:790`; its doc-comment reads "Shared by the
  single `-p` turn and the held session so both wire identically") assigns
  `agent_config.fallback_model` at `turn.rs:946`, and `run_held` reaches it at `:495`/`:516`
  exactly as `run_turn` does at `:214`/`:233`. It is deliberate, not a leak — `run_held`
  explicitly destructures `fallback_model` and explicitly omits `json_schema`. No observation
  covers reference *held* honouring, so this is a divergence from the **stated** contract,
  unmeasured against behaviour. Declared, not resolved: removing the held forwarding (code) or
  widening the contract (after a held probe) is outside this page.
- **`--json-schema` — the contract is silent, so the page is amended here.** The flag's help text
  carries **no** `--print` qualifier (`cli-help.txt:35`), so nothing in the capture says what an
  interactive session does with it. What the CLI does today: the value is parsed and JSON-validated
  at startup in *every* mode, before the mode branch (`main.rs:1199-1208`; an invalid value prints a
  named error and exits 1), then the interactive launch does not forward it (`main.rs:1515-1532`),
  `interactive.rs` contains no `json_schema` reference, and the only validating consumer is the
  `-p` turn (`turn.rs:371-375`); a held session ignores it (`turn.rs:75-77`). Today, therefore:
  **accepted and validated in every mode, enforced on `-p` turns only.**

The second bullet records the flag's pre-#329 behaviour; it is not a recommendation. The old
silence at `0bffaeb9` was **ruled out** — the interactive launch no longer drops the flag without
a word. It now emits `ignored: --json-schema is print-only` after startup validation passes, so a
malformed value still refuses with the named error first. This is a *runtime notice*, not
forwarding. Forwarding the schema into interactive turns — option (b),
constraining each turn — is **declined**. Authority for this ruling is the **Supervisor, under
established fleet precedent — not an Operator ruling**; §9 records it as such. The notice is
**observed**, not a target, at `db3a28b7` (merge) / `c63d457e` (branch head, tree-identical): a
launch that supplies a flag the interactive path cannot honour emits it on stderr;
`crates/jack-cli/src/main.rs:1682` prints it from `announce_interactive_ignores` (called at
`main.rs:1235`). The paired tests assert both directions:
`interactive_announces_each_flag_it_cannot_honour` (`crates/jack-cli/tests/cli.rs:1450-1451`)
asserts exact-line equality against real child stderr for all four notices, and
`print_run_does_not_announce_those_flags` (`cli.rs:1490-1491`) asserts no `ignored:` line at all
on the print path (`:1511-1514`), which makes the notice a gate on the interactive path rather
than on whether a flag has a consumer: `--name` has no print consumer either (`:1505-1506`).
Executed green in the `test` job at `db3a28b7`. The flag stays accepted (no error), so a refusal
would break habit-passers, but it is never silently dropped; the mechanism at `cli.rs:1445-1449`
names `--mcp-config /nonexistent-329-xyz.json`, a deterministic early exit after the notices
that touches no terminal, provider, or trust prompt (identical under every feature set).

**Constraint — the `--print` qualifier never reaches `--help`.** The `(only with --print)` wording
lives in this page and in the runtime notice, and nowhere else. It must **not** be added to
`conformance/fixtures/core/cli-help.txt`: that capture records the reference CLI's help text, the
reference prints no qualifier at `cli-help.txt:35`, and a capture is never edited to assert something
the reference does not. The consequence runs the other way too, and it binds Jack: because `--help`
is conformance-compared against that capture, Jack's help output **cannot** print the qualifier
either — a Jack help text that added it would diff against the fixture and red conformance. So the
qualifier can never be moved into `--help` while that fixture is a capture. A Jack help change that
genuinely needs a mode qualifier must first change the fixture's provenance — i.e. a new capture of
the reference — never an edit to the existing one.

Flag honouring only: interactive UI behaviour remains the TUI spec's job (§9).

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

**Observation:** the observed CLI binary (§1) — a direct `--help` at
vintage `1.0.0-local+gfc2a543f4.20261014` prints the four-level string, and `--effort bogus` exits
1 — plus `conformance/fixtures/core/cli-help.txt` (line 25),
`docs/spec/core/observation-sweep-noninteractive.md` §3 #167 (the exit-1 rejection), and the
request-body field in `provider/request-wire.json`. Provenance:
`docs/provenance/core/167-effort-flag.md`. Jack reproduces the four-level set, the default `high`,
the exit-1 rejection, and emits `output_config.effort`; its resolved value is observable via
`jack --dump-effort`.

### 3.4 `--debug` / `--debug-file` — the sink line shape (#504)

`--debug [filter]` and `--debug-file <path>` are the observed surface (§3 rows, #165). The line
shape Jack writes is **Jack's own** and carries a per-file sequence field:

```
<rfc3339-millis>Z [DEBUG] [#<n>] <message>
```

`Z [DEBUG] ` stays contiguous so the observed reference prefix is unchanged; the number goes
**after** the level marker. `[#<n>]` is 1-based, monotonic **per sink file**, and restarts with the
process (the file is pid-keyed, so the counter's lifetime is the file's). A second sink in the same
process counts from 1 on its own path.

**What the number proves, and what it does not.** It makes a *rewrite of the record* visible
afterwards, in the file itself, with no external state:

* a **hole** — lines dropped from the middle show a jump (`1, 2, 5`);
* a **reordering** — the numbers run backwards;
* a **duplication** — a line appears twice with one number, or two lines share one.

It is **not** a hash chain, a MAC or a signature, and it is not a security boundary. A writer that
rewrites the **whole** file with a self-consistent counter (`1, 2, 3, …` over the surviving lines)
leaves no gap, and this field cannot see that. It catches the cheap, common case — a session that
deleted or spliced a few lines — not a determined forgery.

The dynmem tier's own sink (`<config-home>/debug` family, enabled by the same `--debug`) stamps an
equivalent **trailing** `seq=<n>` field, because its `[thread] `/`[dynmem] ` prefixes are read
positionally elsewhere. See `docs/spec/tools/debug-sink-write-guard.md` §4.

**Provenance:** `docs/provenance/core/504-debug-sink-sequence.md` (Jack's own design; reference
axis `none` — the reference's own `--debug` output has no sequence field and is pinned unmodified
at `conformance/fixtures/agents/startup-log.txt`).

**Out of scope:** `<config-home>/debug/judge-capture.jsonl`
(`crates/jack-dynmem/src/judge_capture.rs`) and `<config-home>/debug/sage-write-audit.jsonl`
(`crates/jack-sage/src/write_audit.rs`) are JSONL diagnostics under the same directory. They are
**not** sequence-stamped.

---

## 4. Commands (subcommands)
`--help` lists the subcommands. Each has its own `--help`:

| Command | Purpose | Disposition | Grounding |
|---|---|---|---|
| `agents [options]` | List configured agents | implemented | `TopSubcommand::Agents` — `main.rs:727`, dispatched at `main.rs:890`; roster `dump.rs:846` `agent_roster()` (#169) — User/Plugin/Built-in groups |
| `auth` | Manage authentication (`login`, `logout`, `status`, `help`) | dropped-with-ruling | operator ruling 2026-10-14 (`docs/surface-plan.md` §RULING); refused by name — variant `main.rs:700`, reason `main.rs:829` |
| `doctor` | Check the health of the auto-updater | dropped-with-ruling | #155 bucket D (`docs/surface-scope.md`); refused by name — variant `main.rs:691`, reason `main.rs:823` |
| `install [options] [target]` | Install native build (`stable`, `latest`, or specific version) | dropped-with-ruling | #155 bucket D (`docs/surface-scope.md`); refused by name — variant `main.rs:687`, reason `main.rs:817` |
| `mcp` | Configure and manage MCP servers (`add`, …) | implemented | `TopSubcommand::Mcp` — `main.rs:718`, dispatched at `main.rs:975` to `mcp_cmd.rs` (`list`/`add` act; `remove`/`add-json`/`serve` accepted-and-ignored). The variant is `#[cfg(feature = "live-transport")]` and `default = []` (`crates/jack-cli/Cargo.toml`), so the default rustc-1.87 build has no `mcp`; the release artifact this gate reads is built with it. One `mcp` leaf stays declared: `subcommand\|mcp/add-from-claude-desktop` and its level-3 twin in `conformance/surface-gaps.txt` — architect-ruled permanent DECLARED-MISSING (#170) |
| `plugin` \| `plugins` | Manage plugins (`install`, `enable`, `disable`, …) | surface-only-pending | present, REFUSES BY NAME (#172, routed scope: presence not discovery) — `TopSubcommand::Plugin` (`main.rs:748`, visible, `visible_alias = "plugins"`), dispatched at `main.rs:980`; refusal `plugin_cmd.rs:197` `run` → `refusal` (`:125`); implementation tracked in milestone 10 Plugins (#158–#161) |
| `setup-token` | Set up a long-lived authentication token | dropped-with-ruling | #155 bucket D (`docs/surface-scope.md`); refused by name — variant `main.rs:693`, reason `main.rs:826` |
| `update` | Check for updates and install if available | implemented | #299 — no longer bucket D: `TopSubcommand::Update` ACTS on a signed manifest (fetch, verify, versioned flip, `--check`/`--now`/`--rollback`) instead of refusing; dispatched at `main.rs:2057` ahead of the bucket-D block |

**Disposition (commands).** `main.rs:NNN` cites the `TopSubcommand` variant that carries the
command; a refusal cites both that variant and the `refused_reason()` arm that makes the shipped
binary refuse it **by name** (non-zero exit + a reason naming what Jack does instead, `#155` bucket
D) — there is no `RefusedCommand` type. `gap` names a command with no `Subcommand` variant at all,
declared `core-planned` in `conformance/surface-gaps.txt`; no §4 row carries `gap` at this
revision. `implemented` names a command that ACTS rather than refuses (`agents`, `mcp`).
**`surface-only-pending`** names a command whose surface is present and whose `--help` renders
while its implementation is still scoped — the Grounding cell says whether it **refuses by name**
or is **accepted-and-ignored**, and presence is not a ruling that the feature was dropped. The
`auth` ruling is the operator's 2026-10-14 decision (`docs/surface-plan.md`): Jack fronts no LLM
account, so login/logout/token flows are a permanent non-goal.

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

The sanctioned probe (`…/tasks/probe-reference.sh`) execs the observed CLI `run.sh`, which sources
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
actually runs. Per the project's fixture-pinning rule ("if the oracle advances, the fixtures must be
re-captured … that is what 'stick to our current version' means"), `reference.lock` has been
re-pinned to `77c0428` in this change so the lock matches the oracle. **Escalate to the
Architect** — other sessions building against the old pin should know the oracle moved, and any
fixtures captured before this date need re-capture.

---

## 9. Open questions / not reproduced

- **`claude` alias.** Must Jack answer to `claude`? *(Assumed no; Jack is `jack`. Needs a
  decision if argv compatibility under that name matters.)*
- **Subcommand runtime behaviour** (`auth login`, `doctor`, `install`, `update`,
  `setup-token`, `mcp add`, `plugin install`, `agents`) — pinned only as *grammar + `--help`*
  here. Implementing vs stubbing each is a scoping decision for the Architect.
- **Runtime (non-parser) exit codes** — not reproduced; see §5 note.
- **Interactive-mode behaviour with no args** (TUI) — observed only that it *starts* an
  interactive session; its behaviour is the TUI spec's job.
- **`--json-schema` in an interactive session — observed.** The observed help text does
  **not** qualify the flag with `--print` (unlike `--fallback-model`), so the contract is silent on
  interactive mode; the §3 note at `c05ab967` therefore *records* what the CLI did at that rev
  (validated at startup in every mode, enforced on `-p` turns only, and silently dropped by the
  interactive launch). **The silence was ruled out**: an interactive launch emits
  `ignored: --json-schema is print-only` on stderr for a supplied flag it cannot honour; the flag
  stays accepted (no error). Forwarding the schema so it
  constrains each interactive turn — option (b) — is **declined**. Authority: **Supervisor ruling
  under fleet precedent — not an Operator ruling.** The notice is **observed** at `db3a28b7`
  (merge) / `c63d457e` (branch head, tree-identical): `crates/jack-cli/src/main.rs:1682` prints
  it, and `interactive_announces_each_flag_it_cannot_honour` (`cli.rs:1450-1451`) asserts exact-line
  equality against real child stderr for all four notices; its negative partner
  `print_run_does_not_announce_those_flags` (`:1490-1491`) asserts no notice at all on the print path.
