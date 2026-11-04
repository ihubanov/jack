# Spec: Task board — Jack's local store (the observed CLI's on-disk `tasks/` shape is NOT reproduced)

**Area:** `area::core` · **Issue:** #175 (re-based by #436) · **Status:** RULED — operator ruling
`143cabe`, superseded for **tasks** by the #436 ruling (2026-11-02)
**Reference under test:** `claude-local` @ `77c0428` (see `docs/spec/core/cli-surface.md` §8)
**Observation oracle:** the observed CLI's **on-disk artefacts** under a live config home
(`~/.claude-local/tasks`, 62 entries, observed 2026-10-12). No reference source was read (§2).

> Clean-room reference material. §2 cites an observation of files the observed CLI **wrote**. §1 and §3
> record the **operator ruling** (`docs/operator-decisions.md`, 2026-10-13) that governs what Jack
> builds. Everything is stated as *established* (observed) or *not established* (inference).

---

## 1. The ruling — #436 supersedes `143cabe` for tasks

Operator ruling, 2026-11-02 (#436):

1. **Jack keeps its tasks in its own store, not SAGE memory.** SAGE's managed judge judges every
   memory domain, and a task submitted through `POST /v1/memory/submit` is judged like any other
   memory. Keeping tasks local removes them from the judge's input, so the judge can go on by
   default for everything else. Jack also stops writing lifecycle noise such as `"Turn ended"`
   observations (`docs/spec/sage/sage-client.md` §5.1–§5.2).
2. **A task is never deleted.** A finished task moves by **status** (`planned` → `in_progress` →
   `done`, or `dropped`); the record that a thing was planned, claimed, worked and finished is the
   point of the board. The local store not forgetting is a **designed property**, not a gap.
3. **The client surface is unchanged.** `sage_backlog`/`sage_task` keep their names, schemas, ids
   and status words; the transport behind them is local.

`143cabe`'s "SAGE is the single store" is retained only for the **legacy view + journal** helpers
that the #175 accounting surface still uses; the authoritative task record is now
`jack-tasks::LocalTaskStore` (`<config-home>/tasks/local-tasks.json`). The legacy pending-write
journal can still only *add* a clearly-`pending` row. There is **no delete path anywhere**.

---

## 2. The observed CLI's on-disk shape (observed — kept as background, NOT reproduced)

The observed CLI keeps a board under `<config-home>/tasks`, **one directory per entry**; the M0
observation of 62 live entries established:

- `.lock`: present in 62/62, **always 0 bytes** (never a pid or token — inference: an advisory
  `flock` target on a persistent file; **not established**).
- `.highwatermark`: present in 58/62; a **bare ASCII decimal integer, no trailing newline, no
  leading zeros**; values 1…51. Its *meaning* (allocation counter?) is **not established**.
- Entry names need not be UUIDs: 59/62 canonical UUIDs, 3/62 slugs.
- A **second, co-resident shape**: 5 directories carry numbered `N.json` item files; whether they
  belong to this subsystem is **not established**.

This is recorded because it is what the observed CLI *does*. It is **not** what Jack reproduces.

---

## 3. Decision — the on-disk shape is DROPPED (with reasons)

The ruling leaves the parity question open ("whether the observed CLI's on-disk `tasks/<uuid>/` shape
must still be reproduced for conformance parity at all — as opposed to dropped — is not settled;
jack-core is to state which it chose and why"). **Jack chooses: NOT reproduced (dropped).**

Reasons:

1. **It is a store.** Reproducing `tasks/<id>/{.lock,.highwatermark}` as Jack's board is exactly the
   second store the ruling forbids. A faithful reproduction is therefore not neutral — it is the
   violation.
2. **It is not a surface.** The shape is internal to the observed CLI; the observed CLI exposes no CLI
   that reads or writes it (no `--dump-tasks`). Jack's observable board *surface* is the CLI
   accounting (`--dump-tasks`) and the SAGE kanban tools (#140), both of which are preserved
   without the on-disk layout.
3. **Its semantics are not established.** Even taken as parity, the `.highwatermark` meaning and the
   locking protocol are unobserved (§2), so a reproduction would be invention, not parity.

What *is* preserved is the **surface** — the board accounting the CLI shows — sourced from Jack's
local store (#436).

---

## 4. What Jack implements

`jack-tasks` (`crates/jack-tasks`) — Jack's **authoritative local task store** plus the legacy view:

- **The local store.** `LocalTaskStore` persists rows at
  `<config-home>/tasks/local-tasks.json` under the **one** config-home resolver
  (`jack_config::resolve_config_home`, #153). `create`/`advance`/`list` preserve the SAGE board's
  keys (`memory_id`, `content`, `task_status`, `domain_tag`, `idempotency_key`) and status words.
  Writes use a sibling temp file and a rename, so a reader never sees a half-written document.
  A create is idempotent on an agent-independent key derived from `domain` + `content` (or the
  caller's explicit key).
- **One-time migration.** `LocalTaskStore::migrate_once` imports the legacy SAGE board at the first
  **live** session start, skips rows already known by `memory_id`/`idempotency_key`, and writes
  `<config-home>/tasks/migrated-from-sage.json`. Re-runs are no-ops; a failed read leaves the marker
  absent so a later live session retries.
- **The legacy view.** `Board::from_sage_backlog` still parses the payload shape; `resolve_view`
  still lets a journal entry never change a SAGE-known row. The **non-authoritative journal**
  (`<config-home>/tasks-journal/journal.json`) records *intent* only and is never read as truth.
- **No delete.** No delete/cleanup verb exists in the production code (gate-scanned); a journal
  entry that is confirmed is *reconciled* — a status transition, kept.
- **A task is a unit of work, never lifecycle noise (#479).** Nothing auto-creates a task per turn.
  Two writers used to, both emitting `MemoryKind::Task` (which #436 routes here): the per-turn
  `Multi-step turn completed: …` record, and #303 M4's `Objective: "…"` pin ledger. Both are gone
  from the writers (`MemoryCapture::turn_records` writes only its turn-end observation;
  `Agent::record_tier` writes the pin, not a task). A task reaches this store only when something
  **asks** for one — a `sage_task` create, moving `planned` → `in_progress` → `done`. The two
  retired shapes are matched by `jack_tasks::is_lifecycle_noise` (fixed prefix only, so a real task
  that merely mentions either word is untouched).
- **The one-off cleanup is a reported status move (#479).**
  `LocalTaskStore::retire_lifecycle_noise` moves any still-open noise row to `dropped` and returns
  the ids; `jack --retire-lifecycle-noise [--json]` prints them. It is never a delete: every row
  stays, an already-`done`/`dropped` row keeps its status, and a re-run moves nothing.

CLI surface: `jack --dump-tasks [--json]` reads the **local** board (`source: "local"`; an
unreadable store exits 2, never a silent empty board), and `jack --tasks-sage-wins [--json]`
remains a self-contained proof of the legacy journal direction for the CI artifact.
`jack --retire-lifecycle-noise [--json]` is the #479 one-off: it retires the auto-generated
lifecycle rows to `dropped` and reports each id (a broken store exits 2, never a silent
"nothing to do").

**Non-coverage:** SAGE's own task wire is upstream; the kanban tools are #140 (jack-tools). This
spec covers the local store, the legacy view + journal, and their CLI accounting.
