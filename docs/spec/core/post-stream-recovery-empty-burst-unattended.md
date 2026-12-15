# Spec: an empty-completion burst is walked inside the budget, then re-fired, never left idle (#169)

**Area:** `area::core` · **Issue:** #169 · **Extends:** `docs/spec/core/post-stream-recovery-degenerate.md`
(§2 "Empty reply", §3) · **Status:** specified, **implemented except the out-of-band surface** — the
in-budget ladder (§3.1) backs off, the unattended escalation (§3.2) is built as a bounded second
ladder and the re-fire (§3.3) uses it; the out-of-band notice (§3.4) is **absent** — the observer
notice lands on the pane path only · **Register:** none (Jack's own loop, not a reference
parity gap)
**Anchor:** every `crates/**` `path:line` below was re-read at **`8cdb2d805`**, the `origin/main` tip, and re-checked there *after* the fix merged: the fix itself and the merges behind it (notably `/#94`, which added lines to the same `agent.rs` region) moved every one of them. The cites name the code, and the line, as it SHIPS, so a reader following one lands on it on `main`. The report lines are issue #169's own timeline, quoted as the observation.

> **Clean-room:** no reference source was read and no reference CLI was launched for this page. The
> basis is (a) the #169 incident record, (b) the two existing spec rulings it extends, and (c) this
> repo's own loop, read line by line. §1 and §2's fault description are observation-backed; §3
> onward is **Jack's own design** and says so at each clause.

---

## 1. What this page is, and how it relates to the two rulings it sits beside

**This page is an extension of `post-stream-recovery-degenerate.md`, not a correction of it.** It
adds nothing the degenerate ruling contradicts; it answers the question that ruling leaves open —
*what happens after the retry budget is spent, in a run nobody is watching?*

Read together, the three rulings line up as one ladder with three owners:

| Ruling | It pins | Its bound |
|---|---|---|
| `post-stream-recovery-degenerate.md` §2 | **Empty reply** is a degenerate class ("No text and no tool call") | — |
| …§3.4–§3.5 | detect → discard → retry → **visible error**, never a silent end | "exactly once" |
| #813 (implemented, `crates/jack-core/src/agent.rs:2029`, `:2036`) | the budget is **3**, not 1, and each retry **backs off** (500 ms, doubling) | 3 retries |
| **this page** | after the budget: **an unattended run escalates and re-fires**; an attended one may end | a bounded burst count |

The degenerate page's *"Retry exactly once. … not a retry budget, not a backoff loop"*
(`:68-69`) is the older ruling. Current code **already exceeds it** — `EMPTY_REPLY_RETRY_MAX = 3`
with a doubling wait — and #813's own commit message records why: an empty completion is a gateway
blip (`input_tokens=0`, nothing was sent), and a single immediate retry lands inside the same blip.
So §3.1 **restates the shipped budget as the ruling of record** and §3.2 onward is what the ruling
did not previously have. Nothing here re-opens "retry exactly once".

## 2. The observed fault

