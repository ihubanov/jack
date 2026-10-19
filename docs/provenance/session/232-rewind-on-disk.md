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
