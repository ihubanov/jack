# Provenance — core / task board (#175)

Observation-backed provenance for the `tasks/<id>/` board (`docs/spec/core/task-board.md`). Basis:
the reference's **on-disk artefacts** under a live config home — `~/.claude-local/tasks`, 62
entries observed 2026-10-12. No reference source was read.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-12 | The board is a directory `tasks/` directly under the config home, one **directory per entry**; 62 live entries on the operator's machine | listing `~/.claude-local/tasks` (62 directories) | `docs/spec/core/task-board.md` §1 | — |
| 2026-10-12 | Entry names are **not** required to be UUIDs: 59/62 are canonical 8-4-4-4-12 hex, 3/62 are slugs (`jack-tui-128`, `kai-contacts-drift-fix`, `map-fix-impl`) | directory-name inspection | §1 | — |
| 2026-10-12 | `.lock` is present in 62/62 entries and is **always 0 bytes** (no pid, token, or JSON) | `stat -c%s` over all 62; `od -c` | §3 | — |
| 2026-10-12 | `.highwatermark` is present in 58/62 entries; its content is one **bare ASCII decimal integer with no trailing newline**; values range 1…51 | `od -c` over all 58 files (byte length == digit count; no `\n`) | §2 | — |
| 2026-10-12 | `.lock` mtime `<=` `.highwatermark` mtime in every sampled entry (one entry shares a single tick) — consistent with the lock file being created first | `stat -c%Y` comparison | §3 | — |
| 2026-10-12 | A **second, co-resident shape** exists: 5/62 directories carry numbered `N.json` item files (`{id,subject,description,activeForm,…}`); 4 of those have no `.highwatermark`, and the one that has both shows an item id (`11`) **above** its mark (`10`) | directory/file listing + `1.json` content (reads a data file, not source) | §4 | — |
| 2026-10-12 | **NOT ESTABLISHED** (recorded so it is not read as parity): the *meaning* of `.highwatermark` (allocation counter vs. other), the *locking protocol*, the *write cadence*, and whether the `N.json` shape is this subsystem or another sharing `tasks/`. A live write was declined (it would mutate the operator's board) | — (explicitly not established) | §5 | — |
| 2026-10-12 | `jack-tasks` (`crates/jack-tasks`) reproduces the observed **byte shape** — one dir per entry, an empty `.lock`, a bare-decimal `.highwatermark` written with no newline — with the board path derived from the **one** resolver `jack_config::resolve_config_home` (#153); the counter/lock semantics it implements are **Jack's own design** | Jack design (spec §5), unit tests in-crate | §6 | — |
| 2026-10-12 | Hidden surface `jack --dump-tasks [--json]` reads the board at the resolved `<config-home>/tasks`; `jack --tasks-roundtrip` writes+reads a scratch board (never the real home) as a shipped-binary proof | surface exercised by the `task-board` gate `--jack` mode | §6 | — |
