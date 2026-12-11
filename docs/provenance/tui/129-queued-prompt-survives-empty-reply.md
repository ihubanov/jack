# 129 — a queued operator message survives a turn that ends on an empty reply

**Provenance class: `observed` — Jack's own tree, no reference behaviour claimed.**

## Observation

#379 gave the pane its "queued" line and #332 gave the queue a delivery *mark* so a settled turn
drops what it carried instead of running a duplicate follow-up turn. Both are right for a turn that
answers. Neither covers the turn that does not: `PromptQueue::peek` never removes anything, so the
prompt is still in the queue and the MARK alone decides its fate — and the interactive turn arm
decided that fate on `Some(Ok(result))`, i.e. "the turn returned", not "the turn said something".

The reported sequence is the gap:

```
-!- queued — the model sees it at the next tool call
-!- the model replied with no content: … stop_reason=none …
```

The transport failed, no tool call came, so the second line contradicts the first: the prompt was
folded into a turn that produced nothing, `discard_delivered` dropped it on the way out, and the
operator had to type it again. Jack's own text for the case — "a transport failure, not an empty
answer: the turn can be continued" — was the strongest argument that the turn's context, and with it
the queued message, should have survived.

## The fix

`TurnVerdict::Empty` is the existing, already-computed predicate for "this reply carried no text and
no tool call", and `result.verdict(&model)` is consulted a few lines below for the notice. The arm
now reads it once: on an empty verdict with anything marked delivered, it calls `clear_delivered`
(keep the prompt, forget the mark) instead of `discard_delivered`. The outer loop's
`take_queued_turn` then makes that prompt the very next turn, which is what the pane's promise
literally said would happen.

`PromptQueue::has_delivered` is new and small on purpose: `clear_delivered` is a no-op on an empty
set, but calling it unconditionally would be a lie in the code — the branch exists *because*
something was delivered. Every other settled turn keeps today's behaviour exactly.

Defect 2 of the issue (retry the transport failure instead of ending) stays #94's; this is the
data-loss half only, as the issue scopes it.

## Evidence

| Date | What was observed | Where | Files | How verified |
|---|---|---|---|---|
| 2026-12-10 | The delivery mark, not the queue, decides whether a queued prompt survives: `peek` is documented non-destructive and `discard_delivered` is the only remover on a settled turn | `crates/jack-core/src/agent.rs` `PromptQueue::peek` / `::discard_delivered` | `crates/jack-core/src/agent.rs` | read of both, beside the #332 contract on `QueuedPrompt` ("every unsafe teardown clears the marks") |
| 2026-12-10 | The settled arm discarded before ever asking whether the turn produced anything — it was reached for an empty reply, so the reported loss was structural, not a race | `crates/jack-cli/src/interactive.rs`, `Some(Ok(result))` arm | `crates/jack-cli/src/interactive.rs` | the empty-reply notice fires 60 lines later off `result.verdict(&model)`, proving the same arm serves both outcomes |
| 2026-12-10 | An empty verdict already has a name, so the new branch needs no new detection | `LastTurnFacts::empty_reply_error` / `TurnVerdict::Empty` | `crates/jack-core/src/agent.rs` | read of the verdict match used by the notice below the edit |
