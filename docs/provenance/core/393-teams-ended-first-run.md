# Provenance — core — #393 the teams-ended note fires at a process boundary, not on an unreported spawn

**Provenance class: `observed` (of Jack's own binary, in a live operator session).** Every cite
below is written `path:line @ bd67141b` — the fix commit on this MR's branch, based on `main` at
`0724738b`. **Jack's own design; no reference source was read.**

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-30 | **The teams-ended note is folded on an agent's first run only.** `fold_teams_ended` (`crates/jack-core/src/agent.rs:3386`–`3431 @ bd67141b`) derives "ended" as a typed `Spawned` with no typed `Reported` — a predicate that cannot tell a spawn left by a **dead** process from a spawn this process made whose report is still **queued**. The operator's session showed the cost: sub-agent spawned `09:15:03Z`, the next user prompt at `09:15:45Z` was told "A notification says the process restarted and killed it mid-run; it will never report", while the process ran unbroken `09:10:02Z`–`09:20:00Z` and the child was alive. The call site is now gated on `first_run` (`:976` field, `:1035` init, `:1580` `swap(false)`), because only a process's first run can be looking at a **restored** history; the typed `TeamsEnded` guard (`:3394`) still covers re-resuming a transcript that already carries the note. Same shape as the #383 delegate ("died on a process restart" after it had finished and written its report). | The operator session above (issue #393, filed by the supervisor from a dogfood run); the gate is stated twice — `a_live_teammate_is_not_declared_dead_by_a_later_turn` (`crates/jack-core/src/agent.rs:7318 @ bd67141b`) fails without it (typed spawn, no report, second run must carry no note), and `a_resumed_lead_is_told_teams_ended` + `a_typed_teams_ended_note_is_not_re_folded` keep the positive path. **Measured in CI only** — this host never compiles | none — the claim is about Jack's own turn loop; there is no reference capture to cite |

**Scope, stated as a limit.** The gate removes the false-death claim; it does **not** replace the
predicate with registry liveness. A child that dies in the same process, or a report lost entirely,
still yields no note on a later turn — silence, not a guess, which is the direction the issue
requires ("Jack must not state a cause it did not observe"). A real restart continues to fold the
note on its first run because the restored history is that run's input.
