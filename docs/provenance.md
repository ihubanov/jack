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
| 2026-10-04 | Reference advanced from pinned `a0e912ac` to running `77c0428`; `reference.lock` re-pinned | `--version` stamp + `git rev-parse HEAD` (metadata) | §8 | `cli-exit-codes.json` meta |
| 2026-10-04 | `Tool` trait seam (name/description/schema/call→Outcome), `ToolContext`, `ToolSet` — **no behavior**, Jack's own design (plan §5 names `Tool` as a seam) | Design, not observed — reproduces no reference behavior, so no fixture is owed at the seam; per-tool behavior is captured at M2 | — | — |
| 2026-10-04 | Permission model shape (`Decision` allow/deny/ask, `WorkspaceTrust`, `PermissionRule`, `DangerousPattern`, `PermissionEngine`) — **no behavior**, Jack's own design (plan §3/§5) | Design, not observed — matching/pattern semantics are engine behavior, captured at M2 | — | — |
| 2026-10-04 | `Provider` seam (`Provider::stream` → `EventStream`, `Event`, `Quirks`, wire-neutral `Request`/`Message`/`ContentBlock`) — **no behavior**, Jack's own design (plan §5 names `Provider`, `Event`, `Quirks` as seams) | Design, not observed — wire translation is adapter behavior, captured per request/response against the running reference at M1 | — | — |
| 2026-10-04 | Core seams (`Agent`/`AgentConfig`, `TurnOutcome` stop conditions) — **no behavior**, Jack's own design (plan §5 names the turn engine and stop conditions as core concerns) | Design, not observed — the loop's behavior is captured at M1 (one streamed turn + HTTP fixture) | — | — |
| 2026-10-04 | `jack` CLI entrypoint: `Usage: jack …` banner, `-p/--print`, positional `[prompt]`; program name `jack` (the one intentional divergence) | Reuses the already-observed surface — spec page §1–§3 | `docs/spec/core/cli-surface.md` §1–§3 | `conformance/fixtures/core/cli-help.txt` |
| 2026-10-04 | Provider turn model: fold `Event` frames (text deltas, tool-call deltas rejoined by id, usage, stop) into an `AssistantTurn` — **no behavior**, Jack's own wire-neutral design (plan §5) | Design, not observed — assembly over Jack's own `Event` type; no reference behavior reproduced | — | — |
| 2026-10-04 | `Quirks::stream_plan` policy: force the non-streaming path when `no_stream_toolcalls` and the turn advertises tools — **policy only**, consuming the already-observed vLLM quirk (plan §3) | Derived from the observed vLLM no-tool-use-in-stream quirk; the canonical wire observation + fixture are owed by #8 (jack-spec) | `docs/spec/provider-*.md` (#8, pending) | `conformance/fixtures/provider/*` (#13, pending) |
| 2026-10-04 | Sandbox seam (`Sandbox` trait, `SandboxSpec`, `Availability`, `NoopSandbox`) — **no behavior**, Jack's own design (plan §5/§6.3 names the sandbox trait as a swappable seam) | Design, not observed — confinement behavior (namespaces/Landlock/seccomp) is the M2 backend, captured against the running reference then | — | — |
| 2026-10-04 | Agent turn loop (`Agent::run`: stream → assemble → run tools → feed results → repeat) over `dyn Provider`, plus the `ToolRunner` seam and `StubProvider` test double — **no behavior**, Jack's own design (plan §5) | Design, not observed — loop policy is Jack's; the wire behavior it drives is captured per request/response against the running reference at M1 | — | — |
| 2026-10-04 | Stop-gates (§3): `StopCondition::StreamedToolCallLost` (a streamed ToolUse stop with no tool call) and `StopCondition::NarratedToolCall` (narrate-and-stop caught directly, not via a second model call) | Derived from the observed vLLM no-tool-use-in-stream and narrate-and-stop landmines (plan §3); the canonical wire observations + fixtures are owed by #8 (jack-spec) | `docs/spec/provider-*.md` (#8, pending) | `conformance/fixtures/provider/*` (#13, pending) |

## Attribution

Jack contains no Anthropic source code. It reimplements observed behavior of a CLI that is
itself derived from Anthropic's proprietary product. Upstream LICENSE/NOTICE text is retained
for transparency where required. See `JACK_REWRITE_PLAN.md` §2.
