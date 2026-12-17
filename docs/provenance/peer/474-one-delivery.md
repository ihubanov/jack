# Provenance — peer — one peer message delivered more than once (#474)

**Observed in Jack's own interactive session, established by reading the code at the seams.** No
reference behaviour is claimed here: the three deliveries are a defect in Jack's own delivery
path, measured on a live session (`kai-progress-reports`, pid 3392302) and then traced to the two
stores that produce them.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-13 | **A single inbound peer message is recorded in two stores that never tell each other what the model was shown — so one message reached the model three times.** (1) The transcript row journaled on arrival (`record_peer_message`); (2) the mid-turn `[peer inbox]` block, rendered by `peer_inbox::render` from `PeerInboxState::unpresented()` at the round fold (`fold_peer_inbox`, `agent.rs`) and marked presented; (3) a fresh `machine-turn` opened after the turn ended — `pending()` read the wake queue (`interactive.rs:4461`), which still held the body because the fold that consumed the inbox state knows nothing about the queue, and `drain()` at turn start had not run for the turn already in flight. The message was read by the model as its own block and then again as the input of a second turn. | Read the two stores and both consumers at `971cdce49`: the queue push at `interactive.rs:4091`, `pending()`/`drain()` in `peer_wake.rs` (`drain` is the only consumer and runs at turn start, `interactive.rs:5661`), and `fold_peer_inbox` in `agent.rs:16884`, which reads `PeerInboxState::unpresented()` and marks presented with no knowledge of the queue. Graded by `a_message_the_turn_already_presented_starts_no_second_turn` in `crates/jack-cli/src/peer_wake.rs` — a mid-turn arrival recorded in both stores, presented, then asserted to owe neither a wake nor a place in the next turn's input. | `docs/spec/peer/peer-message-frame.md` §4 | — |
