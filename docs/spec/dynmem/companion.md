# Spec: One background companion (#711) — watches every agent, keeps memories hot, acts only to redirect

**Area:** `area::dynmem` (with `area::core`) · **Issue:** #711 · **Status:** DESIGN — S1 is the only
stage this page asks a lane to build now; S2–S4 are specified so the later stages cannot drift from
the operator's intent.
**Register:** design specification + tree-read. Every code claim is a `path:line` read of Jack's own
tree at the anchor below.
**Anchor:** `origin/main` = `ebc926deb` (2026-11-27). §10 lists what each citation returned.
**Supersedes:** #640's standalone reasoning agent and #699's standalone memory companion as *separate*
components. Their building blocks are reused; their separate switches and A/B arms are not.

> The operator's decision (2026-11-27, restated on #711) is that these are **one** background agent,
> not two: it runs for the whole turn beside the work, watches the main thread *and* every sub-agent
> live, keeps memories hot, and acts only to change direction or interrupt — never to produce the
> final answer. This page is the design of that one agent.
>
> Three things are kept apart throughout: what the **tree already provides** (a named seam, cited),
> what this page **decides** (`[belief]` — a design choice, not a finding), and what is
> **blocked** (named with the reason).

---

## 1. Point 1 — one companion per turn, off the critical path

**The shape.** One companion instance per turn, spawned when the turn starts and joined when it ends.
It is a **consumer of events**, never a step in them: no model request and no tool call may wait on
it for any reason. That is the whole guarantee, and S1 is where it is made testable.

**Why the tree already supports this.** The turn loop already broadcasts its progress to a sink and
does not wait for it. `TurnObserver` (`crates/jack-core/src/agent.rs:284`) is documented as "the
UI-agnostic sink for the events the loop knows **as it reaches them**", and its callbacks are
synchronous and **must not block** (`:276-282`). Crucially the tree already demonstrates *two*
consumers on one slot: `TeeObserver` (`crates/jack-cli/src/turn.rs:3985`) layers the `stream-json`
emitter over the hook observer so `-p` emits frames while it goes. The observer a `-p` run installs is
chosen at `crates/jack-cli/src/turn.rs:1057`.

**The decision.** S1 adds a **second layer on that same tee**, not a third mechanism. The companion
registers as one more `TurnObserver` downstream of the existing ones. Two consequences follow, and
both are the point:

- **It cannot delay a model call.** Its callbacks run where the loop is already synchronous, so the
  only way it could block is by blocking inside a callback. The contract forbids that, and §5's cost
  bound keeps any work it does off that path.
- **It cannot delay a tool call.** The one callback that *is* allowed to block is
  `pre_tool_decision` (`crates/jack-core/src/agent.rs:323-330`), because a `PreToolUse` gate must
  answer before the guarded tool runs. **The companion never implements it.** A companion that could
  refuse a tool call before it starts is an interceptor, not an observer, and that is not this stage.

**Per turn, not per process.** A per-process companion would carry state across turns and could not
be reasoned about per-trial in an A/B. Per turn also matches the operator's wording ("for the whole
turn") and gives the memory duty (§4) a natural lifetime: the hot set is turn-scoped, exactly as
#699 stage 2 already scoped it.

---

## 2. Point 2 — what it observes

Every input below is an event the tree **already produces**. During the turn the harness also does
one thing for the companion on its own initiative (the prefetch, §4); that is the only input not
driven by an observed event.

