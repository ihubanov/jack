# Request assembly — the live ask and recalled memory (#337)

**Anchor:** every `file:line` below is declared at `a0e8ed48`. The worktree this page was written
in stands at `eceeeb4d`, which touches only `docs/provenance/**` and `ops/provenance-build.sh`, so
the crate line numbers are identical at both shas. **Exception — the #337 fix cites** (§1, §5, and
the Status below) are declared at `06212ff1`, the merge commit that landed core MR !798
(`M^2 = 5e351e80`, the tested head). The four files these cites live in are byte-identical to the
pre-merge head — `agent.rs` blob `3a09f687`, `thread.rs` `32667360`, `runner.py` `f1742b2c`, the
fixture meta `7f849678` — so the merge moved the anchor without moving a line; each cited line
range was re-read at `06212ff1` when this anchor was re-pointed from the MR head `354d7099`.

**Status:** the contract in §1 is pinned and the second arm's predicate literal is
**resolvable** at the landing sha `06212ff1` — `"[earlier prompt — not the live request]"`
(`crates/jack-core/src/agent.rs:3687`) guarded by a non-empty live ask, `source == Pin`, and an
item text that is not the live ask (`agent.rs:3717-3722`). The conformance fixture carries the
literal and is `status: active`
(`conformance/fixtures/core/337-current-ask-on-last-request.meta.json:4,18`, `06212ff1`). Both
halves of §6 are now **measured** at the merged tree (Arm A green on the wire, arm B's positive
half green in `test`) — see §6 for the job ids. Nothing in this page is greened by guesswork.

## §1 The contract

On **every** model request, the turn's current user message is present **verbatim as a user-role
text block** of that request. Content recalled from earlier session content may appear only inside
a recalled block (`<recalled-memory>`, `<mid-turn-recall>`).

