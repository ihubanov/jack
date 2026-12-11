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

# Provenance — session — #114 the resume keeps its transcript handle open

A launch with NO transcript must not create one: a session exited without typing otherwise leaves a
0-byte `<id>.jsonl` for ever and the resume list fills with `(empty session)` rows (#896). A **resume
or fork of an existing transcript** is the other half and stays EAGER — the append handle is opened
at session open, so the session holds that fd for its whole life.

That asymmetry is what makes an in-place `/resume` switch possible: the switch releases the left
session's fd *and* its exclusive lock so the old session becomes openable elsewhere (#763), and a
handle that was never opened leaves nothing to release. gate141 asserts it positively — A's
`<id>.jsonl` is in the child's `/proc/<pid>/fd` before the switch and gone after it — so a tree that
opens nothing fails the precondition at `tui_pty.rs` "the child must have A's transcript OPEN before
the switch".

Observed on this tree: taking the lazy-only side turned `create`/`resume` into a single
`Mutex::new(None)` start, which reproduced that panic in 3.65 s (`G141_RC=101`). Restoring the
`path.is_file()` conditional puts the fd back and the gate passes. The store-level guard
`resume_opens_the_existing_transcript_at_open_time` (appends to the existing file rather than
replacing it) passes too, and gate141 then held for **5 consecutive runs** (2.9-5.8 s each) rather
than once — the eager open is on the same path the resume's first record appends
through, so it cannot truncate.

The store-level test is the cheap half: an empty handle would still WRITE correctly, so the only
observable difference is the release path — which is why the pty gate, not the unit test, is the one
that actually fails without the eager open.

# Provenance — session

Observation-backed provenance for the **session** area. Append-only; part of the split index at
`docs/provenance.md`.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-10 | A resume reclaims dead subtask leases **before** the restored-note idempotency guard, so a SECOND resume still returns a killed worker's `running` row to `Open` instead of reporting it live and CAS-refusing it | Observed shape: `restore_todos_from_graph` (`crates/jack-cli/src/turn.rs`) computed `already` from `RESTORED_TODOS_HEADER` and returned early, leaving `reclaim_dead_leases(path)` below it — so the graph-side reclaim was skipped exactly whenever the transcript already carried the note. Fix: the call moved above the guard, because the reclaim is about the GRAPH (needed by every resume) and the note is about the TRANSCRIPT (only the first). Witness: the pty test `a_second_resume_still_reclaims_a_stale_subtask` (`crates/jack-cli/tests/graph_resume_610.rs`) writes an EXPIRED lease with a LIVE pid, so the reclaim is proven expiry-driven rather than a lazy liveness check, and asserts the row replays back to `Open` | `docs/spec/session/graph-resume.md` | `session/graph-resume-kill.jsonl` |

# Provenance — session — #232 session rewind on-disk format (H-07S)

The persisted format that backs `/rewind` (register row **H-07S**, "transcript/session on-disk
format: resume + rewind"). `resume` was already pinned (`docs/spec/session/resume.md`); this pins the
**rewind** half — the file-snapshot store and the checkpoint record — which
`docs/provenance/tools/232-code-restore.md` recorded as *"no reference-captured … store layout exists
to pin against"*. Method: read-only inspection of the observed CLI's own config home + one controlled
`-p` negative. See `docs/spec/session/rewind.md`, fixture `session/file-history.json`.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-19 | Rewind store is `<config-home>/file-history/<session-id>/<hash>@v<version>`; **flat** layout; `<hash>` = first 16 hex of `sha256(absolute path)` (verified against two paths), `@v<version>` = a **per-file** edit counter, entry content = the file's full bytes at that version | read-only listing + content read of an established config home; `sha256(path)[:16]` recomputed and matched | `docs/spec/session/rewind.md` §2 | `session/file-history.json` §`store` |
| 2026-10-19 | Transcript checkpoint record `type: "file-history-snapshot"` = `{type, messageId, snapshot:{messageId, trackedFileBackups:{<abs path>:{backupFileName:"<hash>@vN", version, backupTime}}, timestamp}, isSnapshotUpdate}`; `backupFileName` is exactly the store entry name (the checkpoint→bytes link); `snapshot.messageId` may differ from the top-level `messageId` | read-only scan of an interactive session transcript (~200 such records; `trackedFileBackups` 0–64 paths; both `isSnapshotUpdate` values seen) | §3 | `session/file-history.json` §`record` |
| 2026-10-19 | **Checkpointing is interactive-only**: a `-p` turn that edited files with `Write`+`Edit` (file `v0`→`v2`) wrote **zero** `file-history-snapshot` records and created **no** `file-history/<sid>/` dir | controlled `-p` run through `/tmp/jack-fleet/probe-run` (S7); transcript + config-home diff | §4 | `session/file-history.json` §`noninteractive` |

**Pin caveat (flagged, not silently claimed):** the §2/§3 rows are pinned to the **running** observed
CLI (its live home; `--version` reports `1.0.0-local` with no build stamp, so the commit is not
confirmable from the binary), **not** asserted to equal `reference.lock` `77c0428`. The §4 row **is**
a fresh controlled run. See `rewind.md` §6.

# Provenance — session — #520 effective model on assistant transcript rows

The transcript's assistant rows must say **which model served the turn**, so a `/model` switch is
confirmable from the transcript alone. The expected shape is observed in the pinned capture: an
assistant row's `message` object carries `model` (the served id), beside `role`/`content`/`stop_reason`/
`usage` (`conformance/fixtures/session/transcript.jsonl`; `docs/spec/session/session-store.md` §4.2).
Jack wrote that row without a `model`, so every turn read as `model: null` (issue #520) and a switch
could not be confirmed from the transcript.

The fix is **Jack's own**: the provider's response carries the served model id (the Messages wire's
`message_start.message.model`; the OpenAI wire's response/chunk `model`), and Jack now records that —
not the configured/requested id — on each assistant row. It therefore follows a mid-session `/model`
switch on the very next row. The witness is the unit test
`a_model_switch_is_visible_in_the_transcript_rows` (stub provider; provider alias differs from the
request id, and the pre-switch row keeps the old id while the post-switch row shows the new one).

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-09 | An **assistant** transcript row carries the effective model as `message.model` (inside the row's `message` object), recording the id the **provider reported** for that turn — not a config value read at startup — so a `/model` switch appears on the next assistant row and earlier rows keep their own id | Observed shape: `conformance/fixtures/session/transcript.jsonl` assistant row carries `message.model`. Defect: issue #520's reported `model: null` on every turn. Fix: Jack's own wiring + the stub-provider test `a_model_switch_is_visible_in_the_transcript_rows` (the CI run of that test is the witness; it was **not** run on the authoring host) | `docs/spec/session/session-store.md` §4.2 | `session/transcript.jsonl` |

