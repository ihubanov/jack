# Spec: Session rewind — the checkpoint / `file-history` on-disk format

**Area:** `area::session` · **Issue:** #232 (register row **H-07S**) · **Status:** M-observation
**Reference under test:** the observed CLI, `claude-local` — `--version` reports `1.0.0-local`
(the build stamp is unset on this path, so the running commit is not confirmable from the binary;
see §6)
**Oracle:** read-only inspection of the observed CLI's **own** config home (`$HOME/.claude-local`),
plus a controlled `-p` negative (S7). No reference source was read.
Fixture: `session/file-history.json`.

> Clean-room reference material. Every claim is an **observation** of artifacts the running binary
> wrote. Companion to `session-store.md` §9 (which first named the store) and `resume.md`.

---

## 1. What `/rewind` is backed by, on disk

Restoring the workspace (and conversation) to an earlier point is backed by **two** on-disk
artifacts:

1. a **per-session snapshot store** — `<config-home>/file-history/<session-id>/` (§2);
2. a **per-checkpoint transcript record** — `type: "file-history-snapshot"` (§3), which links a
   conversation `messageId` to the snapshotted versions of the files at that point.

The store holds file **content**; the transcript record holds the **index** that maps a checkpoint
to those contents. Neither alone is a rewind; together they are the whole persisted state.

---

## 2. The snapshot store — `file-history/<session-id>/<hash>@v<version>`

```
<config-home>/file-history/<session-id>/<hash>@v<version>
```

| part | observed rule |
|---|---|
| `file-history` | top-level, beside `projects/`, `sessions/`, `history.jsonl` (`session-store.md` §1) |
| `<session-id>` | the transcript's session id; one store dir per session |
| `<hash>` | **`sha256(absolute-path)` truncated to the first 16 hex characters** |
| `@v<version>` | a **per-file** edit counter, `1`…`N` (increments once per edit of that path) |
| content | the file's **full bytes** at that version (a snapshot, not a diff) |

The layout is **flat** — no nested directories; every entry is one `<hash>@v<version>` file.

**Observation (hash rule, verified):** for one session's `…/memory/MEMORY.md`, whose absolute path
`P` produced the store entry `ff9e4dab4b22a7c7@v1`, recomputing `sha256(P)[:16]` = `ff9e4dab4b22a7c7`.
The same rule reproduces a second path's entry — `sha256("…/crates/jack-tui/src/tui.rs")[:16]` =
`030d44f0a8bef320` — from a distinct session. A path edited repeatedly keeps a **constant hash** and
only its `@v` advances: that same `MEMORY.md` appears at `ff9e4dab4b22a7c7@v1`…`@v12` in one session.
(The exact paths are redacted here; the hashes are the evidence. Fixture `session/file-history.json`
§`store` carries the same rule.)

**Observation (retention — open, §5):** one session's store retained **every** version of each
path (`@v1`…`@vN`); another retained **only the latest** `@vN` per path. Both were seen; the rule
that decides which is not established.

---

## 3. The transcript record — `type: "file-history-snapshot"`

Alongside `user` / `assistant` / `queue-operation` / `last-prompt` (`session-store.md` §3), the
transcript carries checkpoint records:

```json
{
  "type": "file-history-snapshot",
  "messageId": "305cf019-5b04-4e80-b6ce-06689b381d4c",
  "snapshot": {
    "messageId": "3812f45d-b019-49ea-9ec4-3b13c14c12aa",
    "trackedFileBackups": {
      "<absolute path>": {
        "backupFileName": "ff9e4dab4b22a7c7@v1",
        "version": 1,
        "backupTime": "2026-10-12T10:38:39.037Z"
      }
    },
    "timestamp": "2026-10-12T10:38:10.051Z"
  },
  "isSnapshotUpdate": true
}
```

