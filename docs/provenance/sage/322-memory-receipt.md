# Provenance — sage — #322 `remember_fact` must say whether the fact was stored

**Observation (live session, bundle `507e22357`).** `remember_fact` answered only with the staging
note — `Staged (grounding: none). It is committed at the end of this turn if the turn verifies …` —
and nothing later told the model whether that commit happened. The tool's promise is honest but it
is a promise: at call time the record is client-side only, and the outcome lands at the verified
turn end.

**What made "stored" unobservable.** `MemoryCapture::finish_turn` mapped a sink `Err` to
`TurnCommit::default()` (`{committed: 0, dropped: 0}`), which is byte-identical to "this turn staged
nothing". A commit that never reached the node therefore read as a quiet turn; the only trace was
one session-scoped warning to the human, never to the model.

**Behaviour now.** The commit outcome is carried into the transcript as harness feedback
(`is_meta: true`, user role — never the user's words, and excluded from the turn's recorded request
by `last_text(…, skip_meta = true)`). Four shapes, and silence when there is nothing to say:

- committed > 0 → `stored N fact(s) on the node … durable … a later turn, including one after
  --continue, will find them by recall`;
- sink `Err` → `the facts staged this turn were NOT stored — the commit failed (<reason>) …`;
- unverified turn with drops → `dropped N staged fact(s) — this turn did not verify …`;
- nothing staged, or a sink with no staging half → no line at all (a receipt must not invent a
  count it did not measure).

The failing reason is kept on the capture (`last_failure`) and cleared by the next successful
commit, so a stale cause is never reported against a later turn.

**Graded by.** `crates/jack-core/tests/memory_capture.rs`
`a_verified_commit_receipt_says_the_facts_are_stored`,
`a_failed_commit_receipt_says_not_stored_and_names_the_cause`,
`an_unverified_turn_receipt_says_what_was_dropped` — each drives the real agent loop with a stub
sink that controls the commit half, and asserts the receipt text from `result.messages`.

**Not this row.** The board 403 (`Root is not an agent`) and the missing kanban write route are
separate #322 findings: the node's agent table is empty because Jack never calls the observed
`POST /v1/agent/register`. See the issue's two remaining items.
