# Provenance — session

Observation-backed provenance for the **session** area (spec: `docs/spec/session/`). Append-only; add a row for each behavior. Part of the split index at `docs/provenance.md`.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-04 | Session transcript path = `projects/<slug>/<session-id>.jsonl`; slug = cwd with `/`→`-` | controlled `-p` run, filesystem diff (S1) | `docs/spec/session/session-store.md` §1 | `session/session-layout.json` |
| 2026-10-04 | Transcript is append-only JSON Lines; record types `queue-operation`/`user`/`assistant`/`last-prompt` + their field sets | read the created `.jsonl` (S1, S2) | §3 | `session/transcript.jsonl`, `session/session-layout.json` |
| 2026-10-04 | `parentUuid` chains records across turns (`uuid` → next `parentUuid`) | read the created `.jsonl` (S1, S2) | §3.1 | `session/transcript.jsonl` |
| 2026-10-04 | Message shapes incl. assistant `tool_use` block and the `user` `tool_result` record with record-level `toolUseResult` (`stdout`/`stderr`/`interrupted`/`isImage`/`noOutputExpected`) + `sourceToolAssistantUUID` | one tool-using `-p` turn, read transcript (S2) | §4 | `session/transcript.jsonl` |
| 2026-10-04 | `--resume <id>` appends in place; `--fork-session` copies parent records to a new file; `-c` continues newest-by-mtime; `--no-session-persistence` writes no file | executed each flag, diffed `projects/` (S1,S3,S4,S5) | §5 | `session/resume-errors.json` |
| 2026-10-04 | Resume error contract: nonexistent→`No conversation found…`; non-uuid→`Error: --resume requires a valid session ID…`; existing `--session-id`→`Error: Session ID … is already in use.` (all exit 1, stderr) | executed each case (S6) | §6 | `session/resume-errors.json` |
| 2026-10-04 | `sessions/` holds a live registry `<pid>.json` (+ legacy `<uuid>` `pid=…\nstarted=…`), not transcripts | read-only listing of an established home | §8 | `session/live-registry.json` |
| 2026-10-04 | `history.jsonl` = interactive prompt history (keys `display`/`pastedContents`/`timestamp`/`project`/`sessionId`); NOT written by `-p` runs | established home tail (read-only) + fresh-home negative (S1–S6) | §7 | `session/session-layout.json` |
| 2026-10-04 | Per-session stores: `file-history/<sid>/<hash>@vN`, `projects/<slug>/<sid>/tool-results/*.txt`, `projects/<slug>/memory/` | listings of scratch + established homes | §9 | `session/session-layout.json` |
| 2026-10-04 | Transcript records already written survive an abrupt `SIGKILL` of a resumed turn; a later `--resume <id>` reconstructs the full prior context (model answered a code word established two turns earlier) | ran the reference entrypoint with a controlled `CLAUDE_CONFIG_DIR`: turn 1 established a fact, a resumed turn was `kill -9`ed after its user record was written, a third `--resume` returned the turn-1 fact | §2, §5 | `session/resume-errors.json` |
| 2026-10-04 | Session **resume preserves context** (feeds #71): a codeword planted in t1 (`--session-id`) is **recalled in t2** (`--resume <id>`, new process) -> `ZEBRA-42`. Observable pass condition for #69: a resumed turn answers about a fact only the earlier turn established | reference entrypoint; plant-then-resume | `docs/spec/session/resume.md` §1 | `session/resume.json` |
| 2026-10-04 | Hidden surface `jack --dump-session [--json]` (#70): resolves `{session_id,project_slug,transcript_path,cwd}` — slug = cwd with `/`→`-` (§1), session id = newest `*.jsonl` in `projects/<slug>/` (the §5 continue-by-mtime rule), `null` when none exists | Surface exercised against a scratch store; the exact "newest" tie-break / no-session representation is not yet reference-pinned | `docs/spec/session/session-store.md` §1, §5 | — (fixture pending #70) |

