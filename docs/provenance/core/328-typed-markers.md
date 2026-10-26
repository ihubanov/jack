# Provenance — core — #328: resume events are typed transcript records, not marker text

Observation-backed provenance for the #328 fix. Evidence rev is **`dd09c5ee`**, the branch
commit that touches `crates/jack-provider/src/event.rs`, `crates/jack-core/src/agent.rs`,
`crates/jack-core/src/session.rs` and the spawn producer; base `origin/main` **`c05ab967`**.
The merge sha is **pending** (the MR is not merged); every cite below is written as
`path:LINE @ dd09c5ee` and resolves at that rev.

The behaviour is **Jack's own design, not a reproduced reference behaviour**. No reference
execution produced any row here; the evidence is the defect named by Jack's read-only
self-review (issue #328) plus the unit tests that drive the seam. No reference source was read.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-26 | **A quoted marker no longer changes resume.** Resume used to derive ended teammates by scanning message text for `SPAWNED_MARKER` / `REPORT_MARKER`, and the note's idempotence guard scanned for `TEAMS_ENDED_MARKER`, so model or tool text that merely quoted a marker could invent a teammate, suppress a live one, or suppress the note; renaming a constant also changed resume on transcripts already on disk. Each event now also carries an additive, transcript-only `ContentBlock::Event(TranscriptEvent)` record beside the display text (`crates/jack-provider/src/event.rs:37-71 @ dd09c5ee`, `crates/jack-provider/src/event.rs:107-114 @ dd09c5ee`): a spawn is `TranscriptEvent::Spawned` written by the producer (`crates/jack-core/src/agents.rs:1454-1459 @ dd09c5ee`) and lifted by the loop (`crates/jack-core/src/agent.rs:1782-1789 @ dd09c5ee`), a folded report is `TranscriptEvent::Reported` (`crates/jack-core/src/agent.rs:2934-2936 @ dd09c5ee`), and the note is `TranscriptEvent::TeamsEnded` (`crates/jack-core/src/agent.rs:3034-3036 @ dd09c5ee`). `ended_teammates` reads the typed records; text scanning runs only when the transcript carries **no** typed record at all (`crates/jack-core/src/agent.rs:3132-3175 @ dd09c5ee`). The guard in `fold_teams_ended` is likewise typed-first (`crates/jack-core/src/agent.rs:3008-3023 @ dd09c5ee`). The legacy fallback matches the **frozen pre-#328 bytes**, not the public display constants (`crates/jack-core/src/agent.rs:424-429 @ dd09c5ee`), so renaming a marker cannot change resume on an old transcript either. The Event block is transcript-only: both wire adapters drop it and it costs zero tokens (`crates/jack-provider/src/wire.rs:125-157 @ dd09c5ee`, `crates/jack-provider/src/openai.rs:188-198 @ dd09c5ee`, `crates/jack-context/src/estimate.rs:43-53 @ dd09c5ee`). | `crates/jack-core/src/agent.rs` unit `a_quoted_marker_does_not_count_but_the_typed_event_does` (a transcript whose tool result quotes the spawn marker and whose assistant text quotes the report marker **with the real id** returns only the real typed spawn, and the typed report marks it reported), `the_legacy_text_form_still_resumes` (a transcript with no typed record still derives the same answer from marker text), `a_legacy_transcript_resumes_on_the_frozen_marker_bytes` (the scan matches the pinned historical bytes, so a rename/re-wording wired back into the scan would fail this), `a_typed_teams_ended_note_is_not_re_folded` (a quoted `[teams-ended]` does not suppress the real note; the typed guard prevents a second), `crates/jack-core/src/session.rs` unit `typed_resume_events_round_trip_and_stay_additive` (the block is stored as `type: "jack_event"` and decodes back). Execution evidence **pending**: CI is the only build. | — | — (no reference behaviour reproduced; Jack design) |
| 2026-10-26 | **Old transcripts still resume, and the record is additive on disk.** A transcript written before this change has no typed record, so `ended_teammates` and the note guard fall back to the marker-text scan over the **frozen pre-#328 bytes** and reach the previous answer. A transcript written after it stores the typed block in `message.content` (`crates/jack-core/src/session.rs:848-857 @ dd09c5ee`) as `{"type":"jack_event", …}`; an older reader skips an unknown block type (`crates/jack-core/src/session.rs:892-902 @ dd09c5ee`), so the record never breaks resume. Only the interpreter changes — the human-readable text the model sees is byte-identical, and the wire request is unchanged because both adapters project the block off. | Same unit pair above; `crates/jack-core/src/session.rs:1091-1131 @ dd09c5ee`. Execution evidence **pending** (CI only). | `docs/spec/session/session-store.md` §4 (message shapes; §10 already allows record types beyond the four observed) | — (additive field, not a reference shape) |

**Non-coverage / declared limits.** (1) **Mixed-format transcripts:** once a transcript carries
*any* typed record it is treated as typed, and its marker text is not scanned. A transcript that
holds a legacy text-only event **and** a newly written typed event therefore ignores the legacy
one. In practice the ended-note path is unaffected across resumes because the note is re-folded
per process and the typed guard then makes it idempotent, but the limit is stated rather than
hidden; a full migration of legacy text into persisted typed records is a follow-up. (2) A
**purely legacy** transcript keeps the old ambiguity: a model or tool result that quoted a marker
in it is indistinguishable from a real event, because the reference-quality information does not
exist in those bytes. (3) The quoted-marker assertions are unit-level over the domain types; no
live `--resume` session replay is recorded at this rev. (4) Rename safety is **implemented, not
merely declared**: the legacy scan matches the private `LEGACY_*` bytes frozen at the pre-#328
format (`crates/jack-core/src/agent.rs:424-429 @ dd09c5ee`), and `a_legacy_transcript_resumes_on_the_frozen_marker_bytes`
pins those bytes, so re-wording the public display constants cannot change resume on an existing
transcript. No public constant is renamed in this MR; the point is that one now can be.
