# Provenance — perm — the own-session recall exemption was keyed on session, not authorship (#656)

**Jack's own design, not a reference observation.** The finding is security's MEDIUM review of the
#575 own-session exemption on PR #656 (`9872b869f4`); the fix has no reference counterpart.

## The observation

`Agent::recall_text_of` exempted a recalled item's RELATIVE named paths from the #419 latch on
`provenance.session == own_session_id()` alone. The session id is stamped by the write seam from
`thread.session_id()`, and `record_transcript` stored every non-meta user turn under it — and an
inbound peer message (`PeerMsg::as_message`, `is_meta: false` per #464) is such a turn, pushed into
the same message vector.

Attack path security named: a peer writes `cat build/secret.txt` in turn N (correctly refused on the
peer channel); that turn is stored under this session's id; a later turn recalls the chunk, sees
`own == true`, and drops its relative named paths at the latch; the later `cat build/secret.txt` is
then no longer refused by the recall channel.

The discriminator has to be the stored turn's AUTHORSHIP, stamped where the turn is written.

## The fix

- Write seam: `record_transcript` (`crates/jack-core/src/agent.rs`) computes
  `operator_origin = (0..message.content.len()).all(|block| !is_harness_block(message, block))` —
  fail-closed, so any turn carrying a `<peer-message from=` block or a merged harness nudge is not
  the operator's words — and passes it to `sink.record(session, &id, &text, operator_origin)`.
- Store: `DynmemStore::record` (`crates/jack-core/src/dynmem.rs`) gained the `operator_origin: bool`
  argument and stamps `meta["operatorOrigin"]`; `chunk_operator_origin` reads it back into
  `RecallProvenance.operator_origin` (`crates/jack-dynmem/src/virtualize.rs:158`, defaulting `false`
  when absent so pre-#656 rows never regain the exemption).
- Latch: the own-session exemption in `recall_text_of` now requires BOTH own-session and
  `item.provenance.operator_origin`.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-20 | **The #575 own-session recall exemption requires operator authorship, not just the session id.** A peer-authored (or harness-augmented) turn stored under this session keeps its relative named paths latched, so a later `cd /outside && cat build/secret.txt` is still refused by the #419 guard; an operator-authored own-session chunk still does not latch. | **Measured on the Jetson (`jetson-agx-orin`) by the worker's `/tmp/jack-fleet/656-verify.sh` run** (slot `jack-spec`, git-ls-files tarball of the worktree, `cargo test -p jack-core --lib -- …`). Discriminator in the copied tree: `grep -c item.provenance.operator_origin crates/jack-core/src/agent.rs` = 1, `grep -c operatorOrigin crates/jack-core/src/dynmem.rs` = 3; compile `rc=0`. GREEN: `a_peer_authored_own_session_recalled_relative_path_still_latches`, `a_peer_origin_is_not_masked_by_an_earlier_recall_latch`, `an_own_session_recalled_relative_path_does_not_latch` → `test result: ok. 3 passed; 0 failed`; `recall_carries_the_session_and_workspace_the_write_seam_recorded`, `record_writes_a_typed_edge_into_the_chunk_meta`, `a_replayed_sparse_row_is_offered_again_but_a_dense_one_is_not` → `ok. 3 passed; 0 failed`. RED arm (strip ONLY the `&& item.provenance.operator_origin` clause): `a_peer_authored_own_session_recalled_relative_path_still_latches ... FAILED`, rc 101, panicking at `crates/jack-core/src/agent.rs:46404:13` with `a peer-authored own-session relative path must still latch; got None`. `cargo fmt --all -- --check` rc=0. | `docs/spec/perm/permission-model.md` §3 | `an_own_session_recalled_relative_path_does_not_latch`, `a_peer_authored_own_session_recalled_relative_path_still_latches` in `crates/jack-core/src/agent.rs` (module `recall_origin_latch_469`) |
