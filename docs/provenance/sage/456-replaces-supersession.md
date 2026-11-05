# Provenance — sage — #456 REPLACES supersession (mechanism + hooks)

`RememberRequest` has carried `replaces_memory_id` / `replacement_reason` since the client shape was
pinned, but nothing populated them and the submit body dropped them: the REPLACES id could never
reach the node. This change is the **write-path mechanism and its measurement hooks**, behind the
default-off operator flag `JACK_SAGE_REPLACES`. It deliberately does not decide that the node honours
a replacement — that is the #455 (Hunch v2.1.0) dependency and is **UNMEASURED** here.

The field names are the ones already pinned by the captured client contract, not guessed:
`docs/spec/sage/sage-client.md` §3.1 (`sage_remember{…, replaces_memory_id, replacement_reason}`)
and `docs/provenance/beast/91-sage-client.md` (the observed `sage_remember` request fields). The
in-tree `RememberRequest` serializer already emits exactly those keys.

**Clean-room.** No reference source tree was read. The names come from the in-repo spec/capture
above; the A/B plan is GitLab issue #456 note `24405`. No node was started or queried for this
change.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-04 | **The submit body carries both replacement fields only when `JACK_SAGE_REPLACES` is on.** Off, the body is byte-identical to the pre-flag wire even if a caller sets the fields. On, a non-empty `replaces_memory_id` and an optional `replacement_reason` are serialized under those exact names; a blank id is refused before anything is signed. | Code-read of the plan's ground truth plus the captured field names cited above; pinned by `crates/jack-sage/src/wire.rs::the_replaces_flag_off_leaves_the_submit_body_byte_identical`, `::the_replaces_flag_on_carries_both_replacement_fields`, `::the_replaces_flag_on_refuses_a_blank_replacement_id`. | `docs/spec/sage/sage-client.md` §3.1 | — (no fixture changed) |
| 2026-11-04 | **Acceptance is not application.** The write audit records the accepted `memory_id` but derives `applied` only from a read-back that observed the old id `deprecated` and the new record present; a submit 2xx can never set it. This is guardrail class 3 of the plan. | Pinned by `crates/jack-sage/src/write_audit.rs::an_accepted_replacement_without_readback_is_not_applied` and `::only_a_complete_readback_marks_a_replacement_applied`. | `docs/spec/sage/sage-client.md` §2.3 | — |
| 2026-11-05 | **With `JACK_SAGE_REPLACES` on, a recall result set collapses an accepted replacement pair to the newer record** when both its old and new ids are present; flag off is exact identity. Only the pair direction recorded by the accepted write is used — the collapse never reorders, scores, or filters on relevance, and it is not a recall judge. If the new id is absent the old record is kept. The pair set is process-local, so after a restart the node-side `status_filter = committed` is the only guarantee. | Pinned by `crates/jack-sage/src/wire.rs::the_replaces_collapse_is_identity_without_a_pair`, `::the_replaces_collapse_drops_the_old_only_when_both_are_present`, `::the_replaces_collapse_leaves_the_set_when_the_new_record_is_absent`, `::the_replaces_collapse_leaves_the_set_when_the_old_record_is_absent`, `::the_replaces_recall_is_unchanged_with_the_flag_off`, `::the_replaces_recall_collapses_a_both_present_pair_with_the_flag_on`. | `docs/spec/sage/sage-client.md` §2.3 | — (no fixture changed) |
