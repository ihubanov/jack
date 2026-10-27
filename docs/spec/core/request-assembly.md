# Request assembly — the live ask and recalled memory (#337)

**Anchor:** every `file:line` below is declared at `a0e8ed48`. The worktree this page was written
in stands at `eceeeb4d`, which touches only `docs/provenance/**` and `ops/provenance-build.sh`, so
the crate line numbers are identical at both shas.

**Status:** the contract in §1 is pinned; the second arm's predicate literal is **not yet
resolvable** (core #337, unlanded). The conformance case ships `pending` until that literal exists
— see §5. Nothing in this page is greened by guesswork.

## §1 The contract

On **every** model request, the turn's current user message is present **verbatim as a user-role
text block** of that request. Content recalled from earlier session content may appear only inside
a recalled block (`<recalled-memory>`, `<mid-turn-recall>`).

An **older prompt** that recall carries (a pin-derived item, `RecallSource::Pin` via
`Pin::as_recalled`, `crates/jack-dynmem/src/thread.rs:184-191`) must be marked **past** with the
predicate the fix ships (literal named at the fix sha, not here). The quantifier is prompts, not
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

**Arm B is deliberately not written yet.** It asserts that an older, memory-recalled *prompt* is
marked past, and it needs two things that do not exist at `a0e8ed48`: core's predicate literal and
its anchor at the fix head. Writing it now would mean inventing the literal (a green-by-guess) or
asserting against a render the fix may not ship. It lands with the fix, as a substring assertion on
the recalled block's text (the per-item seam is the badge suffix, `agent.rs:3684`).

## §6 Evidence log

| arm | sha | job | result |
|---|---|---|---|
| RED (arm A) | `a0e8ed48` | CI job 107051 (pipeline 6871 `build`, artifact `jack-v0.2.0-ga0e8ed481-linux-x64.tar.gz`) | **measured** — 12 Read rounds against the recording stub, then `FAIL arm A: the current user message is not present verbatim as a user-role text block in the last request (3 messages, 1 text block(s))`. The fail-closed fold arm did **not** fire, so the fold did engage: the ask is missing from a request that already carries a recalled block |
| GREEN | core #337 fix sha | — | not measured; requires the shipped predicate literal |

The case stays `pending` until core's #337 commit fills `expect.recalled_past_literal` and sets
`status: active`. That flip is one commit in core's MR; this page records the measured pair.
