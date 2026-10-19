# Spec: Task board — SAGE-backed (the observed CLI's on-disk `tasks/` shape is NOT reproduced)

**Area:** `area::core` · **Issue:** #175 · **Status:** RULED — operator ruling `143cabe`
**Reference under test:** `claude-local` @ `77c0428` (see `docs/spec/core/cli-surface.md` §8)
**Observation oracle:** the observed CLI's **on-disk artefacts** under a live config home
(`~/.claude-local/tasks`, 62 entries, observed 2026-10-12). No reference source was read (§2).

> Clean-room reference material. §2 cites an observation of files the observed CLI **wrote**. §1 and §3
> record the **operator ruling** (`docs/operator-decisions.md`, 2026-10-13) that governs what Jack
> builds. Everything is stated as *established* (observed) or *not established* (inference).

---

## 1. The ruling — SAGE is the single store

Operator ruling `143cabe` (`docs/operator-decisions.md`):

1. **One store: SAGE.** The task board is SAGE-backed. There is no second store doing the same job.
2. **A task is never deleted.** A finished task moves by **status** (`planned` → `in_progress` →
   `done`, or `dropped`); the record that a thing was planned, claimed, worked and finished is the
   point of the board. SAGE not forgetting is a **designed property**, not a gap.

The load-bearing test the ruling gives for any local artefact:

> If a local file can disagree with SAGE and **win**, it is a second store and it is wrong.

So a local file may be a **pending-write journal or cache only** — reconstructible from SAGE, never
authoritative, never the thing a reader consults for truth. And there is **no delete path anywhere**.

**#140** (the SAGE kanban client `sage_task`/`sage_backlog`/`sage_reflect`/`sage_turn`, wired in
`jack-cli/src/sage.rs` and advertised through the tool set) is a **prerequisite**, not a sibling:
Jack's board reads and advances tasks through that surface. #175 **builds on** it and does not
duplicate it.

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

What *is* preserved is the **surface** — the board accounting the CLI shows — sourced from SAGE.

---

## 4. What Jack implements

`jack-tasks` (`crates/jack-tasks`) — the **SAGE-backed board view**:

- **The board is a view over SAGE.** `Board::from_sage_backlog` parses the `sage_backlog` payload
  (#140's shape: `memory_id`, `content`, `task_status`, …) into rows; `count_by_status` accounts
  them. There is **no local board store**.
- **A non-authoritative journal** (`Journal`, `<config-home>/tasks-journal/journal.json`, resolved
  through the **one** config-home resolver `jack_config::resolve_config_home`, #153). It records
  *intent* (a staged write) so an offline/indeterminate SAGE write is not forgotten before it can
  be reconciled — the idempotency problem the ruling names. It is never read as truth.
- **SAGE wins on disagreement.** `resolve_view(sage, journal)` returns SAGE's rows verbatim; a
  journal entry can **never** change a SAGE-known task's status; a journal-only write appears only
  as a `pending` row. This is the property the gate `conformance/gates/task-board/` asserts.
- **No delete.** No removal/cleanup verb exists in the production code (gate-scanned); a journal
  entry that SAGE confirms is *reconciled* — a status transition in the journal, retained, never
  taken away.

CLI surface: `jack --dump-tasks [--json]` reads the board from SAGE (empty vs broken preserved:
a SAGE call that cannot be made exits 2, never a silent empty board), and
`jack --tasks-sage-wins [--json]` is a self-contained proof of the direction for the CI artifact.

**Non-coverage:** the SAGE board itself is jack-beast's #147; the kanban tools are #140 (jack-tools).
This spec covers only the view + journal that #175 adds on top.
