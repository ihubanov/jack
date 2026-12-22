Relates to #775.

Reopened: #778 shipped in 0.2.5022 and the operator's next `SendMessage` from Claude Code still
timed out at the sender while landing in the pane. The question was whether that sender ever
half-closes, and when.

## What the sender actually does after the receipt

Measured against a real installed binary, official envelope, arrival recorded on a private
`replyTo` socket so delivery is observed independently of the ack:

| | receipts | timeouts | arrived | EOF after ack |
|---|---|---|---|---|
| idle session | 0.3 ms | 0 | 1/1 | 0.6 ms |
| mid-turn, ×12 | 12/12, all ≤ 6.1 ms | 0 | 12/12 | **17–31 ms** |

It **does** half-close — promptly when idle. The ack was never the loss; delivery was 12/12. The
loss is the **release**: EOF is ~30× slower against a busy session, because there the read loop is
inside the delivery callback and its EOF queues behind a whole turn. #778's fixed 200 ms grace is a
guess about another process's schedule, so a sender that closes later than it still waits out the
turn.

## Fix

The read side moves to its own scoped thread and delivery stays on the caller's thread, receiving
frames over one FIFO `mpsc` channel — order preserved, no `Sync` bound added to `on_message`, and
the callback still completes before `serve` returns. The read loop is therefore always parked in
`read_line`, sees the FIN the moment it arrives, and writes the EOF unconditionally at EOF.
`sender_closed`, `readable_within` and `CLOSE_GRACE` are now dead and removed.

## Test

`a_sender_that_half_closes_later_than_the_grace_is_still_released_promptly` holds the connection
600 ms — past any grace a probe could wait for — then half-closes while the callback blocks, and
requires EOF within 700/300 ms. It fails on the 200 ms #778 shape.

`cargo fmt -p jack-peer -- --check` clean and `cargo test -p jack-peer --lib inbox::` green on the
Jetson (touched tests only; this machine does not build).

Not a closing keyword: `Relates to #775` — architect closes.
