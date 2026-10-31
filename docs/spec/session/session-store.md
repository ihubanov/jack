# Spec: Session store & transcripts (JSONL, resume, history)

**Area:** `area::session` · **Issue:** #3 · **Status:** M0 observation
**Reference under test:** `claude-local` @ `77c0428` (see `docs/spec/core/cli-surface.md` §8)
**Oracle:** the observed CLI entrypoint `dist/cli.mjs`, executed directly with a **controlled
environment** (`CLAUDE_CONFIG_DIR`, `HOME`, cwd). Sessions are observed by running `-p` turns and
then listing/reading the files the process wrote under the config home.

> Clean-room reference material. Every claim cites an **observation** of the running binary; no
> reference source was read. Fixtures in `conformance/fixtures/session/`.

---

## 1. Where a session lives

A session's transcript is written under the **config home** (see `config-resolution.md` §1:
`$CLAUDE_CONFIG_DIR`, else `$HOME/.claude-local`). The layout is:

```
<config-home>/
  projects/<slug>/<session-id>.jsonl        # the transcript (authoritative)
  projects/<slug>/<session-id>/tool-results/<tool>-<epoch-ms>.txt   # spilled large tool results
  projects/<slug>/memory/                   # per-project memory dir
  sessions/<pid>.json                       # live-session registry (running processes)
  history.jsonl                             # interactive prompt history (§7)
```

**Project slug rule (observed, S1):** the cwd path with every `/` replaced by `-`:
`/tmp/jsess/cwd` → `-tmp-jsess-cwd`. (Same rule as `config-resolution.md` §5.)

**Observation S1:** `CLAUDE_CONFIG_DIR=/tmp/jsess/cfg … node dist/cli.mjs -p "…" --session-id <uuid>`
→ created `/tmp/jsess/cfg/projects/-tmp-jsess-cwd/<uuid>.jsonl` (nothing else under `projects/`).
Fixture `session/session-layout.json`.

---

## 2. The transcript is **append-only JSON Lines**

`<session-id>.jsonl` holds one JSON object per line. It is **append-only**: resuming a session
adds lines to the *same* file; the file grows.

**Observation S1 (resume grows in place):** first `-p` run → 5 lines; `--resume <uuid>` with a
second `-p` turn → same file, 10 lines. Fixture `session/resume-errors.json` (`--resume <id>`).

---

## 3. Record types and fields

Every line has a `type`. Four types were observed (`session-layout.json`;
`session/transcript.jsonl` is the raw example):

| `type` | Purpose | Fields (observed) |
|---|---|---|
| `queue-operation` | prompt enqueue/dequeue bookkeeping | `type`, `operation` (`enqueue`\|`dequeue`), `timestamp`, `sessionId`, `content?` (present on `enqueue`) |
| `user` | a user turn (text) | `parentUuid`, `isSidechain`, `promptId`, `type`, `message`, `uuid`, `timestamp`, `permissionMode`, `userType`, `entrypoint`, `cwd`, `sessionId`, `version`, `gitBranch` |
| `assistant` | a model turn | `parentUuid`, `isSidechain`, `message`, `type`, `uuid`, `timestamp`, `userType`, `entrypoint`, `cwd`, `sessionId`, `version`, `gitBranch` |
| `last-prompt` | records the most recent user prompt | `type`, `lastPrompt`, `sessionId` |

A **tool-result** user record carries three extra fields the plain user record does not:
`promptId`, `sourceToolAssistantUUID`, and `toolUseResult` (see §4.3).

**Envelope constants (observed):** `entrypoint` = `"cli"`, `userType` = `"external"`,
`permissionMode` = the session permission mode (e.g. `"default"`), `version` = `"unknown"` when
the entrypoint is run directly (the build stamp is unset on this path), `isSidechain` = `false`,
`gitBranch` = the cwd's git branch (e.g. `"HEAD"` when detached).

**Observation:** `session/transcript.jsonl` line 2 (user) and line 3 (assistant). Fixture
`session/session-layout.json` lists the field sets.

### 3.1 UUID linkage — `parentUuid`

