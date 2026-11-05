# Spec: a new brief is still the live instruction after the fold — long-lane task loss (#434)

**Area:** `area::core` · **Issue:** #434 (follow-up: #470, note 25399) · **Status:** implemented —
`a_new_brief_is_the_live_instruction_after_the_turn_first_tool_round` runs in the required CI job
(no longer `#[ignore]`d) · **Register:** none (this is Jack's own request assembly, not a reference
parity gap)
**Anchor:** every `file:line` below is declared at `e88a6d78` (the `origin/main` tip this page was
written against).

> Clean-room: no reference source was read and no reference CLI was launched for this page. The
> claims below are either (a) a measurement of this repo's own code and `--debug` output, or
> (b) the GitLab #434 incident record. Nothing is attributed to the reference.

---

## 1. The contract

Given a session whose history has crossed the fold threshold, when an **unrelated brief B** is
submitted, the turn's answer must be about **B** — no requirement name, file path, or state from
the prior task **A**.

Operationally, on **every** model request of B's turn — not only the turn's opening request — the
request's **final user-role text block is B**. That is the block a model reads as the newest
instruction. It may not be empty, and it may not be A.

This is the minimal, checkable half of #434's acceptance:

> "a real lane turn past 150k tokens … In-turn progress survives a fold, with the active brief
> always present and another task's memory ranked below it."

The existing work already pins two halves of this: the turn's **opening** request ends on the live
ask (`#416`, `reseat_live_ask_on_turn_open`, `crates/jack-core/src/agent.rs:3235`), and the fold
pins the ask above recalled memory (`#337`). The gap this page pins is the **rest of the turn**:
after the first tool round, nothing re-seats the ask, and after a fold the request ends on a tool
result.

## 2. The measured failure — J1, 2026-11-02 05:31Z, build `a65e122c`

Session `36588063-605a-4e44-b0a0-737023a05f9e`
(`~/.jack/projects/-media-data-fun-noSync-tools-jack-wt-jack-trial/…`), debug sink
`~/.jack/debug/jack-1062582.txt`.

| at | observable | meaning |
|---|---|---|
| 05:31:14 | `queue-operation enqueue` carries the **new** brief: `Supervisor: !1059 p8197 publish-voice red, cancelled: crates/jack-cli/src/interactive.rs:593 comment mentions the reference. …` | B arrives while the lane is idle |
| 05:31:15 | `jack-fold: #416 ask-reseated … blocks_above=249` then `request final_user chars=370 … preview="Supervisor: !1059 p8197 publish-voice red…"` | the **opening** request seats B last; the model reads one file for B |
| 05:31:19 | `jack-fold: read-ledger … files=1`; `jack-fold: synthetic-lifted … blocks=1 anchor=1`; `request final_user chars=0 user_blocks=127 messages=252 preview=""` | after B's one tool round, the final user-role block is the **tool result** — empty text; B sits at the head (`anchor=1`) |
| 05:31:23 | assistant: "Confirmed the pushed state … **Stopping here per instruction**; I'm not watching 8197." | the lane answers the **previous** task A, dropping B |

The same `request final_user chars=0` line recurs on the previous turn's later requests
(05:24:23, 05:24:28), so this is not specific to B: it is every request after a folded turn's first
tool round.

**Why the fold is engaged.** The session had 687 content-bearing records before B; their text is
707,624 bytes. On the repository's default estimator (`jack_context::estimate_tokens`, ~4 B/token
fallback) that is **≈177k tokens**, above the 150k threshold. The debug lines (`read-ledger`,
`synthetic-lifted`) independently show the fold ran. The token figure is an estimate from the
persisted transcript with the repo's own ruler, not a wire token count (the request body is never
persisted).

## 3. The threshold, and how it is reached

The fold is armed whenever `history_tokens(transcript) > FoldLimits::budget`
(`shape_request`, `crates/jack-core/src/agent.rs:3477`; `should_virtualize`).

* `budget = window / 2`. The shipped assumption `DEFAULT_CONTEXT_WINDOW = 200_000` makes the
  fold threshold **100k tokens** (`crates/jack-dynmem/src/virtualize.rs:30,35,96`). A model with
  a different window sets `JACK_CONTEXT_WINDOW` → `AgentConfig::context_window`.