An **older prompt** that recall carries (a pin-derived item, `RecallSource::Pin` via
`Pin::as_recalled`, `crates/jack-dynmem/src/thread.rs:184-191`, `a0e8ed48`) must be marked **past**
with the literal `"[earlier prompt — not the live request]"`
(`crates/jack-core/src/agent.rs:3687`, `06212ff1`), applied where the live ask is non-empty, the
item's source is `RecallSource::Pin`, and the item text is not the live ask
(`agent.rs:3717-3722`, `06212ff1`). The quantifier is prompts, not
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
fold budget of 16,000 (`virtualize.rs` `DEFAULT_BUDGET` at `a0e8ed48`; the constant is now derived
from the model's context window — half of it — under #385), so the fold engaged during this turn.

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
  `<recalled-memory>` + `RECALLED_MEMORY_FRAME` (#376), with no per-item past marker at this sha.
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

**Arm B.** It asserts that an older, memory-recalled *prompt* is marked past, and the landed tree
ships both things it needs: the literal (`agent.rs:3687`, `06212ff1`) and its guard
(`agent.rs:3717-3722`, `06212ff1`). A single-turn wire run carries only the live ask, so the driver
can reach one of three outcomes (`conformance/runner.py:908-922`, `06212ff1`): `exercised
(positive)`, `exercised (fail-closed)`, or `not exercised (no pin bullet)`. **`not exercised` is not
a problem** — Arm A is this fixture's gate. The driver does fail if the live ask's own recalled
bullet carries the marker (`runner.py:901-907`). The positive half is core's Rust test
`an_older_prompt_is_marked_past_and_the_live_ask_is_not` (`agent.rs:4248`, `06212ff1`), which
renders an older pin item and the live ask in one request; no wire run can produce that pair.

## §6 The in-turn fold limits (#385)

The fold's **in-turn** token limits are derived from the model's context window, not fixed:

* The verbatim tail is trimmed at **a quarter** of the window (`tail_token_cap = window / 4`), so a
  working turn's own reads and edits stay verbatim instead of being evicted and re-read.
* The fold engages at **half** of the window (`budget = window / 2`).
* An undeclared or zero window uses the shipped **assumption** `DEFAULT_CONTEXT_WINDOW` (200,000
  today). Nothing in Jack measures a model's window: the CLI sets it from `JACK_CONTEXT_WINDOW`,
  which reaches `AgentConfig::context_window`, and a deployment whose model is narrower sets it.
* The message-count ceiling (`DEFAULT_TAIL = 16`) does not scale — it is a message bound, not a
  token one.
* **Growth across turns stays bounded.** Whatever the window, a folded request is the recalled
  attachment plus a tail of at most a quarter-window, so a long session does not add up turn on
  turn; older turns still fold. The old fixed pair (tail 8,000 / budget 16,000) is exactly this
  rule at a 32,000-token window.

### §6.1 The tail is bounded by tokens, not by a message count (#434)

The tail bound is a **token** bound; the 16-message ceiling is only a floor, so it can never come
back into force as the binding limit:

* `natural_cut` walks the history from the newest item backwards and keeps items until
  `tail_token_cap` is reached. The result is `min(token_cut, len - DEFAULT_TAIL)` — the message
  floor pins *at least* 16 messages, it never truncates below the token cap.
* After the cut, `split_at_safe` keeps the final user text, the live step's opening item, and both
  halves of a tool-use/tool-result pair — a tail that starts mid-turn would teach the model a round
  it did not run.
* On a **continuation** step the tail is the one kept for the previous step, re-pinned with the live
  ask, not a fresh cut. The anchored boundary is reused while its tail stays within **three
  quarters** of the budget (`regrow_limit = budget - budget / 4`); the last quarter is headroom for
  what the request appends after the fold. A step past the budget therefore does not fold again
  until the tail has regrown, so folds stay far rarer than steps and the stable prefix keeps the
  provider's prompt cache hot.
* **The cap trim has hysteresis and the continuation re-anchors its boundary (#407/#431).** The cap
  is the trigger, not the target: a tail at or under the cap is left byte-identical, and one that
  crosses it is released down to a low-water mark (three quarters of the cap). Trimming only to the
  cap evicted exactly the round that overran it, so the head moved one round per continued request
  and the provider's byte-prefix cache missed on each (measured ~30% cached against ~97%). A trim
  the head does not follow would pull the evicted rounds back on the next slice, so the
  continuation arm re-anchors at the **post-trim head**. The anchor is a **history index**, not a
  list position (#483): when `dedup_tool_outputs` also removed rounds below the trim boundary on
  the same request, `trimmed` does not count those, so the anchor is mapped back through the
  deduped ranges (`pre_dedup_index`) — `plan.cut + trimmed` alone would land short by the deduped
  count and the next slice would still open on a dedup-doomed round. The tail
  therefore crosses the cap, is trimmed well below it, and regrows; the #333/#339 protection (the
  step in flight and the recent read window) is the only overtake of the cap that is allowed.

### §6.2 Recall never blocks a request

The recall lookup is a **cache read**: at the start of a step the engine serves whatever the recall
store already holds and asks for an update in the background. The in-turn fold uses that cache and
never waits on the node. The fold itself is local and has no timeout to travel: the request path
spends no time on the embedder.

### §6.3 In-turn progress survives the fold, and the ask reads above recalled memory (#434 cause 2)

A long turn keeps working after its oldest rounds leave the verbatim tail. Two blocks reconstruct
that work from the **live transcript** on every request, and both are appended after the fold, so
the fold cannot elide them:

* `<read-ledger>` (#339) — every file read: the path, the range, the step it was read at, and a
  deterministic summary of what that read contained.
* `<progress-ledger>` (#434) — every command, write and other tool action the turn already took,
  with every step it ran at. A repeated action is one line naming several steps, so the model can
  see that it already ran the fetch instead of running it again. File reads belong to the read
  ledger; the two never restate each other.

Every synthesized block — the memory delta, the mid-turn memo, the two ledgers, the read nudge —
is **context, not the ask**. The request assembler holds the run of them as one unit and inserts it
directly under the turn's live ask, so the ask is the newest user text the model reads. The
23:11Z J3 request ended on `<mid-turn-recall>` after a tool result and the lane answered the
previous task's question with "Nothing further to run", dropping the brief it had just been given.
On a turn's opening request the ask is re-seated as the final block (#416); on every later request
the newest transcript row (the tool result) stays last.

## §7 Evidence log

| arm | sha | job | result |
|---|---|---|---|
| RED (arm A) | `a0e8ed48` | CI job 107051 (pipeline 6871 `build`, artifact `jack-v0.2.0-ga0e8ed481-linux-x64.tar.gz`) | **measured** — 12 Read rounds against the recording stub, then `FAIL arm A: the current user message is not present verbatim as a user-role text block in the last request (3 messages, 1 text block(s))`. The fail-closed fold arm did **not** fire, so the fold did engage: the ask is missing from a request that already carries a recalled block |
| GREEN | `06212ff1` (merged; tested head `5e351e80`, tree `d8d37497` — equal to the merge tree) | `conformance` job 108993 and `test` job 108990, pipeline 6951 (`refs/merge-requests/798/head`, `5e351e80`) | **measured** — 108993 (74.416769 s, fin 22:17:52.535Z) printed `arm B: exercised (fail-closed) — the live ask bullet is present and carries no past marker` and `ok jack-337-current-ask-on-last-request`; the case's assertions are the driver's arm A plus its fail-closed preconditions, so that `ok` is arm A green on the wire (census `55 active passed, 33 pending, 0 failing`; `== conformance: OK ==`). The positive half of arm B is 108990 (75.109838 s, fin 21:53:25.329Z): `WITNESS #337 arm-B older_prompt=marked live_ask=unmarked slice=unmarked`, then `test agent::tests::an_older_prompt_is_marked_past_and_the_live_ask_is_not ... ok` |

The case is `status: active` and carries `expect.recalled_past_literal` at the landing sha
(`337-current-ask-on-last-request.meta.json:4,18`, `06212ff1`). The two rows above are the measured
pair — the defect at `a0e8ed48`, the fix green at the merged tree — and the identity
`merge^{tree} == 5e351e80^{tree}` (`d8d37497`) is what carries the tested head's green to
`06212ff1`. The merge sha's own post-merge `main` push pipeline (6952) was `running` at this read
and its rows are not quoted here. This green is the MR's own 21-row job set, not the train's union
witness: later merges (!799, !796) run their own pipelines at their own shas.