| field | observed |
|---|---|
| `type` | `"file-history-snapshot"` |
| `messageId` (top level) | the conversation message this checkpoint hangs off |
| `snapshot.messageId` | a second id — **not** always equal to the top-level one (see the example) |
| `snapshot.trackedFileBackups` | a **map**: absolute path → `{ backupFileName, version, backupTime }` |
| `…backupFileName` | the store entry `"<hash>@v<version>"` (§2); **`null`** when there was no prior content to snapshot (e.g. a file's first appearance) |
| `…version` | equals the `@v<version>` suffix |
| `…backupTime` | ISO-8601 |
| `snapshot.timestamp` | ISO-8601, the checkpoint's time |
| `isSnapshotUpdate` | boolean; `true` observed on incremental updates of a checkpoint, `false` on others |

**Observation:** one interactive session's transcript carried **~200** such records, with
`trackedFileBackups` sizes ranging from `0` to `64` paths; records with `isSnapshotUpdate: true`
and `false` both occurred. The `backupFileName` values are exactly the store's file names (§2),
which is what ties a checkpoint to the bytes a rewind would restore. Fixture
`session/file-history.json` §`record`.

---

## 4. Checkpointing is **interactive-only** — suppressed under `--print`

A controlled `-p` turn that **did** edit files with the tools (the model used `Write` then `Edit`;
the file went `v0` → `v2`) produced:

- **zero** `file-history-snapshot` records in its transcript, and
- **no** `file-history/<session-id>/` store directory at all.

**Observation (S7):** `-p "…use the Write tool… then Edit…" --session-id <uuid>
--permission-mode acceptEdits --output-format json` → result `DONE`, `num_turns: 5`, record types
`assistant`/`user`/`queue-operation`/`update`/`text`/`last-prompt` — **no** `file-history-snapshot`.
Fixture `session/file-history.json` §`noninteractive`.

**Consequence for Jack:** the rewind store is a property of the *interactive* path. A `--print`
run may still resume (§`resume.md`) but leaves nothing to rewind to. This matches the register row's
framing — "resume **+ rewind**" are two different on-disk contracts, and only resume is exercised by
`-p`.

---

## 5. Open questions / not reproduced

- **The `/rewind` picker itself** — its keys, ordering, and the exact restore scope (conversation
  only? files only? both?) needs an interactive TTY capture; not done here. Jack's picker is its own
  design (`crates/jack-tui/src/rewind.rs`; `tools/232-code-restore.md`).
- **Retention / GC rule** — why one store kept every `@vN` and another only the latest (§2).
- **`backupFileName: null` semantics** — inferred (a path with no prior bytes) but not isolated by a
  controlled edit; a first-`Write` case should be captured to confirm.
- **`isSnapshotUpdate` trigger** — when a record updates an existing checkpoint vs. opens a new one
  is not pinned.
- **Restore-side effects** — whether a rewind deletes files the session *created* after the
  checkpoint is a reference behavior not observed here (Jack's rule is stated in
  `tools/232-code-restore.md`).
- **Cross-`cwd` rewind** and rewinding a **tool-heavy** turn — not established.

---

## 6. Capture provenance & pin caveat

The §2/§3 evidence is a **read-only inspection of the observed CLI's live config home** (this is the
documented method for `session-store.md` §7/§8/§9 — "listings of … the established home"). It was
**not** produced by a fresh scratch run, because checkpointing does not fire under `-p` (§4) and the
sanctioned launcher forces its own `CLAUDE_CONFIG_DIR` (a scratch `CLAUDE_CONFIG_DIR` is ignored;
the run writes to the real config home). The §4 negative **is** a fresh controlled `-p` run through
`/tmp/jack-fleet/probe-run`.

`--version` on this path prints `1.0.0-local` with **no build stamp**, so the running commit cannot
be confirmed from the binary (`session-store.md` §3 already records `version = "unknown"` on the
direct-entrypoint path). The store/record shapes above are therefore pinned to the **running**
observed CLI, not asserted to equal the `reference.lock` commit `77c0428`. **Flagged, not silently
claimed.**