Each `user`/`assistant` record has a `uuid`; the next such record sets `parentUuid` to the
previous one's `uuid`, forming a chain. The chain is **continuous across resumed turns**.

**Observation S1:** turn-1 user `uuid=293f4541…` → assistant `parentUuid=293f4541…`; the
resumed turn's user record has `parentUuid=<turn-1 assistant uuid>`. Fixture
`session/resume-errors.json` (`--resume <id>`) + `session/transcript.jsonl`.

---

## 4. Message shapes

The `message` field is an Anthropic-Messages message object (the same shape sent on the wire).

### 4.1 User (text)

```json
{ "role": "user", "content": "Reply with exactly the word: ok" }
```

### 4.2 Assistant (text)

```json
{ "role": "assistant", "id": "…", "type": "message", "model": "…",
  "content": [ { "type": "text", "text": "ok" } ],
  "stop_reason": "end_turn", "stop_sequence": null, "usage": { … } }
```

### 4.3 Assistant (tool use) and the tool-result user record

An assistant record may carry a `tool_use` block:

```json
{ "type": "tool_use", "id": "chatcmpl-tool-…", "name": "Bash",
  "input": { "command": "echo hello-jack", "description": "Echo hello-jack" } }
```

The matching result is a **`user`** record whose content holds a `tool_result` block:

```json
{ "type": "tool_result", "tool_use_id": "chatcmpl-tool-…", "content": "hello-jack", "is_error": false }
```

…**and** whose record-level `toolUseResult` holds the structured outcome (sibling to `message`):

```json
{ "stdout": "hello-jack", "stderr": "", "interrupted": false, "isImage": false, "noOutputExpected": false }
```

**Observation S2:** one `-p` turn instructed to use `Bash` produced, in order:
`queue-operation`, `queue-operation`, `user`(text), `assistant`(text), `assistant`(tool_use),
`user`(tool_result), `assistant`(text), `last-prompt`. `num_turns` in the JSON result = 2.
Fixture `session/transcript.jsonl`.

**Note:** the model may emit a **text** assistant record *before* the `tool_use` record within
one turn (`transcript.jsonl` lines 3 and 4) — records are per-message-block-group, not per-turn.

---

## 5. Resume, fork, continue

| Invocation | Observed effect |
|---|---|
| `--resume <id>` | appends the new turn's records **in place** to `projects/<slug>/<id>.jsonl` (file grows); returned `session_id` = `<id>` |
| `--resume <id> --fork-session` | writes a **new** `projects/<slug>/<new-id>.jsonl` that **copies the parent's prior records** (identical `uuid`s) and appends the new turn; the parent file is left unchanged; returned `session_id` = the new id |
| `--continue` / `-c` | continues the **most recent** session in the cwd (by mtime); returned `session_id` = that session's |
| `--no-session-persistence` | returns a `session_id` but writes **no transcript file** |
| `--session-id <new-uuid>` | creates `projects/<slug>/<uuid>.jsonl` fresh |

**Observation S3 (fork copies):** after `--resume <id> --fork-session`, the new file's first four
user/assistant `uuid`s are byte-identical to the parent's, and the parent file still holds its
original line count. Fixture `session/resume-errors.json` (`--resume <id> --fork-session`).

**Observation S4 (no persistence):** `--no-session-persistence` returned a session id; the
`projects/<slug>/` listing gained no new file.

**Observation S5 (continue = newest):** `-c` returned the id of the session with the newest
mtime in the cwd.

---

## 6. Session **argument** error contract

All errors exit `1`, with the diagnostic on **stderr** and empty stdout (fixture
`session/resume-errors.json`):

| Situation | stderr (exact) |
|---|---|
| `--resume <valid-uuid>` but no such session | `No conversation found with session ID: <uuid>` |
| `--resume <non-uuid>` (with `--print`) | `Error: --resume requires a valid session ID when used with --print. Usage: claude -p --resume <session-id>. Session IDs must be in UUID format (e.g., 550e8400-e29b-41d4-a716-446655440000). Provided value "not-a-uuid" is not a valid UUID` |
| `--session-id <uuid>` that already exists, **without** `--resume` | `Error: Session ID <uuid> is already in use.` |

