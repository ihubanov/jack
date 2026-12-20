# Provenance — sage — #397 a lesson read-back resolves only this write's own record

**The observation.** The read-back that recovers a memory id for a lesson write the node accepted
without returning one (HTTP 202 / `status:"indeterminate"`) matched on **content alone**
(`lesson_id_by_readback`, `crates/jack-sage/src/wire.rs`): it took the newest row in the lesson
domain whose content equalled the record just submitted. A record with the same content already in
the lesson domain — another lane's, another agent's, an earlier run's — is therefore
indistinguishable from this write's record, and the read-back would hand back that foreign id as
this write's id. Security review of #649 rated this MEDIUM.

**The fix.** Each lesson write now carries a fresh 128-bit nonce in its submitted content (a
`write_nonce` field on the record's JSON object; the node stores content verbatim), and the
read-back requires that exact nonce (`LESSON_WRITE_NONCE_KEY` / `lesson_write_nonce()`) plus, when
the node reports them, a `created_at` at or after the write (with the #561 skew bound) and a
matching `submitting_agent`. A read-back that finds no row carrying the nonce fails closed with
`SageError::Malformed` ("the submitted lesson record was not confirmed in the lesson domain")
rather than returning a foreign id. Same discriminator class as `write_readback_scoped` (#561).

**Graded by.** `crates/jack-sage/src/wire.rs`
`egress_tests::a_same_content_foreign_lesson_record_is_not_this_writes_id` — the node answers the
submit 202 with no `memory_id` while the lesson list already holds a row with the same content
written by another agent / an earlier run; the test asserts the foreign id is not returned. And
`egress_tests::a_lesson_readback_takes_this_writes_own_record_not_a_same_content_foreign_one` —
the same content appears as both a foreign row and this write's own nonce-bearing row; the test
asserts this write's own id is the one returned.

**Proofs.** Branch `by-jack/397-lesson-migration`, commit `d0e3275f3` on the remote, branch files
read in the worktree. Nothing here cites a reference tree.
