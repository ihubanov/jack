# Provenance — session

Observation-backed provenance for the **session** area. Append-only; part of the split index at
`docs/provenance.md`.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-10 | A resume reclaims dead subtask leases **before** the restored-note idempotency guard, so a SECOND resume still returns a killed worker's `running` row to `Open` instead of reporting it live and CAS-refusing it | Observed shape: `restore_todos_from_graph` (`crates/jack-cli/src/turn.rs`) computed `already` from `RESTORED_TODOS_HEADER` and returned early, leaving `reclaim_dead_leases(path)` below it — so the graph-side reclaim was skipped exactly whenever the transcript already carried the note. Fix: the call moved above the guard, because the reclaim is about the GRAPH (needed by every resume) and the note is about the TRANSCRIPT (only the first). Witness: the pty test `a_second_resume_still_reclaims_a_stale_subtask` (`crates/jack-cli/tests/graph_resume_610.rs`) writes an EXPIRED lease with a LIVE pid, so the reclaim is proven expiry-driven rather than a lazy liveness check, and asserts the row replays back to `Open` | `docs/spec/session/graph-resume.md` | `session/graph-resume-kill.jsonl` |
