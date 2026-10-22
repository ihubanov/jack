# Provenance — dynmem — the meta-turn ledger (#228)

**Ported from the operator's own claude-local dynmem tier**, not from the running reference
(operator-authored, so the clean-room discipline is not engaged; there is no reference observation
to pin). The parity rows live in the lane's MR body; this fragment carries the one behaviour whose
absence is a correctness bug rather than a cosmetic gap.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-22 | **Harness feedback is marked, never mistaken for the user's words.** `jack_provider::Message` carries `is_meta` (`#[serde(default)]`, so transcripts written before the field decode as ordinary). The dynmem tier skips meta turns as a recall cue (`last_user_text`), as an objective pin (`observe_turn`'s candidate scan) and as a recall-store seed (`record_turns_to_store`) — otherwise the harness's own folded report, resume note, report-back nudge or recalled-memory attachment would define, and later recall, the user's objective. A meta message is still sent to the model exactly like any other; the wire encoding ignores the field. | Ledger row `a93727b` (#228); graded by `virtualize::tests::a_meta_turn_is_never_the_cue`, `session::tests::meta_turn_round_trips_as_meta_while_ordinary_turns_keep_the_bare_string`, and the `is_meta` arms in `agent::tests`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-22 | **Meta survives `--resume`.** The transcript wire keeps the bare-string shape for an ordinary user text turn (byte-identical to pre-#228) and adds `"is_meta": true` only for a meta turn; `message_from_wire` reads it back and defaults absent to `false`. Without this, a restart would re-read the harness's own report as the user's ask. | The `--resume` round-trip is the observable; graded by `session::tests::meta_turn_round_trips_as_meta_while_ordinary_turns_keep_the_bare_string`. | — | — (unit fixture) |
