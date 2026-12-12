# Spec: a degenerate model reply is discarded and retried once, never compacted (#380)

**Area:** `area::core` · **Issue:** #380 (operator ruling: note 28459, 2026-11-12) · **Status:**
specified, not implemented — the rung replaces "force one compaction", which resolved to H-04, now
`WONT` under the M13 ruling · **Register:** H-06 (`docs/harness-implementation-plan.md:73`)
**Anchor:** every `file:line` below is declared at `70b566c5` (the `origin/main` tip this page was
written against). §4.4's old text is `docs/AGENTIC_HARNESS_SPEC.md:129`.

> Clean-room: no reference source was read and no reference CLI was launched for this page. The
> claims below are (a) the operator's own ruling as recorded in GitLab, and (b) this repo's own
> documents. Nothing is attributed to the reference.

---

## 1. The ruling

Recorded verbatim on #380 (note 28459, operator Ivo, 2026-11-12):

> "yes I'm ok with that ruling" — a garbled model reply … is **detected, discarded from the
> conversation and never written to memory, then retried once**; if the retry is also degenerate,
> the turn stops with a visible error, and the discarded replies are logged for debugging. No
> compaction is involved.

This replaces the previous rung text at `docs/AGENTIC_HARNESS_SPEC.md:129`:

> ~~**Degenerate output:** force one compaction and retry; a second degeneration surfaces instead of
> looping.~~

The replacement is *narrower* and *cheaper* than what it replaces: compaction was a lossy summary
call, and the rung no longer needs one. The degenerate reply is simply **not kept**.

## 2. What counts as degenerate

A reply is degenerate when it is unusable as an instruction to the loop. The classes named in the
ruling:

| Class | What it means operationally |
|---|---|
| **Wrong language** | The reply's language is not the session's declared language (Jack answers in English; a reply in another language is unusable as a final answer, and a tool call's prose field inherited from the system prompt is not a substitute). |
| **Repetition loop** | The same phrase or sentence repeated past a bounded threshold, or the same tool call issued unchanged in a cycle. |
| **Stray special tokens** | Control/marker tokens leaked into user-visible text (e.g. a raw end-of-turn/role marker, a chat-template sentinel) — the reply is a formatting failure, not a considered answer. |
| **Cut-off reply** | The stream ended mid-sentence or mid-tool-call with no stop reason that accounts for it. |
| **Invalid tool call** | The tool call is malformed: unparseable arguments, an unknown tool name, or arguments that do not satisfy the tool's schema. |
| **Empty reply** | No text and no tool call. |

> **The empty class has since outgrown this page's budget.** §3.4's "exactly once" is the
> 2026-11-12 ruling; #813 later raised the budget to **3** with a backoff, and #169 added what
> happens after it is spent in a run nobody is watching. Both live in
> `docs/spec/core/post-stream-recovery-empty-burst-unattended.md`, which **extends** §3.4–§3.5
> rather than replacing them: the detect → discard → retry → surface ladder here is unchanged.

The threshold and the exact token/word lists are the implementer's to pin, and each class needs its
own asserted test — a detector that only catches the empty reply must fail the gate. The ruling
names the classes; it does not fix the numbers.

## 3. The required behaviour

Given a reply that the detector classes as degenerate:

1. **Detect.** Classify it before any consumer acts on it. The degenerate reply is never delivered
   to the user as a turn's answer, and never executed as a tool call.
2. **Discard from the conversation.** The reply is **not appended** to the transcript the next
   request is built from. This is the load-bearing clause: a degenerate reply that stays in history
   is a poisoned context for every later request, and would itself push the next request larger.
3. **Never write it to memory.** No SAGE submit, no dynmem observation, no task-board write, no
   recall-candidate — for the degenerate text *or* a summary of it. The existing memory write paths
   are the ones to bypass, not a new filter to add after them.
4. **Retry exactly once.** Re-issue the same request, with the degenerate reply absent. One retry —
   not a retry budget, not a backoff loop. *(The **empty reply** class has since been given a
   budget of 3 with a doubling backoff by #813, and an unattended escalation past it by #169 —
   `docs/spec/core/post-stream-recovery-empty-burst-unattended.md`. The other five classes still
   retry once.)*
5. **If the retry is also degenerate, stop the turn with a visible error.** Visible means the user
   sees a failure message; the turn does not end silently and does not present an empty success.
   *(For an empty burst in an **unattended** run, #169 adds: escalate and re-fire instead of
   ending, and surface the stall out of band — see the same page. An attended run ends here, as
   written.)*
6. **Log the discarded replies for debugging.** Each discarded reply is logged with enough context
   to post-mortem it (at minimum its class; the reply text, bounded, is preferable) alongside the
   request it answered.
7. **No compaction.** This rung does not compact, collapse context, summarise, or snip. It removes
   one reply and retries.

Step 7 is what makes this rung independent of H-30 (context collapse) and H-65 (reactive compaction),
which it previously depended on by leaning on compaction. It should therefore be implementable on
its own, and its gate should not require either of those to exist.

## 4. Why the old text could not stand

The previous rung said "force one compaction and retry". Compaction is H-04, and H-04 is `WONT`
under the operator's M13 ruling (`docs/operator-decisions.md`, 2026-10-17): dynamic memories
replaces conversation compaction. So the rung named a behaviour the project had already decided not
to build, with **no substitute named** — which is exactly the state the H-06 row recorded as
*"AWAITING OPERATOR"*. The ruling in §1 is that substitute.

## 5. The contract, stated so a test can assert it

- **D1 — discard:** after a degenerate reply, the next request's message list does **not** contain
  that reply. Assertable by diffing the request the retry builds.
- **D2 — no memory write:** a degenerate reply produces **zero** memory submissions. Assertable by
  counting submits across the failed-then-retried turn.
- **D3 — one retry:** exactly **one** extra model call is made. Assertable by counting model
  requests per turn (2 total: original + retry).
- **D4 — second degeneration stops:** a second degenerate reply ends the turn with a visible error
  and makes **no third** model call.
- **D5 — no compaction:** no compaction/collapse/snip call is made on the path. Assertable by
  asserting those call sites are not reached.
- **D6 — logging:** each discarded reply is present in the debug log.
- **D7 — per class:** each of the six classes in §2 is detected (one test each, or one table-driven
  test with a named case per class).

## 6. What this page does not settle

- **The detector's thresholds** — repetition window, cut-off detection, and the token list for class
  3. The ruling fixes behaviour, not numbers; the implementer pins them with tests.
- **What "visible error" renders as** in the TUI versus the non-interactive surface. Both must show
  *something*; the exact wording is the TUI plan's business.
- **Interaction with mid-reply retry (#372).** A fault *mid-stream* (transport) is not the same as a
  *completed but degenerate* reply; this rung is about the latter and must not double-retry with the
  former.
