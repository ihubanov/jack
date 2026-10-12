# Spec: Free-lead orchestration — the main agent stays free while teammates work

**Area:** `area::agents` (with `area::spec`) · **Issue:** #141 · **Status:** spec (a transfer
design, not an implementation)
**Authority:** operator requirement, 2026-10-12 —

> *"jack itself must be claude-local's open-source alternative that has its main agent **free** for
> uninterrupted communication with the user and at the same time **orchestrating the team of agents
> in the background** to fulfil the user's requests."*

This is a **product** property of Jack, not dev tooling. It is currently absent from the plan:
`JACK_REWRITE_PLAN.md:142` carries one row — *"Subagents / teams | Spawned agents, teammate bus,
SendMessage | Important"* — which names the **primitives**, not the property that the lead stays
free. The primitives are specced separately (`docs/spec/agents/skills-subagents-teams.md`,
`docs/spec/peer/peering.md`); **this page is the property built on them.**

> **Clean-room note.** This page's `file:line` references come from the `claude-local-dev` session's
> read of claude-local and were handed over with issue #141 (2026-10-12). jack-spec did **not** read
> the reference implementation — no reference source read. Per plan §2 rule 7 the model is: a claim
> resting on a read of *someone else's* source must **say so** and must not be recorded as an
> observation. These references are **transfer inputs to a decision, and they date** — they are not a
> description to copy from. The inherited/fork-original boundary they imply is **the operator's call**
> (§2), not this page's.

---

## 1. The property, and what produces it

**The property.** Jack's main agent (the *lead*) remains continuously able to converse with the user
while a team of teammates advances work in the background. The lead does not go "away" to run the
subtasks and does not accumulate their transcripts; it dispatches, stays responsive, and folds in
only what a teammate chooses to report.

**What produces it — the separability finding.** "Main stays free" is produced by a **fork-original
layer sitting on top of inherited swarm execution, and the two are separable.** Keep the inherited
swarm core and omit the layer, and the lead is **no longer kept free**. So the thing to transfer is
the **layer**, not the primitives underneath.

- The **primitives** — team creation, message passing, spawning, and the in-process runner — are the
  inherited base; they are `observe-only` (plan §2 applies).
- The **free-lead behaviour** — keeping the lead responsive, keeping its context flat, reaping idle
  teammates, auto-dispatching, and the SAGE-backed bus/board/peering — is **fork-original** (§2 does
  **not** apply).

Anything that reimplements the swarm core *without* re-deriving the layer below will reproduce the
primitives and lose the property. That is the failure this page exists to prevent.

---

## 2. The clean-room boundary — **OPERATOR DECISION, not finalised here**