**Note (not reproduced):** the error strings for the *interactive* `--resume` picker (no value)
are not pinned here — that path needs a TTY.

---

## 7. `history.jsonl` (interactive prompt history)

An **established** interactive config home contains `<config-home>/history.jsonl`, one JSON object
per recorded prompt, with fields `display`, `pastedContents`, `timestamp` (epoch-ms, string),
`project` (cwd) and `sessionId`.

**Observation (established home, read-only):** `tail <config-home>/history.jsonl` lines carry
those five keys, e.g.
`{"display":"[Pasted text #1 +7 lines]","pastedContents":{…},"timestamp":"1791099381443","project":"…","sessionId":"…"}`.

**Observation (negative):** a fresh config home driven only by `-p` runs created **no**
`history.jsonl` — the file was absent after S1–S6. So it is not written by `--print` runs.

---

## 8. The `sessions/` directory — live registry, not transcripts

`sessions/` does **not** hold transcripts. It holds two file kinds:

- **New format:** `sessions/<pid>.json` — one file per **running** process, named by pid:
  `{"pid":…,"sessionId":"<uuid>","cwd":"…","startedAt":<epoch-ms>,"kind":"interactive",
  "entrypoint":"cli","messagingSocketPath":"…","name":"…","agentId":"…"}`.
  Fixture `session/live-registry.json` (path/name/agentId redacted).
- **Legacy format:** `sessions/<uuid>` — a plain-text marker, contents `pid=<pid>\nstarted=<epoch-seconds>`.

Both are **liveness/identity** records used to resolve a running session (including by display
name), not conversation content.

---

## 9. Related per-session stores

Observed alongside the transcript under the config home:

- `projects/<slug>/<session-id>/tool-results/<tool>-<epoch-ms>.txt` — large tool outputs spilled
  to disk (e.g. `mcp-sage-sage_backlog-<epoch-ms>.txt`).
- `file-history/<session-id>/<file-hash>@vN` — per-session file-edit version history: each edited
  file's successive contents, versioned `@v1`, `@v2`, …. The full format — the hash rule
  (`sha256(path)[:16]`), the `file-history-snapshot` checkpoint record, and why it is
  interactive-only — is pinned in `rewind.md`.
- `projects/<slug>/memory/` — per-project memory directory (created even when empty on a fresh run).
- `projects/<slug>/<session-id>.reports.ndjson` — **Jack's own durable finished-report log; not
  observed in the reference (#383).** One JSON object per line — `{"id","description","report",
  "is_error"}` — appended and fsynced when a background child deposits its terminal report, and
  read back on the first run of a resumed session: a report the transcript does not yet carry (no
  `Reported` record for that spawn) is delivered to the lead in that first turn, while a spawn with
  no log record keeps the "ended … will not report" note. The extension is deliberately not
  `.jsonl`: `-c` treats every `*.jsonl` in the project dir as a transcript. A `--fork-session` copy
  does not carry the log (the fork is a byte copy of the transcript), so a fork whose parent held an
  unfolded report still reports that teammate as ended.
- `backups/.claude.json.backup.<epoch-ms>` — main-config backup (see `config-resolution.md` §5).

**Observation:** listings of the two scratch config homes and the established home.

---

## 10. Open questions / not reproduced

- **Session list/`/resume` picker ordering** — `-c` picks newest-by-mtime; the interactive
  picker's full ordering (recency? last-prompt?) is not probed.
- **`--from-pr` resume** — flag is pinned in `cli-surface.md`; its session-linking behaviour is
  not observed.
- **Record types beyond the four** — only `queue-operation`, `user`, `assistant`, `last-prompt`
  appear for the observed turns. Other types (summary/compact, sidechain/subagent records,
  hook/error records) may exist; not reproduced here.
- **`version` flag value** — `"unknown"` when the entrypoint runs directly; the value the installed
  launcher produces is not pinned.
- **`history.jsonl` write condition** — observed absent for `-p`; the exact interactive trigger is
  not pinned.
- **Transcript pruning/compaction** — how long transcripts or `file-history` grow, and any cleanup,
  is not observed.
