# Provenance — session — #520 effective model on assistant transcript rows

The transcript's assistant rows must say **which model served the turn**, so a `/model` switch is
confirmable from the transcript alone. The expected shape is observed in the pinned capture: an
assistant row's `message` object carries `model` (the served id), beside `role`/`content`/`stop_reason`/
`usage` (`conformance/fixtures/session/transcript.jsonl`; `docs/spec/session/session-store.md` §4.2).
Jack wrote that row without a `model`, so every turn read as `model: null` (issue #520) and a switch
could not be confirmed from the transcript.

The fix is **Jack's own**: the provider's response carries the served model id (the Messages wire's
`message_start.message.model`; the OpenAI wire's response/chunk `model`), and Jack now records that —
not the configured/requested id — on each assistant row. It therefore follows a mid-session `/model`
switch on the very next row. The witness is the unit test
`a_model_switch_is_visible_in_the_transcript_rows` (stub provider; provider alias differs from the
request id, and the pre-switch row keeps the old id while the post-switch row shows the new one).

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-09 | An **assistant** transcript row carries the effective model as `message.model` (inside the row's `message` object), recording the id the **provider reported** for that turn — not a config value read at startup — so a `/model` switch appears on the next assistant row and earlier rows keep their own id | Observed shape: `conformance/fixtures/session/transcript.jsonl` assistant row carries `message.model`. Defect: issue #520's reported `model: null` on every turn. Fix: Jack's own wiring + the stub-provider test `a_model_switch_is_visible_in_the_transcript_rows` (the CI run of that test is the witness; it was **not** run on the authoring host) | `docs/spec/session/session-store.md` §4.2 | `session/transcript.jsonl` |
