# Provenance log

Jack is a **clean-room** reimplementation. This file is the evidence trail proving that
nothing in `jack/` was copied from the `claude-local` source tree.

## Rule

For every behavior Jack implements, record **what observation established it** — a captured
fixture, a CLI help-text capture, a socket trace, or a written spec — and **never** cite a
file from the reference source tree as the basis for implementation.

Implementers must not read the reference source while writing Rust. If a behavior is
unclear, probe the *running* reference binary and write the observation down here (or in
`docs/spec/`), then implement from that.

## Log

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-04 | CLI program name is `claude`; usage synopsis `Usage: claude [options] [command] [prompt]` | executed `node dist/cli.mjs --help` (stdout) | `docs/spec/core/cli-surface.md` §1 | `conformance/fixtures/core/cli-help.txt` |
| 2026-10-04 | Full flag surface (50 option entries; `--chrome`/`--no-chrome` share a table row) + per-flag semantics | executed `--help` / `<cmd> --help` (stdout) | §3, §4 | `cli-help.txt`, `cli-subcommands-help.txt` |
| 2026-10-04 | `--version` prints `1.0.0-local+g77c04285d.20261004 (Claude Code)`, exit 0; `-v` **and** `-V` alias it | executed `--version` / `-v` / `-V` | §3.1 | `cli-version.txt`, `cli-exit-codes.json` |
| 2026-10-04 | Unknown option → stderr `error: unknown option '<flag>'`, exit 1 | executed `--badflag` (stderr+exit) | §6 | `cli-exit-codes.json` |
| 2026-10-04 | Invalid choice → stderr `… argument 'X' is invalid. Allowed choices are …`, exit 1 | executed `--output-format xml -p hi` | §6 | `cli-exit-codes.json` |
| 2026-10-04 | Missing option arg → stderr `error: option '--model <model>' argument missing`, exit 1 | executed `--model` | §6 | `cli-exit-codes.json` |
| 2026-10-04 | Unrecognized first token is treated as a **prompt** (runs a turn, exit 0) — not a parser error | executed `frobnicate` (nondeterministic model stdout) | §2 | `cli-exit-codes.json` (`unknown-subcommand`) |
| 2026-10-04 | The `run.sh` launcher **suppresses the CLI's stderr**; the entrypoint is the oracle for parser diagnostics | compared `probe-reference.sh --badflag` vs direct entrypoint | §7 | `cli-exit-codes.json` |
| 2026-10-04 | Reference advanced from pinned `a0e912ac` to running `77c0428`; `reference.lock` re-pinned | `--version` stamp + `git rev-parse HEAD` (metadata) | `cli-surface.md` §8 | `cli-exit-codes.json` meta |
| 2026-10-04 | `Tool` trait seam (name/description/schema/call→Outcome), `ToolContext`, `ToolSet` — **no behavior**, Jack's own design (plan §5 names `Tool` as a seam) | Design, not observed — reproduces no reference behavior, so no fixture is owed at the seam; per-tool behavior is captured at M2 | — | — |
| 2026-10-04 | Permission model shape (`Decision` allow/deny/ask, `WorkspaceTrust`, `PermissionRule`, `DangerousPattern`, `PermissionEngine`) — **no behavior**, Jack's own design (plan §3/§5) | Design, not observed — matching/pattern semantics are engine behavior, captured at M2 | — | — |
| 2026-10-04 | `Provider` seam (`Provider::stream` → `EventStream`, `Event`, `Quirks`, wire-neutral `Request`/`Message`/`ContentBlock`) — **no behavior**, Jack's own design (plan §5 names `Provider`, `Event`, `Quirks` as seams) | Design, not observed — wire translation is adapter behavior, captured per request/response against the running reference at M1 | — | — |
| 2026-10-04 | Core seams (`Agent`/`AgentConfig`, `TurnOutcome` stop conditions) — **no behavior**, Jack's own design (plan §5 names the turn engine and stop conditions as core concerns) | Design, not observed — the loop's behavior is captured at M1 (one streamed turn + HTTP fixture) | — | — |
| 2026-10-04 | `jack` CLI entrypoint: `Usage: jack …` banner, `-p/--print`, positional `[prompt]`; program name `jack` (the one intentional divergence) | Reuses the already-observed surface — spec page §1–§3 | `docs/spec/core/cli-surface.md` §1–§3 | `conformance/fixtures/core/cli-help.txt` |
| 2026-10-04 | Provider turn model: fold `Event` frames (text deltas, tool-call deltas rejoined by id, usage, stop) into an `AssistantTurn` — **no behavior**, Jack's own wire-neutral design (plan §5) | Design, not observed — assembly over Jack's own `Event` type; no reference behavior reproduced | — | — |
| 2026-10-04 | `Quirks::stream_plan` policy: force the non-streaming path when `no_stream_toolcalls` and the turn advertises tools — **policy only**, consuming the already-observed vLLM quirk (plan §3) | Derived from the observed vLLM no-tool-use-in-stream quirk; the canonical wire observation + fixture are owed by #8 (jack-spec) | `docs/spec/provider-*.md` (#8, pending) | `conformance/fixtures/provider/*` (#13, pending) |
| 2026-10-04 | Sandbox seam (`Sandbox` trait, `SandboxSpec`, `Availability`, `NoopSandbox`) — **no behavior**, Jack's own design (plan §5/§6.3 names the sandbox trait as a swappable seam) | Design, not observed — confinement behavior (namespaces/Landlock/seccomp) is the M2 backend, captured against the running reference then | — | — |
| 2026-10-04 | Linux confinement backend (spike #21): `LinuxSandbox` — Landlock filesystem ruleset + seccomp network deny behind `feature = "linux-sandbox"` — **OS capability, no reference behavior reproduced** | Landlock/seccomp are kernel facilities; the assertion is the in-crate test `confined_child_cannot_escape_declared_roots` (a confined shell cannot read outside its declared roots), not any reference observation | — | — |

| 2026-10-04 | Config home = `CLAUDE_CONFIG_DIR` if set, else `$HOME/.claude-local` | `--debug` runs E1/E2; created-tree diff | `docs/spec/config/config-resolution.md` §1 | `config/config-home-layout.txt` |
| 2026-10-04 | Settings layers: managed `/etc/claude-code/managed-settings.json`, user `<home>/settings.json`, project `<cwd>/.claude-local/settings.json`, local `<cwd>/.claude-local/settings.local.json` | `--debug` path log (E1/E4) | §2 | `config/settings-layers.txt` |
| 2026-10-04 | Managed content dir = `/etc/claude-code/.claude-local/` (e.g. `skills`) | `--debug` "Loading skills from" (E1/E4) | §2 | `config/settings-layers.txt` |
| 2026-10-04 | Project settings resolve from **cwd only** — no ancestor/git-root walk | E5b, E5c `--debug` path log | §3 | `config/project-root-no-walk.txt` |
| 2026-10-04 | Legacy `.claude/settings.json` (project) is **not** read; only `.claude-local/` | E5a `--debug` path log | §4 | `config/legacy-claude-not-read.txt` |
| 2026-10-04 | Config-home layout: `.claude.json` (atomic tmp+rename), `projects/<slug>` (`/`→`-`), sessions/, plugins/, backups/, debug/ | filesystem diff after E1 | §5 | `config/config-home-layout.txt` |
| 2026-10-04 | XDG: `~/.cache/claude-cli-nodejs/<slug>/`, `~/.local/share/claude-local/` | filesystem diff after E2 | §6 | `config/config-home-layout.txt` |
| 2026-10-04 | Launcher `run.sh --profile NAME` loads `<reftree>/.env.NAME` (missing → `Error: … not found`, exit 1) | executed `probe-reference.sh --profile testprof --version` | §7 | `config/env-profile-probe.txt` |
| 2026-10-04 | Env surface in effect: `ANTHROPIC_*` (wire/auth), `CLAUDE_CONFIG_DIR`, `CLAUDE_CODE_*` | env dump in the reference's shell (values redacted) | §8 | `config/env-vars-present.txt` |
| 2026-10-04 | Entrypoint binds UDS inbox at `/tmp/claude-local-<uid>/<pid>.sock` | `--debug` `[uds] inbox bound` (E1) | §9 | `config/settings-layers.txt` |
| 2026-10-04 | Tools are declared to the model as a top-level `tools` array (`name`/`description`/`input_schema`) in the `POST /v1/messages` body | captured request body via local gateway at `ANTHROPIC_BASE_URL` | `docs/spec/tools/tool-set.md` §1 | `tools/request-shape.json` |
| 2026-10-04 | Default built-in tool set = 29 tools, with names, descriptions and input schemas | parsed from the captured `tools` array | §2 | `tools/tools.json` |
| 2026-10-04 | Union/nested param shapes (e.g. `SendMessage.message` string-or-object; `AskUserQuestion.questions`) | same capture (`input_schema` inspection) | §2.1 | `tools/tools.json` |
| 2026-10-04 | Session transcript path = `projects/<slug>/<session-id>.jsonl`; slug = cwd with `/`→`-` | controlled `-p` run, filesystem diff (S1) | `docs/spec/session/session-store.md` §1 | `session/session-layout.json` |
| 2026-10-04 | Transcript is append-only JSON Lines; record types `queue-operation`/`user`/`assistant`/`last-prompt` + their field sets | read the created `.jsonl` (S1, S2) | §3 | `session/transcript.jsonl`, `session/session-layout.json` |
| 2026-10-04 | `parentUuid` chains records across turns (`uuid` → next `parentUuid`) | read the created `.jsonl` (S1, S2) | §3.1 | `session/transcript.jsonl` |
| 2026-10-04 | Message shapes incl. assistant `tool_use` block and the `user` `tool_result` record with record-level `toolUseResult` (`stdout`/`stderr`/`interrupted`/`isImage`/`noOutputExpected`) + `sourceToolAssistantUUID` | one tool-using `-p` turn, read transcript (S2) | §4 | `session/transcript.jsonl` |
| 2026-10-04 | `--resume <id>` appends in place; `--fork-session` copies parent records to a new file; `-c` continues newest-by-mtime; `--no-session-persistence` writes no file | executed each flag, diffed `projects/` (S1,S3,S4,S5) | §5 | `session/resume-errors.json` |
| 2026-10-04 | Resume error contract: nonexistent→`No conversation found…`; non-uuid→`Error: --resume requires a valid session ID…`; existing `--session-id`→`Error: Session ID … is already in use.` (all exit 1, stderr) | executed each case (S6) | §6 | `session/resume-errors.json` |
| 2026-10-04 | `sessions/` holds a live registry `<pid>.json` (+ legacy `<uuid>` `pid=…\nstarted=…`), not transcripts | read-only listing of an established home | §8 | `session/live-registry.json` |
| 2026-10-04 | `history.jsonl` = interactive prompt history (keys `display`/`pastedContents`/`timestamp`/`project`/`sessionId`); NOT written by `-p` runs | established home tail (read-only) + fresh-home negative (S1–S6) | §7 | `session/session-layout.json` |
| 2026-10-04 | Per-session stores: `file-history/<sid>/<hash>@vN`, `projects/<slug>/<sid>/tool-results/*.txt`, `projects/<slug>/memory/` | listings of scratch + established homes | §9 | `session/session-layout.json` |
| 2026-10-04 | `--disallowedTools <name>` / settings `permissions.deny ["Bash"]` → tool call fails as unknown tool (`<tool_use_error>Error: No such tool available: Bash</tool_use_error>`, no `permission_denials` entry) | executed with/without the flag, read transcript+result | `docs/spec/perm/permission-model.md` §3.1 | `perm/deny-outcomes.json`, `perm/tool-surface-controls.json` |
| 2026-10-04 | Scoped settings deny `permissions.deny ["Bash(echo:*)"]` → tool stays, matching call refused (`Permission to use Bash with command echo deny-scoped has been denied.`) + `permission_denials` entry | executed, read transcript+result | §3.2 | `perm/deny-outcomes.json` |
| 2026-10-04 | Bash reaching outside the session working dirs is blocked (`… was blocked. For security, Claude Code may only list files in the allowed working directories for this session: '<cwd>'.`) + `permission_denials` entry | executed `ls -la <path-outside-cwd>` | §3.3 | `perm/deny-outcomes.json` |
| 2026-10-04 | `--allowedTools Read` does NOT restrict other tools (Bash still runs) — allow list, not whitelist | executed, read result | §2 | `perm/tool-surface-controls.json` |
| 2026-10-04 | `permission_denials` result field = array of `{tool_name, tool_use_id, tool_input}`; empty when nothing denied | result JSON of P3–P8 | §4 | `perm/deny-outcomes.json` |
| 2026-10-04 | `toolUseResult` is an object on success (`{stdout,stderr,interrupted,isImage,noOutputExpected}`) and a **string** `"Error: "+content` on error/deny | read transcripts of success + deny runs | §5 | `perm/deny-outcomes.json` |
| 2026-10-04 | Workspace trust + persistent per-project allow list live in `.claude.json` `projects["<cwd>"]`: `hasTrustDialogAccepted` (bool), `allowedTools` (array) | read-only inspection of established `.claude.json` | §6 | `perm/README.md` |
| 2026-10-04 | Safe Bash runs under `default`/`bypassPermissions`/`dontAsk`/`plan`/`acceptEdits` in `--print`; trust dialog skipped with `--print` | executed each mode; `--help` text | §1 | `perm/tool-surface-controls.json` |
| 2026-10-04 | Hook config schema: settings `hooks: {"<Event>":[{"hooks":[{"type":"command","command","timeout"}]}]}`; events in use `SessionStart`/`SessionEnd` | read-only inspection of a live settings.json | `docs/spec/hooks/hook-events.md` §1 | `hooks/hooks-config-schema.json` |
| 2026-10-04 | Command hooks receive event JSON on stdin; six events fire in order `SessionStart→UserPromptSubmit→PreToolUse→PostToolUse→Stop→SessionEnd` | configured dump hooks, ran one tool-using `-p` turn | §2, §3 | `hooks/hook-payloads.json` |
| 2026-10-04 | Per-event payload fields: common `{session_id,transcript_path,cwd,hook_event_name}` + `source` / `prompt` / `{tool_name,tool_input,tool_use_id}` / `{tool_response}` / `{stop_hook_active,last_assistant_message}` / `reason` | captured each hook's stdin | §3 | `hooks/hook-payloads.json` |
| 2026-10-04 | `--include-hook-events` emits `system`/`hook_started` + `system`/`hook_response` stream records (`hook_id`,`hook_name`,`hook_event`,`exit_code`,`outcome`,…) | ran with `--output-format stream-json --include-hook-events --verbose` | §4 | `hooks/stream-hook-events.json` |
| 2026-10-04 | `--print` + `--output-format stream-json` requires `--verbose` (else exit 1, `Error: … requires --verbose`) | executed without `--verbose` | §4 | `hooks/stream-hook-events.json` (`cli_error_recorded`) |
| 2026-10-04 | SessionStart hook is the session-registration step producing `sessions/<pid>.json` | live settings maps SessionStart→register.sh; registry entries exist (#3 §8) | §5 | `hooks/hooks-config-schema.json` |
| 2026-10-04 | MCP transport config shapes: stdio `{command,args}`, sse `{type:"sse",url}`, http `{type:"http",url}` | configured each via `--mcp-config`, read stream init | `docs/spec/mcp/mcp-client.md` §1 | `mcp/discovery.json` |
| 2026-10-04 | MCP stdio handshake: `initialize`(id 0, protocolVersion 2025-11-25, clientInfo name `claude-code`, caps `roots`+`elicitation`) → `notifications/initialized` → `tools/list`(1) → `prompts/list`(2) → `resources/list`(3) | probe stdio server logging every JSON-RPC line | §2, §3 | `mcp/handshake.json`, `mcp/probe-server-traffic.log` |
| 2026-10-04 | `system/init` stream record carries `mcp_servers:[{name,status}]` (`connected`/`failed`) | run with a live + two unreachable servers | §4 | `mcp/discovery.json` |
| 2026-10-04 | MCP tools are named `mcp__<server>__<tool>` and are DEFERRED (not in the top-level `tools` array; loaded via `find_tools`) | captured model request (29 tools, no mcp__); real-gateway run loaded via find_tools | §5 | `mcp/bridging.json` |
| 2026-10-04 | `mcp__<server>__<tool>` call → MCP `tools/call {name:<tool>,arguments:<input>,_meta:{claudecode/toolUseId,progressToken}}`; result content passes back verbatim | probe server logged the tools/call it received | §6 | `mcp/bridging.json` |
| 2026-10-04 | Agent turn loop (`Agent::run`: stream → assemble → run tools → feed results → repeat) over `dyn Provider`, plus the `ToolRunner` seam and `StubProvider` test double — **no behavior**, Jack's own design (plan §5) | Design, not observed — loop policy is Jack's; the wire behavior it drives is captured per request/response against the running reference at M1 | — | — |
| 2026-10-04 | Stop-gates (§3): `StopCondition::StreamedToolCallLost` (a streamed ToolUse stop with no tool call) and `StopCondition::NarratedToolCall` (narrate-and-stop caught directly, not via a second model call) | Derived from the observed vLLM no-tool-use-in-stream and narrate-and-stop landmines (plan §3); the canonical wire observations + fixtures are owed by #8 (jack-spec) | `docs/spec/provider-*.md` (#8, pending) | `conformance/fixtures/provider/*` (#13, pending) |
| 2026-10-04 | Model call = `POST /v1/messages?beta=true`, JSON; headers incl. `anthropic-version: 2023-06-01`, `anthropic-beta: interleaved-thinking-2025-05-14,context-management-2025-06-27,prompt-caching-scope-2026-01-05,effort-2025-11-24`, `user-agent: claude-cli/<ver> (external, cli)` | logging forward-proxy between reference and real gateway | `docs/spec/provider/wire-format.md` §1 | `provider/request-wire.json` |
| 2026-10-04 | Request body keys `model,messages,system,tools,metadata,max_tokens,thinking,context_management,reasoning_effort,chat_template_kwargs,output_config,stream`; `system` is a LIST of text blocks; `stream:true`; `thinking:{type:adaptive}` | proxy-captured request body | §2 | `provider/request-wire.json` |
| 2026-10-04 | Response is Anthropic Messages SSE: `message_start`/`content_block_start`/`content_block_delta`/`content_block_stop`/`message_delta`/`message_stop` (snake_case) | proxy-captured raw SSE | §3 | `provider/sse-frame-catalog.json` |
| 2026-10-04 | Content-block variants: text(`text_delta`)/thinking(`thinking_delta`)/tool_use(start w/ id+name+input, `input_json_delta` partial_json) | tool-turn SSE (`input_json_delta` spelling the Bash args) | §3.1 | `provider/sse-tool-turn.sse` |
| 2026-10-04 | Streaming returned the tool call correctly here (`stop_reason:tool_use` + `input_json_delta`); the plan's "no tool_use in stream" quirk did NOT reproduce in this env | two captured turns | §5 | `provider/sse-tool-turn.sse` |
| 2026-10-04 | Peer inbox = UDS `/tmp/claude-local-<uid>/<pid>.sock` (0600); official peers use `/run/user/1000/cc-socks/<pid>.sock`; path recorded in `sessions/<pid>.json` | held a session alive, read registry + probed the socket | `docs/spec/peer/peering.md` §1,§2 | `peer/registry.json`, `peer/addressing.json` |
| 2026-10-04 | Peering socket protocol = newline-delimited JSON with a `type` field: `{"type":"ping"}`→`{"type":"pong"}`; unknown type→`{"type":"receipt","status":"error","reason":"unrecognised frame"}`; no greeting on connect | raw UDS probes of a live inbox | §3 | `peer/socket-probe.log`, `peer/peering-socket.json` |
| 2026-10-04 | `SendMessage`/`ListPeers` use a file-based teammate inbox `<config-home>/teams/<team>/inboxes/<name>.json` (JSON array {from,text,summary,timestamp,read}), NOT the raw UDS socket; `ListPeers` ignores a synthetic registry entry (no liveness) | ran a -p turn messaging a synthetic peer; verified the inbox file | §4 | `peer/sendmessage-routing.json`, `peer/team-inbox.json` |
| 2026-10-04 | `peering/export-log.jsonl` = one object per exported peer message with `from,to,toKind,preview,digest,bytes,redactions,at,cwd` | read-only inspection of an established config home | §5 | `peer/export-log-shape.json` |

## Attribution

Jack contains no Anthropic source code. It reimplements observed behavior of a CLI that is
itself derived from Anthropic's proprietary product. Upstream LICENSE/NOTICE text is retained
for transparency where required. See `JACK_REWRITE_PLAN.md` §2.