Session `b12e7abd`, 2026-12-10→11. The operator authorized an unattended run at 23:29:20 ("I need
to go to sleep"). At 23:44:53–23:45:20 the ledger recorded `completion_tokens=None` on four
consecutive turns; at **23:46:59.168 / .180 / .192 / .203** four assistant messages came back with
`content: []`, 35 ms apart. That is the original call plus the full budget of 3 retries. The turn
ended. Nothing fired again. The next entry is **04:34:20**, the operator waking up — 4h47m later —
with a standing prompt (`lastPrompt="attack both targets please"`) and freshly injected
acceptance-criteria ("Not verified yet: … Check it now") both unanswered.

Three facts about that stall matter for the spec, and each one is a separate requirement below:

- the retries were spent **inside one burst of 35 ms** — the backoff of #813 had not yet landed
  (it lands 2026-12-06; the incident predates it), and even backing off would not help, because a
  4-second budget is not a 5-minute outage;
- the ending was **not silent on the pane** — the interactive seam already emits
  `empty_reply_error` as an error notice (`crates/jack-cli/src/interactive.rs:6165`, built at
  `crates/jack-core/src/agent.rs:1949`). It was silent to **the operator**, who was asleep. A pane
  row is not a surface for an unattended run;
- **nothing in the idle loop is triggered by a turn having ended empty.** The idle `select!`
  (`crates/jack-cli/src/interactive.rs:4258-4338`) wakes on a queued prompt (`:4040`), a peer
  message (`:4050`), a background report (`:4268`), a peer arrival (`:4271`) and the 500 ms inbox
  tick (`:4295`). All five are *something outside this process wanting a turn*. A turn
  that just died leaves the session parked with none of them pending.

Consequence, and the reason this is P1: a halted overnight run is
**indistinguishable from a working one** at a glance. Both are quiet.

## 3. The required behaviour

**[observed]** §3.0 and the shape of the fault are the report. §3.1 restates shipped behaviour.
**[design]** §3.2–§3.5 are Jack's own design and have no observation behind them yet.

### 3.0 — an "unattended" run is one with no reader present, and that is not the same as `--print`

**[design]** Today the loop's one "nobody is watching" notion is `config.dispatch.headless`
(`crates/jack-core/src/agent.rs:6850`, `:6856`), which is set **only** on the `-p` path
(`crates/jack-cli/src/turn.rs:4209`); the interactive driver states outright "The interactive
session is not headless" (`crates/jack-cli/src/interactive.rs:2961`). The observed session was
interactive — an operator-authorized autonomous run in a TUI session — so it was *attended* by the
type system and *unattended* in fact, and every `headless`-gated escape missed it.

The spec therefore needs a predicate wider than `headless`, and §5 makes specifying it the
implementer's job rather than guessing here. Until it exists, this page's clauses read as
**`unattended`**, never as `headless`.

### 3.1 — recovery happens INSIDE the budget, before any end

**[observed, already implemented]** An empty reply is retried up to `EMPTY_REPLY_RETRY_MAX = 3`
times (`crates/jack-core/src/agent.rs:2029`), each with a doubling wait from
`EMPTY_REPLY_RETRY_BASE_MS = 500` (`:2004`) on the transport's own waiter, so a cancel during the
wait still ends the turn (`:7321-7325`). The empty assistant message is not pushed, the continuation
is merged into the standing user turn (`:7300-7319`), and the attempt is counted and logged where
the retry is decided (`:7274`, `:7286`).

Two clauses make this ladder load-bearing rather than incidental:

1. **The budget is walked before the turn is allowed to end.** No outcome may pre-empt it. The one
   live exception is the armed verify gate (`:7269-7270`'s `!self.config.verify.gate`), which is the
   #892 rule — the gate's own steer is a better nudge than the generic one — and it is *not* an
   exemption from recovery, because the gate re-refuses and so re-drives the loop on its own. An
   empty with **no stop reason** is the exception to that exception: it is a transport failure,
   carries zero blocks for the gate to judge, and is therefore always retried — under the armed gate
   (this page, #216) and whether or not it answers a steer (#232), because a steer whose stream
   dropped is the same fault and not a model that declined. The stop reason alone decides the route;
   the ladder bounds every case, so a genuinely silent steer still terminates.
2. **Notification is not a retry.** Notices (`obs.notice(...)`) render on the pane and count for
   nothing; only a model call is a rung.

### 3.2 — once the budget is spent, and ONLY when unattended, escalate inside the same turn

**[design]** When the last in-budget retry is also empty and the run is unattended, the turn does
not end. It takes a **bounded** escape ladder, one rung per round, in this order:

| Rung | What it changes |
|---|---|
| 1. **Back off hard** | Wait long enough to outlive a pool outage, not a blip. The in-budget 500 ms–4 s doubling is the wrong scale once 3 tries have failed — the fault being survived is minutes. The wait stays on `backoff_sleep`, so cancel semantics are unchanged. |
| 2. **Change the retry's input, not only its timing** | #834 already established that re-asking the same request returns the same reply for a degenerate fault. An empty burst is the same lesson: the rung that is identical to the ones already spent is not a rung. Reuse #834's levers (tighter fold, lifted sampling) rather than inventing a second mechanism. |
| 3. **Re-fire the autonomous continuation** (§3.3) | The task is unfinished and the harness already knows how to say so. |

The ladder is **unattended-only**. An attended session keeps the shipped in-budget behaviour
byte-for-byte: a reader is present to answer, and silently spending a minute of their turn on
speculative retries is worse than showing them the error. This is the #815 precedent applied one
fault over — `an unattended run gets a bounded escape ladder instead of ending`
(`crates/jack-core/src/agent.rs:6831-7003`) — with the difference that #815's ladder serves the
empty **cap** round and fires on `headless` only (§3.0), where this one serves the plain empty
burst.

### 3.3 — the re-fire is the point: the loop must be re-armed, not merely kept alive

**[design]** Escalating inside the turn is not sufficient. The observed failure's terminal step was
that **nothing re-fired** — the session held a standing prompt, freshly injected
acceptance-criteria, and an idle loop with no wake pending, and idled indefinitely. A run that
survives 30 seconds of retries and then parks on the same idle loop for another four hours has not
recovered; it has postponed.

So: **if the turn must end, an unattended run queues the continuation the turn itself had.** The
source is what the turn already knows — the standing prompt, and on a verify-gate turn the
unproven criteria the gate generated. The loop then starts the next turn without any external
event, which is exactly what `queued_prompts` (`crates/jack-cli/src/interactive.rs:4040`) and the
headless relay wait (`crates/jack-cli/src/turn.rs:1882`, unbounded by design for the same reason)
already exist to do.

The re-fire is a *continuation*, not a fresh task: it must be marked as harness input (the `is_meta`
convention the empty reply retry already follows, so it never becomes a user cue or pin), and it
counts against the bound in §3.5.

### 3.4 — the stall must be SURFACED, and to something an absent operator can see

**[design]** The pane is not a surface for an unattended run (§2). While the run is unattended and
still trying, the existing notices are right and sufficient. Once it has either re-fired and stalled
again or run out of bound, it must say so somewhere that reaches a person who is not at the tty:

- to the **transcript and the pane**, naming the model, the attempt count and the cause — the shape
  `LastTurnFacts::empty_reply_error` already produces (`crates/jack-core/src/agent.rs:1949`,
  emitted at `crates/jack-cli/src/interactive.rs:6165`);
- **out of band** when the deployment has one configured. `/ntfy-notify` already exists as an
  operator-reachable push (`docs/spec/tui/slash-commands.md:30`); an unattended stall is the case
  it is for. Absent a configured channel the pane/transcript row is the floor, and the run must not
  pretend it escalated.

The requirement is stated as *surface the stall*, not *pick ntfy*: what must not survive is a
halted run that looks like a working one.

### 3.5 — boundedness: a permanently-empty model still terminates

**[design]** Every rung and every re-fire is bounded, so a model that answers nothing forever ends
the run with a named stop rather than looping overnight:

- the in-turn ladder is a fixed number of rounds (§5 pins it), not a deadline-governed one;
- the number of **consecutive empty-terminal turns** an unattended run may re-fire through is
  bounded at `EMPTY_REFIRE_MAX = 2`;
- once that streak is spent the turn does **not** end: it spends a small, bounded number of
  **recovery reseeds** (`EMPTY_RECOVER_ROUNDS = 2`, §3.6) first, because the operator's rule is
  that a budget never stops the job;
- one non-empty turn resets the streak and restores the recovery allowance;
- when the streak is spent *and* the recoveries are spent, the turn ends with a named outcome, not
  `EndTurn`. The vocabulary already exists for it: `TurnOutcome::BudgetExhausted { budget, unproven }`
  (`crates/jack-core/src/stop.rs:43`) carries the allowance and what was left unproven, and the
  verified-claim family already stops this way (`.454`, `docs/…/stop.rs:38-43`). A run that is
  throwing the empty burst is emphatically not a clean finish, and every consumer that reads
  `EndTurn` as success — the #651 rows, a bench result, the operator's pane — must not be told
  otherwise.
- an **attended** run is unchanged: it ends on the in-budget exhaustion with the visible error, as
  it does today.

### 3.6 — past the bound, RESEED the context instead of ending

**[design]** Reaching `EMPTY_REFIRE_MAX` was originally the ending. It is instead one more rung,
because of the same lesson as §3.2 rung 2: re-firing an identical request into an identical
transcript is not a new attempt. The observed shape was a model strangled by its own folded
deliberation — the turn's history had grown several times over before it fell silent — so the
recovery must **change the input**, not the timing.

The reseed therefore replaces the transcript with the bare task:

- the messages are cleared to one standing user turn carrying the ORIGINAL ask, plus a notice
  naming the recovery and the rounds spent;
- only the ask survives; the deliberation that silenced the model does not;
- it is bounded by `EMPTY_RECOVER_ROUNDS`, **per turn** (session-wide, a single burst past the bound
  would burn the allowance and every later burst would end on its own first ladder again);
- it is unattended-only, like the ladder it extends — an attended session has a reader to answer.

The streak is deliberately **not** reset by a reseed. A reset would drop the next empty under the
bound and end the turn, so the recovery would be spent once and never repeat; leaving it spent is
what lets each reseed happen and `EMPTY_RECOVER_ROUNDS` be the thing that finally stops the loop.
The recovery count is what the row reports, and the streak is clamped to the bound for display so a
late burst reads "2 of 2" rather than "4 of 2".

## 4. The contract, stated so a test can assert it

- **E1 — retry order:** an unattended turn seeing an empty reply walks the in-budget ladder before
  any ladder rung fires. Assertable by counting model calls: rung 1's wait cannot precede a
  `action=retry` line.
- **E2 — unattended gate:** in the same burst, an attended session makes the same number of calls
  as today (no rung) and ends; an unattended one does not end. Assertable by turn outcome and
  `action=` lines, on one stub timeline.
- **E3 — the re-fire:** when an unattended turn does end on an exhausted burst, the next model call
  carries the continuation without any external event being delivered. Assertable by draining the
  loop's queue with no input and observing call 2.
- **E4 — surface:** an exhausted-burst ending writes the model, attempt count and cause to the
  transcript; with a channel configured, one out-of-band send is observed.
- **E5 — bound:** the streak is bounded: at `EMPTY_REFIRE_MAX` the turn stops ending and instead
  spends exactly `EMPTY_RECOVER_ROUNDS` reseeds inside that same turn, and only the burst after the
  last reseed ends the turn — as a non-`EndTurn` outcome, with no further model calls. The stop
  sentence appears on that final burst alone, so an ending and a recovery cannot be confused.
  Assertable by call count, by the position of the first "recovering" row, and by `outcome`.
- **E6 — reset:** a non-empty turn between two bursts resets the consecutive count *and* restores
  the recovery allowance, so a long run with sparse blips re-fires and recovers forever while a run
  with no answer at all still stops.

## 5. What this page does not settle

- **What "unattended" resolves to** (§3.0). Candidates: an explicit operator authorization marker,
  a dispatch/interactive setting, or an idle-composer test — the last is the weakest, since the
  composer is *always* empty in the observed case whether or not the operator is away. Specifying
  the predicate is a decision this page deliberately leaves to the implementer (§3.0 states why).
- **The numbers** named in §3.5: rung count, backoff scale, and the re-fire bound. The ruling fixes
  behaviour, not numbers, exactly as `post-stream-recovery-degenerate.md` §6 does.
- **What the re-fire says.** The continuation wording is the implementer's, but it must differ from
  the in-budget `EMPTY_REPLY_RETRY` text (§3.2), or it is one more identical ask.
- **Interaction with #815's cap ladder.** Both can fire in one round. #815 owns the empty **cap**
  round and already has its own bound (`CAP_ESCAPE_ROUNDS = 2`); this page owns the plain empty
  reply. The implementer must not let the two spend each other's budget or re-enter each other.
- **Interaction with the verify gate's own silence budget** (`crates/jack-core/src/agent.rs:2095`,
  `:7113`). It already ends a steered turn after `EMPTY_REPLY_SILENCES` empties with a notice. Whether a spent
  gate should re-fire (§3.3) or end under §3.5 is open.