Which of the two sets may be transferred is the **real IP risk** and is **not this page's to
finalise** (issue #141). Presented as handed over, with the decision left open:

| | |
|---|---|
| **INHERITED base Claude Code — observe-only; plan §2 applies** | team-create / send-message / agent tools; the file mailbox; the transport abstraction; `permissionSync.ts`; the in-process spawn/runner core |
| **FORK-ORIGINAL — transfer-eligible; plan §2 does NOT apply** | idle reaping (`teammateIdlePolicy.ts`, `CLAUDE_LOCAL_TEAMMATE_IDLE_TIMEOUT_MS`); auto-dispatch (`beastSage/autoDispatch*.ts`; `CLAUDE_LOCAL_AUTO_DISPATCH` default **ON**, `_MODE`/`_THRESHOLD`=0.7/`_MAX`=3); dispatch-gate (`CLAUDE_LOCAL_DISPATCH_GATE` default **OFF**); the SAGE msg bus (`teammateBusInbox.ts`, `busMode.ts`, `BEAST_SAGE_MSG_BUS`); the SAGE task board; peering (`services/peering/*`, `CLAUDE_LOCAL_OFFICIAL_INTEROP`); the in-process permission bridge; model-follow-leader |

**Decision required (operator): confirm this line before any of it is copied.** Getting it wrong is
the defect the rest of the rewrite exists to avoid. This page describes the **behaviour** on both
sides so the transfer can be decided; it does not authorise copying either set's code.

---

## 3. Why the lead's context does not accumulate (three mechanisms)

The property depends on the lead's context staying flat. Three mechanisms produce that:

1. **No auto-return of the transcript.** The agent tool returns **ids only** — it does not push the
   teammate's transcript back to the lead (`inProcessRunner.ts:1486-1488`).
2. **The UI mirror is collapsed, then evicted.** The teammate's live output is collapsed to the last
   message and evicted when the teammate reaches a terminal state (`:1634`, `:1645-1647`) — so what
   the user sees is a summary, and the mirror does not linger.
3. **Compaction runs in an isolated context copy** (`:1225-1247`) — the teammate's compaction never
   touches the lead's file-state or UI.

Consequently the lead folds in **only the teammate's chosen summary** — the "summarise, don't redo"
rule (`autoDispatch.ts:359`) plus a short idle summary. Any design that returns the transcript or the
raw work product to the lead on completion loses the property (see invariant 9).

---

## 4. The teammate lifecycle

```
spawn ──▶ run turn(s) ──▶ idle ──▶ (reap / terminal) ──▶ self-prune
                                 │
                                 └─ one liveness ping: idleReason + summary
```

- **Identity.** `name@team` is **stable for life**; the transcript `agentId` is **minted once and
  reused** (`inProcessRunner.ts:1142,1341`). See invariant 1.
- **Idle is the normal post-completion state**, not a fault. Liveness is defined over **task status**,
  not registry membership (invariant 2).
- **The idle ping is liveness-only.** On going idle a teammate pushes **one ping** carrying an
  `idleReason` and a summary from `getLastPeerDmSummary(...)`. A teammate that did real work but never
  called the send-message tool produces a bare *"idle, available"* with **no content**, and its work
  product is **never folded in**. Returning the result is **opt-in by the teammate** — see §6.
- **Reaping.** The idle budget is read **once at wait-entry**, and the timeout is checked **last** in
  the loop (invariant 4); the teammate self-prunes on **every** exit path (invariant 3).

---

## 5. The nine load-bearing invariants, with the observable symptom of each violation

These break **silently** if reimplemented from outside. An invariant with no stated symptom cannot be
tested and will be reimplemented wrong — so each row carries the **observable symptom** of its
violation (the GATE of issue #141).

| # | Invariant | Handover ref | Failure if reimplemented from outside | **Observable symptom of the violation** |
|---|---|---|---|---|
| 1 | `name@team` stable for life; transcript `agentId` **minted once and reused** | `inProcessRunner.ts:1142,1341` | a fresh id is minted per turn | **a new `agent-<id>.jsonl` per turn** — observed at scale as **536 transcript files**, reading as ~3.5× duplicate execution |
| 2 | **Liveness ≠ registry membership** — count **task status**, not registry entries | `beastSage/liveWorkers.ts:39-52` | an idle (registered) teammate is counted as live | **dispatch silently saturates and switches off** — the pool fills with idle-but-registered teammates and no further dispatch is issued |
| 3 | **Self-prune on every exit path** (the two older cleanup routines are unreachable — gated on a shutdown path that does not happen) | `:713`, called at `:1648,1702` | rely on the older cleanup routines | **teammates accumulate across runs** — the registry keeps growing run after run; they leak forever |
| 4 | Idle budget read **once at wait-entry**; timeout checked **last** in the loop | `:775-776`, `:952-960` | check the timeout first | **a teammate that had work waiting is reaped** — its pending task is silently dropped |
| 5 | **Idle-reason honesty** — a dead turn must not report `available` | `:995-1006` | a failed/dead turn reports idle-available | **a dead teammate announces "idle, available"** — observed: four teammates died on a model 404 and all announced idle-available; misdiagnosed as a messaging bug for a day |
| 6 | **Permission bridging + bypass propagation** (plan mode still overrides) | `leaderPermissionBridge`, `permissionSync.ts`, `spawnInProcess.ts:196-212` | the leader's bypass is not propagated | **a permission prompt appears inside a `--dangerously-skip-permissions` session** (or plan mode fails to override) |
| 7 | **Model unset = follow the leader** | `teammateModel.ts:56-69` | a hardcoded cloud fallback is used | **teammates die on a model 404 against a local endpoint** — observed: four teammates killed by exactly this |
| 8 | **No shutdown handshake** — do not wait on an approve/reject protocol that never existed | `:1144-1157`, `:1538-1565` | wait for the non-existent handshake | **spawn/wait hangs indefinitely** — the teammate never completes the wait |
| 9 | **Result-folding is opt-in** — do not auto-return the transcript to the lead | (design; §3) | auto-return the work product on terminal | **the lead's context grows by a teammate's full transcript on completion** — the free-lead property is lost (see §6) |

---

## 6. **OPERATOR DECISION** — the result-return model (flag, do not pick)

The idle protocol guarantees **liveness only** (invariant 5 / §4). Whether completion becomes
**lead-visible** is a deliberate product choice Jack must make, not inherit:

- **Keep opt-in result-return** (as claude-local does). The lead stays **maximally free**, but it must
  poll or reap to learn that work finished. **Silent completion stays**: a teammate that finishes
  without a send-message gives the lead a bare "idle, available" and its result is never folded in.
  This is exactly the symptom measured on this fleet — a parent idling four times while its teammate
  completed the work silently.
- **Add explicit result-return.** The teammate must emit a **structured result** on terminal, or the
  lead reaps and reads the teammate's **own summary**. Completion becomes **lead-visible**, at some
  context cost to the lead.

**Decision required (operator):** which model Jack adopts. This page states both and picks neither.

---

## 7. Do not conflate

- **Idle reaping** (the timeout that ends an idle teammate) is **not** deferred-tool eviction:
  `DEFAULT_IDLE_TURNS` / `BEAST_SAGE_DEFER_IDLE_TURNS` (`beastSage/toolLoadState.ts:43,46`) govern
  *deferred-tool* eviction, a different mechanism. Reading one as the other mis-sizes the timeout.
- **`onIdleCallbacks`** are **waiter-unblockers**, not a timeout — they wake a waiter when a teammate
  goes idle; they do not reap.
- The **UI mirror** (§3.2) and the **lead's context** are different surfaces: evicting the mirror does
  not by itself keep the lead's context flat; the three mechanisms in §3 together do.

---

## 8. Non-coverage

- This is a **spec, not an implementation** — nothing here makes orchestration work.
- It does **not** resolve the clean-room boundary (§2) — that is the operator's.
- It does **not** pick the result-return model (§6) — that is the operator's.
- The `file:line` references are to claude-local **as read by `claude-local-dev` on 2026-10-12**;
  they **date**, and they are **inputs to a transfer decision, not a description to copy from**.
- The two observed incidents (536 transcript files; four teammates dead on a model 404) are cited as
  **symptoms**, not re-verified here.
