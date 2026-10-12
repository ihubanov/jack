# Spec: Free-lead orchestration — Jack's lead stays free while teammates work

**Area:** `area::agents` (with `area::spec`) · **Issue:** #141 · **Status:** spec (a transfer
design, not an implementation)
**Authority:** operator requirement, 2026-10-12 (restated without the vendor framing, per the
operator's correction of the same day):

> *"the main agent must stay **free** for uninterrupted communication with the user while at the same
> time **orchestrating the team of agents in the background** to fulfil the user's requests."*

This is a **product** property of Jack, not dev tooling, and it is absent from the plan:
`JACK_REWRITE_PLAN.md:142` carries one row for the *primitives*, not the property.

**This page is written as Jack's own orchestration layer on Jack's own primitives.** It references
no vendor and no external project, and cites no external source. Jack has already reimplemented the
swarm primitives clean-room (`crates/jack-core/src/team.rs`, `agents.rs`, `jack-peer`); what this
page specifies is the **layer built on them** that produces the free-lead property. Behavioural
design inputs informed *what* the layer must do; they are not a port target and appear nowhere here.

---

## 1. The property, and what produces it

**The property.** Jack's main agent (the *lead*) remains continuously able to converse with the user
while a team of teammates advances work in the background. The lead does not go "away" to run the
subtasks and does not accumulate their transcripts; it dispatches, stays responsive, and folds in the
**results** teammates report.

**What produces it.** Jack's primitives are the substrate; the property is produced by the
**orchestration layer on top of them**:

- keep the lead's turn from blocking on a teammate (**the load-bearing prerequisite — see §3, H2**);
- keep the lead's context flat — result-only folding, never transcript auto-return (§5);
- reap idle teammates, so a finished teammate does not accumulate (§6, §7);
- route rich detail to the **teammate↔teammate / teammate→lead** channel and only a short, final
  line to the **user** (§4).

Reproducing the primitives without this layer reproduces spawning and messaging and **loses the
property**.

---

## 2. Jack's primitives the layer sits on (measured)

| file | lines | what |
|---|---|---|
| `crates/jack-core/src/team.rs` | 702 | `SendMessage` tool, `Address`, `TeamMessage`, `TeamInbox` |
| `crates/jack-core/src/agents.rs` | 641 | `Agent` tool, `PermissionMode`, `Isolation`, `ToolAllowlist`, `SubagentSpec`, `SubagentRunner` |
| `crates/jack-peer/*` | 804 | client, frame, inbox, registry |

These exist and are tested. The layer below is specified **against them**, not alongside them.

---

## 3. Three holes in Jack's primitives the layer must account for

These are real gaps in Jack's *own* code today. Per the beast-sage ruling, "not observed" is **not**
a reason to leave them — each is stated with **what it costs the free-lead property**, and the
operator sequences the work.

### H1 — `team.rs:431` — **broadcast is not implemented**
`Address::Broadcast` (`"*"`) returns `"broadcast is not implemented"` (error).
**Cost to the property:** the orchestrator cannot fan one instruction or result out to *every*
teammate — it must compose and track N point-to-point sends. That is exactly the bookkeeping a free
lead should not carry, and it blocks **team-wide sync** (the teammate↔teammate channel of §4 requires
teammates to sync properly). A team that cannot be addressed as a team is a set of individuals the
lead must babysit.

### H2 — `agents.rs:330` — **subagents run foreground only**
`SubagentSpec.run_in_background` is rejected today (`"run_in_background subagents are not yet
supported"`); a teammate runs **foreground**, inside the lead's turn.
**Cost to the property:** **the whole property.** A lead that **blocks** on its teammates is not a
free lead — it cannot talk to the user while they work. Until background execution exists, every
other item on this page is secondary: this is the single load-bearing prerequisite for "the main
agent stays free". It must be sequenced **first**.

### H3 — `jack-peer/src/registry.rs:111` — **peer ordering is held (unobserved)**
`list_peers` orders by name then pid; the canonical ordering rule was never established.
**Cost to the property:** which peer is "first" / "nearest" is undefined, so any orchestration that
**selects or ranks** peers (nearest-agent routing, deterministic hand-off) sits on an arbitrary order
that can change between runs — a silent nondeterminism in *who* gets the work.

---

## 4. The two channels — opposite requirements (the product contract)

Detail and brevity are **not** in tension if they are **different channels**. Specify them separately.

| channel | requirement |
|---|---|
| **teammate ↔ teammate, teammate → lead** | **rich and complete.** They must sync properly; this is where detail belongs |
| **lead → user** | **short, final, and only when it matters.** No mid-turn narration, no teammate chatter, nothing that pulls the user off their own request |

### 4.1 teammate → lead: result-return is **required** (not opt-in)
A teammate **must emit a structured result on terminal**, so **nothing completes silently**. The lead
folds in the **result**, not the transcript. A teammate that did real work must not be able to leave
the lead with a content-free *"idle, available"*.

> **Silent completion is a DEFECT, not a behaviour to document.** §7 invariant 9 carries its test.

### 4.2 lead → user: the user-facing channel
The lead reports **when the work is done** — one or two lines, in the **user's** terms.

**What must NOT appear on the lead → user channel:**
- mid-turn narration of teammate activity ("agent 2 is now searching…");
- teammate chatter or raw teammate messages relayed verbatim;
- a teammate's transcript, tool log, or raw work product;
- intermediate step-by-step progress from the background team;
- anything that pulls the user off their own request.

**What MAY appear:** a single short, final line when work completes (or when the lead deliberately
needs the user's input) — nothing else unasked.

> **This does not mean the lead's context accumulates.** "Required result-return" constrains the
> **teammate→lead** channel only; the lead still folds results, never transcripts (§5).

---

## 5. Why the lead's context does not accumulate (three mechanisms)

The property depends on the lead's context staying flat. Three mechanisms produce that:

1. **No transcript auto-return.** The agent tool returns **ids only**; a teammate's transcript is
   never pushed back to the lead. Folding is **result-only**.
2. **The UI mirror is collapsed, then evicted.** A teammate's live output is collapsed to the last
   message and evicted on terminal — the user's view stays a summary, and the mirror does not linger.
3. **Compaction runs in an isolated context copy**, so a teammate's compaction never touches the
   lead's file-state or UI.

Plus the fold-in rule: **summarise, don't redo.** The lead folds a teammate's chosen summary/result,
not its working transcript.

---

## 6. The teammate lifecycle

```
spawn ──▶ run turn(s) ──▶ idle ──▶ (reap / terminal) ──▶ self-prune
                                 │
                                 └─ one liveness ping: idleReason + summary
                                 └─ on terminal: REQUIRED structured result (§4.1)
```

- **Identity is stable for life**; the transcript id is minted once and reused (invariant 1).
- **Idle is the normal post-completion state**, not a fault; liveness is defined over what a teammate
  is *doing*, not over registry membership (invariant 2).
- **Reaping.** The idle budget is read once at wait-entry and the timeout checked last (invariant 4);
  the teammate self-prunes on every exit path (invariant 3).
- **Terminal must carry a result** (§4.1) — completion is lead-visible by construction.

---

## 7. The nine load-bearing invariants (Jack's behaviour), with the symptom of each violation

Each breaks **silently** if reimplemented loosely. An invariant with no stated symptom cannot be
tested, so each row carries the **observable symptom** of its violation.

| # | Invariant | Failure if done loosely | **Observable symptom of the violation** |
|---|---|---|---|
| 1 | Teammate identity is **stable for life**; the transcript id is **minted once and reused** | a fresh id is minted per turn | **a new transcript file per turn** — a directory growing one file per turn (observed at scale: **536 files**, reading as ~3.5× duplicate execution) |
| 2 | **Liveness ≠ registry membership** — count what a teammate is *doing*, not who is registered | an idle (registered) teammate counts as live | **dispatch silently saturates and switches off** — the pool fills with idle-but-registered teammates and no further work is dispatched |
| 3 | **Self-prune on every exit path** | rely on a cleanup routine that never fires | **teammates accumulate across runs** — the registry grows run after run; they leak forever |
| 4 | Idle budget read **once at wait-entry**; timeout checked **last** | check the timeout first | **a teammate that had work waiting is reaped** — its pending task is silently dropped |
| 5 | **Idle-reason honesty** — a dead turn must not report `available` | a failed/dead turn reports idle-available | **a dead teammate announces "idle, available"** with no failure reason (observed: four teammates died and all announced idle-available; misdiagnosed as a messaging bug for a day) |
| 6 | **Permission bridging + bypass propagation** (plan mode still overrides) | the lead's bypass is not propagated | **a permission prompt appears inside a bypass-permissions session** (or plan mode fails to override) |
| 7 | **Model unset = follow the leader** | a hardcoded fallback model is used | **teammates die on a model error against the configured endpoint** (observed: four teammates killed by exactly this) |
| 8 | **No shutdown handshake** — do not wait on an approve/reject protocol | wait for the non-existent handshake | **spawn/wait hangs indefinitely** — the teammate never completes |
| 9 | **Result-return to the lead is required; folding is result-only** (§4.1) | the result is not folded in on terminal | **silent completion** — a teammate finishes real work and the lead never learns of it (a content-free "idle, available") |

---

## 8. Do not conflate

- **Idle reaping** (ending an idle teammate) is **not** deferred-tool eviction:
  `DEFAULT_IDLE_TURNS` / `BEAST_SAGE_DEFER_IDLE_TURNS` govern *deferred-tool* eviction, a different
  mechanism. Reading one as the other mis-sizes the timeout.
- **`onIdleCallbacks`** are **waiter-unblockers**, not a timeout — they wake a waiter when a teammate
  goes idle; they do not reap.
- The **UI mirror** (§5.2) and the **lead's context** are different surfaces: evicting the mirror does
  not by itself keep the lead's context flat; the three mechanisms together do.

---

## 9. Non-coverage

- This is a **spec, not an implementation** — nothing here makes orchestration work.
- The **three holes** (§3) are stated with their cost; **the operator sequences them** (H2 first).
- Behavioural design inputs informed the *requirements*; **no external source is cited and none is a
  port target**.
- The observed incidents (536 transcript files; four teammates dead) are cited as **symptoms**, not
  re-verified here.
- It does not choose *how* background execution is scheduled (H2) — that is the implementation's
  design, after the operator sequences it.
