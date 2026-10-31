# Provenance — core — #383: a finished sub-agent report survives a restart

**Jack's own design; no reference behavior was observed.** #383 clause 3 named the gap: a background
child's terminal report lived only in `NotificationChannel`'s in-memory queue
(`crates/jack-core/src/agent.rs`). If the process ended between the dispatcher's deposit and the
lead's next turn, the report was lost, and the resumed lead was told the teammate "will not report"
(`teams_ended_note`) although its work was done. The transcript cannot carry that report: it records
a child only once the lead has **folded** the result (`TranscriptEvent::Reported`), which is the
wrong side of the window.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-30 | **A persisted session keeps a durable finished-report log; a report deposited before the process ended is folded into the resumed lead's first turn.** `NotificationChannel::with_log` arms a per-session `<id>.reports.ndjson`; `notify` appends one JSON record per spawn id (fsynced, fail-open) and `restore_owed` re-queues the records whose spawn the restored transcript recorded without a `Reported` event. The fold itself is unchanged — the restored report travels the same `fold_background_reports` path a live one does, so it is folded, not forwarded. Those spawn ids are excluded from the `[teams-ended]` note, because calling a teammate lost beside its own report would be a contradiction in one request. | Implemented in `crates/jack-core/src/agent.rs` (`ReportLog`, `NotificationChannel::with_log`/`restore_owed`, `owed_reports`, `spawn_report_state`) and `crates/jack-core/src/session.rs` (`SessionStore::report_log_path`); armed by `crates/jack-cli/src/turn.rs` and `crates/jack-cli/src/interactive.rs`. Unit arms in `agent.rs` (`a_report_that_finished_before_the_restart_is_folded_into_the_resumed_turn`, its no-log control, `a_report_already_in_the_transcript_is_not_restored_again`, `the_report_log_holds_one_record_per_spawn`). The restart witness is `crates/jack-cli/tests/report_restart_383.rs` (feature `live-transport`): two real processes over one scratch config home — process 1 spawns a real background child and its relay turn is failed at the gateway so the report is never folded, process 2 `--resume`s and asserts its FIRST request carries the report and not the note; the control arm deletes the log and asserts the note and no report. | `docs/spec/session/session-store.md` §9 | — (no reference behavior reproduced; the test is the fixture) |

**Verification note:** the rows above were written before any CI run; no build was executed in this
lane. The test and unit arms are the claims to grade on the MR pipeline, not a measured of them.

**Non-coverage:** a `--fork-session` copy does not carry the report log (the fork is a byte copy of
the transcript), so a fork whose parent held an unfolded report still reports that teammate as ended;
the log is session-scoped and not garbage-collected with the transcript; and the seam is
at-least-once — a report folded into a turn that died before its transcript write is replayed on the
next resume, deduplicated by spawn id on the log but not across turns that already showed it.
