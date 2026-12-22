# Provenance — peer — #775: the sender's EOF is released as soon as it half-closes, not after a guessed grace

**Reopened after #778 shipped.** #778 (0.2.5022) moved the EOF in front of the delivery callback by
PROBING the socket for a half-close with a fixed 200 ms grace. On 0.2.5022 a Claude Code
`SendMessage` to a live Jack session still timed out at the sender while landing in the pane.

**Observation, measured on a real installed binary.** A probe speaking the official runtime's own
envelope, binding its own `replyTo` socket (so arrival is recorded independently of the ack) and
timing each phase:

| | receipts | timeouts | arrived | EOF after ack |
|---|---|---|---|---|
| idle session | 0.3 ms | 0 | 1/1 | 0.6 ms |
| mid-turn, ×12 | 12/12, all ≤ 6.1 ms | 0 | 12/12 | **17–31 ms** |

The ack is not the loss — it arrives in single-digit milliseconds either way. The loss is the
RELEASE: EOF is ~30× slower against a busy session. There the probe does see the FIN and shuts the
write side, but a sender that closes even slightly later than the 200 ms grace finds the read loop
already inside the callback, so the EOF queues behind a whole turn and the sender reports "Timed out
sending" for a message that landed. No grace value fixes that on its own — it is a guess about
another process's schedule.

**Cause (file:line).** `crates/jack-peer/src/inbox.rs` ran the delivery callback `on_message` inline
on the read loop's own thread, and the EOF could only be written from that same thread, either
after the callback or — in the #778 probe arm — before it, when a fixed grace had happened to catch
the FIN.

**Fix shape.** The read side moves to its own scoped thread; delivery stays on the caller's thread
and receives frames over one FIFO `mpsc` channel, so order is preserved, no `Sync` bound is added to
`on_message`, and the callback still finishes before the function returns. The read loop is
therefore always parked in `read_line`, sees the sender's FIN the moment it arrives, and writes the
EOF unconditionally at EOF. `sender_closed`, `readable_within` and the `CLOSE_GRACE` constant become
dead and are removed.

**Test.** `a_sender_that_half_closes_later_than_the_grace_is_still_released_promptly` holds the
connection 600 ms (past any grace #778 could have waited for), then half-closes while the callback
blocks, and requires EOF within 700/300 ms. It fails on the 200 ms #778 shape.