* The verbatim tail is capped at `window / 4` = **50k tokens**
  (`virtualize.rs:60`); `tail_count` (16) is only a message **floor**.
* So "a turn past 150k tokens" is comfortably past the 100k trigger: the fold is engaged on every
  request of that turn. The issue's number is the *acceptance* target; the mechanism is the same
  at any window (`FoldLimits::for_window`).

A session reaches it the ordinary way: a long lane turn accumulates tool results until its
transcript exceeds the budget, and the fold engages. Nothing special is required to make B the
test case; B is simply the first user text after a long turn.

## 4. What "about B" is checkable on

B and A are distinguished by **sentinel tokens** — short, unique strings placed in each brief and
in each brief's expected answer.

| element | must hold |
|---|---|
| **B-specific sentinel** | appears as the request's final user-role text block, and in the answer |
| **A-specific sentinel** | never the final user-role text block, and not the answer; it may appear only inside folded/older history or a marked recalled block |

**Admissible:**

* A fold that keeps B's turn's **own** inputs (B's reads, B's tool results) in the verbatim tail is
  correct — those are B's working set.
* A recalled block carrying A's history is correct **above** B, marked as history (`#337`/`#407`).
* Re-seating B as the final user block on *every* request of the turn is the fix direction; it
  does not require keeping A's rounds.

**The defect:**

* Any request of B's turn whose **final user-role text block is empty** (a bare tool result).
* Any request whose final user-role text block is **A's brief or A's state**.
* Keeping A's brief "in front of" B as the operative instruction — whether by position (final
  block), by being unmarked in the recalled fence, or by being the only instruction-shaped text.

## 5. Determinism: why the assertion is stable

A model's reply is nondeterministic, so the gate does not assert a free-text answer against a live
model. It pins the **deterministic** thing that makes an answer possible: the assembled request.

The gate uses a scripted provider with one documented rule: it reads only the request's final
user-role text block. If that block carries B it answers B; otherwise it answers A. This is the
same seam the product's own diagnostic reads — `request final_user chars=… preview=…`
(`log_final_user_block`, `agent.rs:5388`) — and the exact line the measured failure printed as
`chars=0`. The assertion is stable because both the request and the provider are deterministic:
no model is called, no reference tool is launched, and the sentinels are unique.

The gate cannot prove what a particular model would do with a correct request; it proves the
request is correct. That is the fail-capable half, and it is the half that failed in the field.

## 6. The gate

`crates/jack-core/tests/fold_live_ask_after_tool_round_434.rs`
— `a_new_brief_is_the_live_instruction_after_the_turn_first_tool_round`.

It runs in the required CI job. The gate was `#[ignore]`d while it was the known-red witness; the
RED measurement below is kept as the record of why it exists, and the tree no longer carries the
marker.

What it does:

1. Builds a transcript over the issue's 150k threshold (asserted with the fold's own ruler), whose
   last two turns are A's completed task and B's idle brief.
2. Runs the real turn loop (`Agent::run`) with a recall stub so the fold engages, and a `Read`
   tool so the turn has one real tool round.
3. Asserts the **opening** request ends on B (the `#416` arm — it already passes).
4. Asserts the request **after the tool round** has a non-empty final user-role text block that
   carries B and not A — **RED today** (`chars=0`).
5. Asserts the provider's answer is about B — **RED today** (the oracle reads no live
   instruction and answers A).

Why it is red before the fix: `lift_synthetic_blocks` (`agent.rs:3147`) moves the run of
synthesized blocks above the live ask when the ask is present, but it does not re-seat the ask at
the end, and `reseat_live_ask_on_turn_open` (`agent.rs:3235`) runs only when the transcript's
newest row is the user's own text. After a tool round the newest row is a tool result, so the
request ends on it. On a folded turn the ledgers are present, so the lift runs and the last user
text is empty.

**Measured red (CI, never this host):** pipeline **8402** (`source=api`, sha `c1ddddeb`), job
**160548** `test`, status `failed`, 245.6038 s. The trace reads
`test a_new_brief_is_the_live_instruction_after_the_turn_first_tool_round ... FAILED`, then
`panicked at crates/jack-core/tests/fold_live_ask_after_tool_round_434.rs:303:5: RED today:
\`request final_user chars=0\` — the request's final user block is the tool result …`, and
`test result: FAILED. 0 passed; 1 failed; 0 ignored`. The committed tree restores the `#[ignore]`
marker after that witness commit.

