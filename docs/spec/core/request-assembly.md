# Request assembly — the live ask and recalled memory (#337)

**Anchor:** every `file:line` below is declared at `a0e8ed48`. The worktree this page was written
in stands at `eceeeb4d`, which touches only `docs/provenance/**` and `ops/provenance-build.sh`, so
the crate line numbers are identical at both shas. **Exception — the #337 fix-head cites** (§1, §5,
and the Status below) are declared at `354d7099`, the head of core MR !798, which is **unlanded**.
`eb0f4300` was an earlier head of the same MR; !798 rebased onto `e6375f7d` once !791 landed. The
four files these cites live in are byte-identical at the two heads — `agent.rs` blob `3a09f687`,
`thread.rs` `32667360`, `runner.py` `f1742b2c`, the fixture meta `7f849678` — so the rebase moved
the anchor without moving a line. Those lines move when it rebases again, and the landed sha
replaces this anchor.

**Status:** the contract in §1 is pinned and the second arm's predicate literal is now
**resolvable** at the fix head `354d7099` — `"[earlier prompt — not the live request]"`
(`crates/jack-core/src/agent.rs:3687`) guarded by a non-empty live ask, `source == Pin`, and an
item text that is not the live ask (`agent.rs:3717-3722`). The conformance fixture already carries
the literal and is `status: active`
(`conformance/fixtures/core/337-current-ask-on-last-request.meta.json:4,18`, `354d7099`). What is
**not** yet measured is the GREEN row of §6: the fix head's `conformance` row (108921, pipeline
6947) has not started. Nothing in this page is greened by guesswork.

## §1 The contract

On **every** model request, the turn's current user message is present **verbatim as a user-role
text block** of that request. Content recalled from earlier session content may appear only inside
a recalled block (`<recalled-memory>`, `<mid-turn-recall>`).

An **older prompt** that recall carries (a pin-derived item, `RecallSource::Pin` via
`Pin::as_recalled`, `crates/jack-dynmem/src/thread.rs:184-191`, `a0e8ed48`) must be marked **past**
with the literal `"[earlier prompt — not the live request]"`
(`crates/jack-core/src/agent.rs:3687`, `354d7099`), applied where the live ask is non-empty, the
item's source is `RecallSource::Pin`, and the item text is not the live ask
(`agent.rs:3717-3722`, `354d7099`). The quantifier is prompts, not
every recall item: standing slots, the done ledger, decisions and transcript slices are not
prompts and must not carry "earlier prompt" wording. The **live** ask never receives the marker:
the read side already skips pins whose text is verbatim in the emitted tail.

Two consequences worth stating because they are the two ways this contract can be faked:

* "The cue resolved to the right text" is **not** the contract. The cue is an internal query key;
  it does not reach the wire (see §4).
* "The prompt appears somewhere in the request" is **not** the contract. At `a0e8ed48` the prompt
  appears inside the recalled block; the defect is that it is *only* there.

## §2 The observed failure (live, `a0e8ed48`)

Session transcript: `~/.jack/projects/-media-data-fun-noSync-tools-jack-wt-jack-trial/eea2e1b2-ecf4-475e-a916-09a519571ac5.jsonl`
(94 records, 563,108 bytes; recorded `version: unknown`, branch `HEAD` — the build sha comes from
the supervisor's own text in L64, not from the file's metadata).

| record | time (UTC) | content |
|---|---|---|
| L3 | 17:27:43 | the **older** ask: "SAGE check only, no other work: 1) call sage_backlog … 2) recall … quote one hit." |
| L64 | 17:50:51 | the **current** ask: "Supervisor: new build (main a0e8ed48 …) … read the 7 report files … append a 'Session 3 findings' section …" |
| L65–L86 | 17:50:51–17:52:01 | 15 tool rounds for the current ask; two results alone are 20,088 and 44,078 characters |
| L87 | 17:52:23 | "I'll ignore the report files I glanced at (that task was already completed per my earlier turn) **and run the SAGE check that's actually being asked**." |
| L93 | 17:52:50 | the final answer is the answer to **L3** ("1) `sage_backlog` **works** now …") |

Total message content across the transcript is 267,988 characters (≈67k tokens), well above the
fold budget of 16,000 (`virtualize.rs` `DEFAULT_BUDGET`), so the fold engaged during this turn.

## §3 Measured negative — the JSONL does not persist request bodies

This is a measurement, not an omission. The file's record types are `queue-operation` (8), `user`
(41), `assistant` (41) and `last-prompt` (4); its keys are `message.content[].{type,text,tool_use_id,name,input,is_error}`
and `toolUseResult.content`. There is **no** `messages` array of a built request, no request
object, no token count.

The debug log is not a substitute either: the live transport writes
`model request status=<code> attempt=<n>` and never the body (`live.rs:275-280`, "never the body").
So the request shape can only be measured by capturing what the binary puts on the wire — see §5.