| input | source (verified) | why it matters |
|---|---|---|
| tool results, successes and failures | `tool_result(call_id, content, outcome, is_error)` — `agent.rs:336` | repeated failure is the primary redirect trigger (§3) |
| the tool call itself, before it runs | `tool_call(&id, &name, &input)` | lets a loop be recognised from the call, not only its result |
| long-running output | `outcome` carries Bash's `{stdout, stderr, interrupted, isImage, noOutputExpected}` (`agent.rs:331-335`) | #696's Hunch already reads this shape |
| stalls | `model_call_start` (`agent.rs:292`) exists so "no first token yet" is distinguishable from "nothing moved" | a stall is otherwise the same age as a slow start |
| sub-agent progress | `TaskProgress` (`crates/jack-core/src/tasks.rs:1471`) — one per child, driven from the child's own callbacks | a sub-agent going nowhere must be visible *while* it goes nowhere |
| sub-agent tool calls | `ChildToolObserver` — built in `crates/jack-cli/src/subagents.rs:160-190` and handed the run at `:182-186` | **the load-bearing one**: a child's tools do not reach the parent's observer |
| memory writes by any agent | the write seams: `commit_remember` (`crates/jack-cli/src/sage.rs:774`), `remember` (`:1415`), `DynmemStore` (`crates/jack-core/src/dynmem.rs:400`) | a hot set must be invalidated on a write, whoever wrote |
| the turn plan versus what is done | `progress_ledger` / `GraphEvent` (`crates/jack-graph/src/lib.rs:201`) | plan drift is a *comparison*, not an event — see §3 |

**The sub-agent fact S1 exists to prove.** A sub-agent runs its own `Agent` with its **own** observer:
`subagents.rs:160-190` builds a `ChildToolObserver` (with `TaskProgress` as its sink, `:160-163`) and
passes it at `:182-186`. The main turn's observer (`turn.rs:1057`) therefore **does not see a child's
tool calls at all** — the parent sees a completed child, not what the child did. So "watches ALL the
running agents" is not satisfied by adding a layer at the main tee alone. S1's bus must be fed from
**both** places, or the claim is false for exactly the case the operator named.

**Bindings a lane must not collapse.** *Observed* is not *acted on*: S1 records everything and acts on
nothing. And an observation is *evidence*, not a verdict — the companion never rewrites a tool result
or marks a step failed; it records what the harness already decided.

---

## 3. Point 3 — when it acts: a closed list, default silence

S1 has **no actions**. This section is specified now because the *shape* of the trigger list decides
what S1 must record — a trigger whose evidence S1 did not capture cannot be added in S3 without
re-opening the bus.

**The closed list.** Five triggers. Silence is the default; a trigger not on this list is not a
trigger, and a new one is a design change, not a tuning choice.

| # | trigger | evidence it needs (all recorded by S1) |
|---|---|---|
| T1 | repeated failure | the same failing call/kind at least twice in the turn, with the `is_error` results |
| T2 | a loop with no progress | the same call attempted again with no intervening state change |
| T3 | plan drift | the turn's stated plan compared against the calls actually made |
| T4 | a sub-agent going nowhere | a child's `TaskProgress` showing no movement while the turn continues |
| T5 | a memory that contradicts the current path | a recall result that the frozen decision input contradicts |

