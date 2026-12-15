# #333 — a peer send to a busy session must ack at once

**Area:** `area::peer` · **Issue:** #333 (recurrence of #908)
**Spec:** `docs/spec/peer/peer-message-frame.md` §3 (the acknowledgement)

## The report

`SendMessage` to a session that was mid-turn on a long tool step came back
`Timed out sending to /tmp/jack-1000/<pid>.sock` with delivery `unconfirmed` — four times in one
day against one session. The message had **landed**: the receiver showed it, acted on it at its
next tool call, and the sender had already re-sent, so the turn carried duplicates.

The sender's own contract is that a report must distinguish *delivered* from *lost*. A timeout on
a message that landed is worse than a failure, because the honest reading of it is "resend".

## What was already true, and where the ack sits

The #908 fix is **present in `origin/main`** (`cc9e7b205` is an ancestor; verified with
`git merge-base --is-ancestor`, not by reading a branch name — the same commit is on `gitlab/*`
too, which is what made the check worth doing). So this is a recurrence, and the ack ordering it
introduced is not the thing to re-fix.

Read at `crates/jack-peer/src/inbox.rs:352-358`: the reply bytes are written and flushed **before**
`on_message(frame)` runs. `serve` (`:226-234`) additionally accepts on the loop and hands each
connection to its own thread, so a busy handler stops neither the accept nor the ack. The receipt
is "enqueued", which is the only claim the sender needs and the only one that is true.

Both production call sites reach that path — `crates/jack-cli/src/peer.rs:452` (interactive) and
`crates/jack-cli/src/turn.rs:2271` (held) both go through `SessionPeer::bind` → `inbox.serve` —
so neither can leak a slow ack of its own. The callback they install is where the work that could
block lives: the #749 inbound gate, the journal write, the queue push and, on the interactive
path, `notify_one` (`peer.rs:3800-3828`).

## What was NOT pinned, and the observation that closes it

`crates/jack-peer/src/inbox.rs:547`
(`a_busy_receiver_still_acks_inside_the_sender_timeout`) pins the ordering at the **transport**,
with the sender bounded by `client::RECEIPT_TIMEOUT`. Nothing pinned it at the **production
seam** with the real `SessionPeer::bind` wiring, and the bound it asserts is the timeout itself
rather than a margin a reviewer can read. That gap is why a recurrence could be reported against
a tree whose unit test was green.

New row, `crates/jack-cli/src/peer.rs`
(`a_peer_send_to_a_mid_tool_call_session_acks_inside_one_second`), drives the real `bind` and the
real transport (`client::send_message_tracked`, the exact function `deliver_tracked` calls for a
Jack peer) against a callback parked on a channel — the mid-tool-call shape — and asserts:

1. the reply is a `delivered` receipt (the receipt the sender was denied);
2. **elapsed < 1 s**, so a regression to "ack after the callback" fails with a readable number
   rather than a bare io error, and is tighter than the 5 s timeout the bug used to ride out;
3. the frame reached the queue **while the callback is still parked**, and is `unpresented()`
   from the inbox state — the ack is true, the item is there for the next step;
4. `open().len() == 1`, so one send is one item and a re-send is genuinely unnecessary.

## Not established

- **Why it recurred in the field if the ordering was already right.** Not measured here; the
  candidates are the callback's journal write and the turn holding a lock the queue push needs,
  but neither has been driven under a real lock on this tree. The new row pins the guarantee, not
  the field cause.
- The 1 s bound is a chosen margin, not an observed number: no capture of the failing send's
  actual elapsed time exists.
- The reporter's exact wording ("Timed out sending", `unconfirmed`) does not appear as a literal
  in `crates/`; it is assembled from the transport's error and the receipt label, so the message
  text alone cannot locate the failing arm.
