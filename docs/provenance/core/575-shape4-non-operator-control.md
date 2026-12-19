# Provenance — core — the #575 shape-4 subtraction stays the operator's own words

Jack's own design, not a reference observation: the subtraction and its control are both this
repository's own code and its own test, and no reference behaviour is claimed.

## The observation

`#575` shape 4 (in main via `#624`, commit `5409d312c`) made `operator_remembered_words` collect
EVERY non-meta user turn in the transcript — each cut at its first harness block (`user_words`) —
plus the live pins, and subtract that text from the recall latch. The shape-4 test
(`agent::recall_origin_latch_469::an_older_operator_briefs_named_path_is_not_latched_when_a_later_turn_recalls_it`)
proved the operator side (older turn, pin-only, and a control that a recalled outside path still
refuses) but had no arm for the other half of the brief: that the subtraction must NOT swallow
recalled **non-operator** text.

The gap is real, not cosmetic. `operator_remembered_words` filters on
`message.is_user_turn() && !message.is_meta()`. A peer message is a **non-meta user turn** whose body
opens with `<peer-message from=` (`PeerMsg::as_message`, `agent.rs:41180`), so it enters the filter
and is excluded only by the `user_words` harness-block cut (`HARNESS_MARKERS`, `agent.rs:3080`,
which lists `<peer-message from=`). Model-authored text is a `Role::Assistant` message and is
excluded by `is_user_turn`. If either arm were dropped — the cut removed, or `Role::Assistant`
text collected — a stranger's or the model's own earlier words naming a path would enter the
subtraction, un-latch the recall's refusal of that path, and re-open the `#419` / `#466`
protection.

## The fix

Test-only: no production behaviour changed. A new control test
`a_peer_or_model_text_naming_a_path_is_still_latched` in
`crates/jack-core/src/agent.rs` (`mod recall_origin_latch_469`) asserts both arms against a path
OUTSIDE the workspace (so the latch alone refuses it and neither arm is vacuous):

- Arm A — a peer message (`<peer-message from="peerA" identity="unverified">…`) naming the path,
  older than the newest operator ask, is stripped by the harness cut and the path stays refused.
- Arm B — a `Role::Assistant` message naming the path is not a user turn and the path stays refused.

**What makes it red if the subtraction overreaches:** drop the `user_words` cut from
`operator_remembered_words` (arm A stops refusing) or collect `Role::Assistant` text (arm B stops
refusing).

## Measurement

- RED/GREEN not measured on this machine — the tests are to be run on the remote CI executor (the
  same one that ran the shape-4 test).
- `bash ops/provenance-build.sh` and `--check` results recorded in the PR body.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-19 | **The shape-4 subtraction is the operator's own words only.** A recalled path named by a peer message (a non-meta user turn whose body opens with `<peer-message from=`) or by model-authored assistant text must remain latched and refused; adding `a_peer_or_model_text_naming_a_path_is_still_latched` pins both arms. | Code read in `crates/jack-core/src/agent.rs`: `operator_remembered_words` (agent.rs:3010) filters `is_user_turn() && !is_meta()`, `user_words` cuts at `HARNESS_MARKERS` (agent.rs:3080, incl. `<peer-message from=`), `is_user_turn` is `role == Role::User` (`crates/jack-dynmem/src/virtualize.rs:1753`). Graded by `agent::recall_origin_latch_469::a_peer_or_model_text_naming_a_path_is_still_latched`. **NOT MEASURED ON THIS MACHINE — run on the remote CI executor.** | `docs/spec/core/cli-surface.md` | `crates/jack-core/src/agent.rs` |