**The three actions, and their bound.** Each trigger resolves to exactly one of **advise** (a note in
the context, no interruption), **steer** (a directive on the model's next call), or **interrupt**.
**Interrupt is reserved for mid-turn work only** — never the final answer. That is the operator's
bound and it is absolute: a companion that can interrupt the answer to the user is a companion that
can suppress the answer.

**Why T5 is the one that must not be trivialised.** A "contradicting memory" is not detected by
comparing strings; it is detected against the frozen decision input the turn is already reasoning from.
S1 records the recall results and their scope; whether a contradiction exists is S3's call, made on
that record.

---

## 4. Point 4 — memory duty: the hot set stays fresh

**Folding #699 in.** #699 stage 1 is the prefetch — a recall computed ahead of its use, resident
behind a switch resolved once at construction (`crates/jack-core/src/agent.rs:2705-2722`, the
`memory_prefetch` / `prefetch_armed` pair, `JACK_MEMORY_PREFETCH`, default OFF). #699 stage 2 is the
turn-scoped hot set, invalidated on writes. As a separate component these were two switches with two
A/B arms; as **one companion's duty** they are one behaviour with one owner.

**The mechanism.** The companion keeps a **turn-scoped hot set**: the recall results the turn is
plausibly about to need. It is (a) **prefetched** — computed while the model is streaming or a tool
runs, never on the model's critical path; (b) **re-scored** against the turn's current goal as that
goal narrows; and (c) **invalidated on any write by any agent**, so a writer in this process cannot
leave the hot set stale. Invalidation is the only correctness property here; a stale hot set is worse
than a cold one, because it answers confidently from a superseded state.

**The freshness question this page must answer, not defer.** "Invalidated on any write" needs a way to
*learn* about writes. The tree's write seams are per-surface (`sage.rs:774`, `:1415`, `dynmem.rs:400`),
and the signal they publish **already exists** — so this page inherits it rather than choosing one.

**Correction — this page's first draft was wrong here.** It said "there is no write broadcast today"
and weighed polling a counter against inventing a bus event. That was false when it was written:
`crates/jack-dynmem/src/write_epoch.rs` *is* the broadcast — a **process-global** `AtomicU64`
(`:38`), bumped by `note_write` (`:45`) at every write seam the session makes (`sage.rs:1474`,
`:1632`, `:1650`, `:1667`) and read by `epoch` (`:51`). It landed with #699 stage 2, and its module
docs state both its reach and its gap: it covers this process's writers — the agent's own and every
sub-agent's, since a child shares the process — but **not** another lane's write in a different
process, nor the node's auto-voter committing a row a client was told was `proposed`.

So the two options the draft weighed are not open, and the second one it "picked" is what already
ships. The real question is the **gap**, answered the way `write_epoch` answers it — without a TTL,
which bounds how long a write stays invisible rather than making it visible:

- **In-process writers: the epoch.** The hot set records the epoch it was filled at and compares
  before reuse; equality means nothing was written. Immediate, off the critical path (one relaxed
  load), and already correct for sub-agents.
- **Out-of-process writers: closed on the admission side.** A held row never enters the hot set, so
  the writer this process cannot see is the one whose rows are withheld anyway. What remains is the
  auto-voter committing a `proposed` row — named and **accepted** here rather than papered over,
  because closing it needs a node-side signal the recall wire does not carry.

S1 still raises its own `MemoryWrite` event at the seam: S1's read-out is *coverage* ("the companion
saw the write"), a different question from "the hot set is fresh". The epoch is the freshness
mechanism; the event is the witness. Conflating them would let a stale hot set pass a coverage check.

**Cost bound.** The duty is bounded per turn: a fixed cap on prefetched items and on re-scores, spent
as a share of the turn's budget, exactly as #640's per-run cap was a share rather than a call count.
Over the cap the companion stops prefetching and the turn falls back to on-demand recall — which must
stay **rapid, never rarer** (the operator's ruling, §6).

---

## 5. Point 5 — learning, and the #640 blocker

**Status: BLOCKED on the #640 lesson-write path, and the block is now a finding, not a suspicion.**

The supervisor's instruction was to wait for spec's verdict. It is in (note on #640,
2026-11-27T22:07:48Z) and it is unambiguous: **the #640 agent was inert.** In a live A1 trial four tool
calls failed and **zero** `Choice` events were journalled; `consult_recovery` returned `None` every
time and swallowed store errors with `.ok()`; the per-arm lesson stores were never written. This page
verified the structural cause itself: the whole block is gated on
`if let Some(consultation) = window.consult_recovery(seq, &state)` (`crates/jack-core/src/agent.rs:5783`)
and the `Choice` journal append sits **inside** that block at `:5800-5804`. A `None` therefore writes
nothing, and nothing downstream can tell "consulted and abstained" from "never consulted".

**What this means for the companion.** Point 5 is "writes lessons at task end". That path is the same
one that was inert, so building lesson-writing on it now would ship a companion whose learning is
silently zero — the exact failure the A/B was designed to catch. Two consequences:

1. **S1 must record the evidence that makes inertness visible.** A consult that abstains and a consult
   that never happened are distinct events; S1 journals them as distinct, and a run whose agent-on arm
   shows zero consults is INERT, not neutral.
2. **A pre-launch gate is required before any learning A/B.** The companion's learning stage cannot be
   measured by A/B until a smoke trial shows at least one decision event in the companion-on arm. This
   page adopts spec's recommendation as a **gate**, not a note.

**The rule for S1.** Lesson writing is **out of S1 entirely**. S1 has no write path, so it cannot
inherit the defect. Fixing #640's `None` and its silent `.ok()` is its own unit of work on #640, and it
gates S2/S3 measurement of learning — not S1.

---

## 6. Point 6 — cost and models

**One model route, one embedder, no new models.** The companion reuses the main LLM route, exactly as
Hunch does, and the existing embeddings endpoint and model for memory. The operator's ruling is that
cost is not the constraint here, but **latency is**: the companion's work must never intersect the
critical path, and §4's budget share is the enforcement.

**The two prohibitions that follow.**
- **No new model, no new endpoint.** A second provider would be a second failure surface and a second
  cost to reason about; it is also unnecessary, because every decision the companion makes is a small
  one on already-assembled evidence.
- **Recall stays rapid, never rarer.** The companion may prefetch and re-score; it may not *reduce* how
  often the turn recalls. A companion that makes memory less available has inverted its purpose.

---

## 7. Point 7 — measurement

**Every stage is behind a switch, default OFF, and A/B'd the way this project already A/Bs.** Each
stage gets its own switch so a stage's effect is attributable; the switches are listed in §8 with S1's.

**Read-outs, in order.**
1. **Passes first.** A difference in passes beyond noise between arms falsifies the stage's claim
   before any timing read is worth looking at.
2. **Time on always-passed tasks**, raw and with the top three excluded (one slow outlier must not
   carry a latency claim).
3. **Action counts per trial, by type** (advise / steer / interrupt / prefetch / invalidation). This is
   the read-out that makes inertness impossible to report as "no effect": an inert companion shows
   **zero**, and zero is a finding.

**The S1 read-out is different, and it is the only one S1 owes.** S1 acts on nothing, so it cannot move
passes or time; an A/B on S1 would be measuring noise. **S1's claim is coverage**, and it is measured
by logs: for a turn that spawns a sub-agent whose tool call fails and that writes a memory, the
companion's observation log must contain *that* failure and *that* write, with the identity of the
agent that produced each. S1 is done when that is a test, not when it is a demonstration (§9).

---

## 8. The stages

| stage | what it adds | switch | done when |
|---|---|---|---|
| **S1** | the observation bus plus the companion skeleton — **logs only, no actions** | `JACK_COMPANION` (default OFF) | a test proves it observes a sub-agent's tool failure and a memory write |
| **S2** | memory duty: the turn-scoped hot set, prefetch + re-score, invalidated on writes | `JACK_COMPANION_MEMORY` | the hot set is proven fresh after a write and never on the critical path |
| **S3** | advise / steer for triggers T1–T3 and T5 | `JACK_COMPANION_STEER` | A/B shows a pass difference beyond noise, or the stage is withdrawn |
| **S4** | interrupt for mid-turn work only (T4 among the triggers) | `JACK_COMPANION_INTERRUPT` | A/B on passes and time, with the answer-never-interrupted bound proven |

**S1 is the only stage with no dependence on #640 or #699.** That is deliberate: it can be built,
merged and judged while the lesson-write defect is still being fixed, and it is the stage that proves
the pairing claim ("sees every agent") is true before any stage is built on it.

---

## 9. S1 in enough detail to build

**The switch.** `JACK_COMPANION`, resolved **once** at construction — the pattern the tree already uses
for the prefetch switch (`crates/jack-core/src/agent.rs:2705-2722`), so a mid-session change cannot
produce a run that is half-observed. Default OFF.

**The bus.** A `CompanionBus` that owns a bounded channel of `CompanionEvent` and one consumer task.
Events are the observed facts, tagged with the **agent identity** that produced them (the turn, or a
child's handle id). Bounded and **lossy on overflow**: the companion may drop an event under load, and
it must say so (§7's counts include drops). It must never apply backpressure — a full channel that
blocked the loop would be the very coupling §1 forbids.

**The tap.** A `CompanionTap` implementing `TurnObserver` that forwards each callback into the bus as
an event and returns immediately. Installed in **two** places:

- the main turn, layered on the existing tee at `crates/jack-cli/src/turn.rs:1057` so it sits
  downstream of the hook observer and the `stream-json` emitter;
- the child path, at the `ChildToolObserver`/sink construction in
  `crates/jack-cli/src/subagents.rs:160-190`, so a sub-agent's tool calls and failures reach the same
  bus. **This second site is what makes the S1 test meaningful**; a tap only at the main tee would pass
  a weaker test and fail the operator's requirement.

**The write tap.** One event raised at each write seam (`crates/jack-cli/src/sage.rs:774`, `:1415`,
`crates/jack-core/src/dynmem.rs:400`). S1 only *records* it; S2 is where it invalidates.

**The skeleton.** A consumer that owns the event log and a per-turn view (agents seen, calls seen,
failures seen, writes seen). It makes **no model call** in S1. Its output is log lines, one per
observed event, in a form a test can assert on.

**The test — the acceptance criterion of S1.** A `CARGO_BIN_EXE_jack` test (the pattern #708's
`crates/jack-cli/tests/vitals_watch_708.rs` established) that runs the real binary over a loopback
model gateway, where the scripted model spawns a sub-agent whose tool call fails and then performs a
memory write. Assertions, each of which can fail:

1. the companion's log contains the **sub-agent's** failed call, attributable to that child;
2. the log contains the **memory write**, attributable to the agent that wrote;
3. with `JACK_COMPANION` **off**, neither appears — so the test proves the switch, not just the code
   path;
4. the turn's own output is **unchanged** with the switch on, so S1 is provably off the critical path.

**Self-map.** S1 adds `JACK_*` literals, so `ops/self-map-regen.sh --check` will drift. Regenerate it
in the same MR with the `--workspace --all-features` binary (see #708's precedent), never by hand.

---

## 10. The tree-read (every citation above, against the anchor)

`git show origin/main:<path> | sed -n '<line>p'`, anchor `ebc926deb`:

| citation | what it returned |
|---|---|
| `crates/jack-core/src/agent.rs:284` | `pub trait TurnObserver: Send + Sync {` |
| `crates/jack-core/src/agent.rs:292` | `fn model_call_start(&self) {}` (the stall clock's seam) |
| `crates/jack-core/src/agent.rs:331-335` | the `tool_result` contract, incl. Bash's structured `outcome` |
| `crates/jack-core/src/agent.rs:336` | `fn tool_result(&self, call_id: &str, content: &Value, outcome: Option<&Value>, is_error: bool);` |
| `crates/jack-core/src/agent.rs:323-330` | `pre_tool_decision` — the one blocking callback, "allowed to block" |
| `crates/jack-core/src/agent.rs:2705-2722` | the prefetch switch resolved once at construction (`memory_prefetch`, `prefetch_armed`) |
| `crates/jack-core/src/agent.rs:5783` | `if let Some(consultation) = window.consult_recovery(seq, &state) {` — the inert gate |
| `crates/jack-core/src/agent.rs:5800-5804` | the `Choice` journal append **inside** that block |
| `crates/jack-core/src/tasks.rs:1471` | `pub struct TaskProgress {` |
| `crates/jack-core/src/dynmem.rs:400` | `pub struct DynmemStore {` |
| `crates/jack-core/src/team.rs:810` | `pub struct TeammateBus {` (the existing bus precedent) |
| `crates/jack-graph/src/lib.rs:201` | `pub enum GraphEvent {` |
| `crates/jack-cli/src/turn.rs:1057` | `let observer: &dyn jack_core::TurnObserver = match tee_observer.as_ref() {` |
| `crates/jack-cli/src/turn.rs:3985` | `struct TeeObserver<'a> {` — one slot, two consumers |
| `crates/jack-cli/src/subagents.rs:160` | `let sink: Option<Arc<dyn jack_core::TurnObserver>> = progress` |
| `crates/jack-cli/src/subagents.rs:182-186` | the child run threaded with its own observer |
| `crates/jack-cli/src/sage.rs:774` | `fn commit_remember(&self, request: &RememberRequest) -> Result<(), SageError> {` |
| `crates/jack-cli/src/sage.rs:1415` | `pub(crate) fn remember(&self, input: &Value) -> Outcome {` |
| `crates/jack-core/src/reasoning.rs:102` | `pub const ENV_REASONING_AGENT: &str = "JACK_REASONING_AGENT";` |

**Not verified here, and left to the lane:** the exact `Value` shape a sub-agent failure carries at the
`ChildToolObserver` boundary, and whether `TaskProgress` already exposes enough to distinguish "no
movement" from "slow start" (T4's evidence). Both are cheap to settle while writing S1's test, and
both are named here so the lane settles them rather than assuming them.