## §4 Mechanism at the anchor (why it happens)

* `virtualize.rs:1015-1017` — `is_user_turn()` is `role == User`, so a tool-result-only message is
  a "user turn".
* `virtualize.rs:742-744` — guard (1) "never evict the final user turn" therefore pins the
  **newest user-role item**, which mid-turn is a tool result, not the message that opened the turn.
* `virtualize.rs:710-711` and `806-857` — `live_step_start` and the token trim protect the step in
  flight and the final item; neither protects the turn-opening prompt, which can move into `older`.
* `virtualize.rs:656-689` — `resolve_cue` still resolves to the turn-opening text (the last
  text-bearing, non-meta user turn), but the cue is used to query recall; it is not rendered into
  the request.
* `agent.rs:3667-3695` — the attachment renders recall hits as `- <text>` bullets under
  `<recalled-memory>` + `TRUSTED_CONTINUITY`, with no per-item past marker at this sha.
* `agent.rs:2811-2833` — `record_transcript` writes every text-bearing user turn (including the
  current ask) into the recall store **before** the fold reads it, so the ask can return as a
  recalled bullet after being evicted from the verbatim tail.

This explains the observed behaviour in §2 without any claim about the model: the last request of
that turn carried tool traffic plus a recalled block, and the only instruction-shaped content in it
was an older ask.

**Premise to discard.** The comment at `crates/jack-core/tests/dynmem_fold_message.rs:69-70` says the
live turn's ask "stays in the tail" under #333. It does not: `live_step_start`
(`virtualize.rs:710-712`) returns the newest non-user item, `split_tail_safe` (`:733-749`) moves the
cut to it, and for that test's 8-message `h1` the cut lands at index 6, so `older` = 0..6 — which
contains the ask at index 2. That test passes because the second fold's cue is resumed from the
cache (`h2` has no user text), not because the ask stayed. That comment is the bug wearing a
comment; do not cite it as current behaviour.

## §5 The witness

`conformance/fixtures/core/337-current-ask-on-last-request.meta.json`, `kind: "wire"` (a driver in
`conformance/runner.py`). The driver runs `jack -p <prompt>` against a local stub gateway that
records every request body and answers 12 `Read` tool calls with a 20 KB result before one final
text turn. It then asserts on the **last** POST:

* **Arm A** — the current user message is present verbatim as a user-role text block.
* **Fail-closed preconditions** — fewer than two model requests, or no recalled block in the last
  request, is a failure: a run where the fold never engaged would otherwise pass vacuously.

**Arm B.** It asserts that an older, memory-recalled *prompt* is marked past, and the fix head now
ships both things it needs: the literal (`agent.rs:3687`, `354d7099`) and its guard
(`agent.rs:3717-3722`, `354d7099`). A single-turn wire run carries only the live ask, so the driver
can reach one of three outcomes (`conformance/runner.py:908-922`, `354d7099`): `exercised
(positive)`, `exercised (fail-closed)`, or `not exercised (no pin bullet)`. **`not exercised` is not
a problem** — Arm A is this fixture's gate. The driver does fail if the live ask's own recalled
bullet carries the marker (`runner.py:901-907`). The positive half is core's Rust test
`an_older_prompt_is_marked_past_and_the_live_ask_is_not` (`agent.rs:4248`, `354d7099`), which
renders an older pin item and the live ask in one request; no wire run can produce that pair.

## §6 Evidence log

| arm | sha | job | result |
|---|---|---|---|
| RED (arm A) | `a0e8ed48` | CI job 107051 (pipeline 6871 `build`, artifact `jack-v0.2.0-ga0e8ed481-linux-x64.tar.gz`) | **measured** — 12 Read rounds against the recording stub, then `FAIL arm A: the current user message is not present verbatim as a user-role text block in the last request (3 messages, 1 text block(s))`. The fail-closed fold arm did **not** fire, so the fold did engage: the ask is missing from a request that already carries a recalled block |
| GREEN | `354d7099` (fix head, unlanded) | `conformance` row 108921, pipeline 6947 (`refs/merge-requests/798/head`, `354d7099`) | **not measured — no executed row exists at this rev.** Row 108921 was `created` at this read and the pipeline `pending` (21 rows, 0 started). The earlier head's row, p6938 job 108744, is **void by supersession**: !798 rebased to `354d7099` at 20:52:44Z and 108744 was canceled at 20:52:46.9Z with `started_at: null` — never executed. A superseded pipeline is not a witness in either direction |

The case is already `status: active` and carries `expect.recalled_past_literal` at the fix head
(`337-current-ask-on-last-request.meta.json:4,18`, `354d7099`). What the page still owes is the
measured GREEN row, which is row 108921's to produce; until it executes, §6 records the measured
RED alone.
