# Provenance — core / task board (#175)

Observation-backed provenance for the task board (`docs/spec/core/task-board.md`). Two bases:
(a) the reference's **on-disk artefacts** under a live config home — `~/.claude-local/tasks`, 62
entries observed 2026-10-12 (no reference source read); and (b) the **operator ruling** `143cabe`
(`docs/operator-decisions.md`, 2026-10-13), which is a decision, not an observation.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-12 | The reference keeps the board at `<config-home>/tasks`, **one directory per entry**; 62 live entries on the operator's machine | listing `~/.claude-local/tasks` (62 directories) | `docs/spec/core/task-board.md` §2 | — |
| 2026-10-12 | Entry names are **not** required to be UUIDs: 59/62 canonical 8-4-4-4-12 hex, 3/62 slugs (`jack-tui-128`, `kai-contacts-drift-fix`, `map-fix-impl`) | directory-name inspection | §2 | — |
| 2026-10-12 | `.lock` is present in 62/62 reference entries and is **always 0 bytes** (no pid, token, or JSON) | `stat -c%s` over all 62; `od -c` | §2 | — |
| 2026-10-12 | `.highwatermark` is present in 58/62 reference entries; one **bare ASCII decimal integer, no trailing newline**, values 1…51 | `od -c` over all 58 (byte length == digit count; no `\n`) | §2 | — |
| 2026-10-12 | A **second, co-resident reference shape**: 5/62 directories carry numbered `N.json` item files | directory/file listing (reads a data file, not source) | §2 | — |
| 2026-10-12 | **NOT ESTABLISHED**: the *meaning* of `.highwatermark`, the locking protocol, the write cadence, and whether the `N.json` shape is this subsystem or another sharing `tasks/` | — (explicitly not established) | §2 | — |
| 2026-10-13 | **RULED (143cabe): SAGE is the single task store; a done task is never deleted — it moves by STATUS.** A local file that can disagree with SAGE and WIN is a second store and is wrong. This supersedes any reading of the on-disk shape as a store to reproduce | operator ruling `docs/operator-decisions.md` (a decision, not an observation) | §1 | — |
| 2026-10-13 | **Decision: the reference's on-disk `tasks/<id>/` shape is DROPPED, not reproduced** — it is a store (the forbidden second one), it is not a CLI surface the reference exposes, and its semantics are unestablished. What is preserved is the *surface*: the CLI board accounting, sourced from SAGE | Jack design over the ruling `143cabe`; rationale in the spec | §3 | — |
| 2026-10-13 | `jack-tasks` re-aimed to a **SAGE-backed view**: `Board::from_sage_backlog` parses #140's `sage_backlog` payload; `resolve_view` makes **SAGE win on disagreement** (a journal entry can never change a SAGE-known task's status; a journal-only write is `pending` only); a **non-authoritative** pending-write journal under the ONE config-home resolver (#153). No delete/cleanup verb in production code (gate-scanned) | Jack design over the ruling; in-crate test `sage_wins_over_a_disagreeing_journal`; gate `conformance/gates/task-board/` | §4 | — |
| 2026-10-13 | Hidden surface `jack --dump-tasks [--json]` renders the board from SAGE (broken ≠ empty: a SAGE call that cannot be made exits 2); `jack --tasks-sage-wins [--json]` proves the SAGE-wins direction on a synthetic board for the CI artifact. #140's kanban client is **reused**, not reimplemented | surface exercised by the `task-board` gate; `cargo test -p jack-tasks` | §4 | — |
