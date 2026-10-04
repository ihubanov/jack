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

## Attribution

Jack contains no Anthropic source code. It reimplements observed behavior of a CLI that is
itself derived from Anthropic's proprietary product. Upstream LICENSE/NOTICE text is retained
for transparency where required. See `JACK_REWRITE_PLAN.md` §2.