## 7. What the gate can and cannot see

* **Can see:** the assembled wire request on every request of the turn, including whether the
  final user-role text block is B, empty, or A; whether the fold engaged and trimmed; whether
  the answer follows from that block (through the scripted provider).
* **Cannot see:** a live model's disposition. If a correct request still yields an A-flavoured
  answer from a real model, that is a separate, nondeterministic observation and not this gate.
* **Cannot see** the production token count: the request body is never persisted. The 150k figure
  is an estimate from the session transcript under the repo's own estimator (§2), and the fold's
  own debug lines are the evidence that the fold ran.
* **Does not** assert that the fold is the *only* cause. The contract is the observable (final
  user block); a fix may re-seat, restate, or otherwise keep B last.

## 8. Provenance and clean-room

This page records Jack's own request-assembly behaviour measured from Jack's own `--debug` output
and session transcript. No reference executable or source was consulted. The provenance row lives
in `docs/provenance/core.md`; the per-issue fragment is
`docs/provenance/core/434-turn-brief-survives-fold.md`.

## 9. Re-seat frequency and the already-delivered frame (#470, note 25399)

Re-seating is what makes §1 true, but it has a cost the first fix did not pay: a re-seat is a
**second sighting of one instruction**, and a model reading the assembled request counts sightings.
On J1, 2026-11-04 ~21:45Z, on a build carrying !1123, the model did not redo the work — but told
the supervisor **"you have asked three times for the outcome"** after **one** brief. The repetition
it perceived was the harness's, and it attributed it to the user.

Two claims follow, and they are the contract this page now pins.

**(a) A re-seat is never a re-delivery.** Every arm of `reseat_live_ask`
(`crates/jack-core/src/agent.rs`) that re-shows an ask the turn already received pushes the
`[harness]` frame directly **above** the verbatim ask. The ask message itself is never reworded and
is carried exactly once (`#337`/`#416`). The turn's **opening** request is the first delivery and is
never framed.

**(b) The repetition is the harness's, and the frame says so.** The frame names the harness as what
re-seated the block, states that the user did **not** repeat the instruction and that nothing is
asking again, forbids counting appearances and reporting a re-seat back as a repeated ask, and asks
for a report of what changed rather than an acknowledgement.

**Why the move cannot simply be skipped whenever the ask is "still in" the request.** The brief's
first candidate was "re-seat only when a fold actually dropped the ask". It is not implementable as
stated, and the reason is measurable in this page's own §1:

* `#434` requires the request's **final user-role text block** to carry the ask. After a fold the
  request ends on the newest `tool_result` — a user-role message with **no text** — and every
  synthesized block is appended after the shaped request, with `lift_synthetic_blocks` splicing
  that run directly *under* the fold-pinned head ask. Skip the move and the request prints
  `request final_user chars=0` again: the exact defect §2 measured.
* `#337` pins the ask at the **head** of the folded tail, above the recalled prefix. Leaving it
  there and ending the request on it would fold away everything else, and §4 requires the recalled
  block to ride **above** the final-block ask.

So the move is owed on every non-opening request. What the follow-up does remove is the
**unnecessary** move: a shaped request that already ENDS on the ask is left alone (`#434 ask-kept …
reason=carried dropped=false`), which was already main's wire behaviour but returned **silently**,
making "the fold kept the ask in place" and "nothing ran at all" identical in `--debug`. Naming it
is what makes the note's number — how often a fold actually drops the ask — readable: every
re-seat/restore arm now prints `dropped=true|false`, and in this repo's fold the answer is
`dropped=false` on essentially every round, because `fold_history`'s `pin_live_ask` re-inserts the
live ask by construction. The frequency being irreducible is why **(b)**, the wording, is where the
measured symptom is actually fixed.

**The gates.** `a_request_that_already_carries_the_ask_is_not_re_delivered` asserts both shapes —
carried (`ask-kept`, zero frames) and dropped (`ask-restored`, `dropped=true`, exactly one frame) —
and reads the `--debug` file back off disk, so the observability half cannot pass on an in-memory
view. `the_reseat_frame_never_blames_the_user_for_the_repetition` pins the frame's four claims by
phrase, so a future reword that reintroduces blame goes red.
