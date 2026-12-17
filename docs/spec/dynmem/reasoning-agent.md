# Spec: The built-in reasoning agent (#640) — memory-supplied PREFER/AVOID directives at a choice

**Area:** `area::dynmem` (with `area::core`, `area::sage`) · **Issue:** #640 · **Status:** SPEC — no
part of this is implemented. Every code claim is a **tree-read of Jack's own tree** at the anchor below;
every behavioural claim is from the research record pasted on #640 (notes 33588, 33586, 33592, 33593,
33594, 33595, 33599, 33603). Nothing here has been measured in Jack.
**Register:** design specification + tree-read. **No reference prototype was read, run, cloned or
searched for** (clean-room, §13); the record's prompts and behaviour are cited from note 33588, which
was pasted onto the issue deliberately as the intended source.
**Anchor:** `origin/main` = `eaf8825f4` (2026-11-20). Every `path:line` in this page was verified with
`git show origin/main:<path> | sed -n '<line>p'` against that blob; §14 lists what each one returned.
**Parent:** #609 (graph single switch / dynamic worker sizing). **Blocked on:** nothing. An earlier
draft said v1 was blocked on the subtask-kind list; M2 shows it is not, because v1's kinds are the
already-closed, code-owned members of each alternative set (§3.2). The PARTS six-kind list is still
filed separately for jack-core, and it is needed only by the **unarmed** PARTS domain (§11.1).

> This page specifies a **component of the harness**, not a memory feature and not a planner tweak. It
> sits between "the actuator must choose" and the actuator's next call, and it does the reasoning the
> main model would otherwise do in its hidden thinking, so that model can run with thinking off.
>
> Three things are kept apart throughout: what the **research measured** (and on what), what Jack's
> **tree actually contains** today, and what is **unproven**. Anything the record does not cover is
> labelled `[belief]` and is a decision this page makes, not a finding it reports.

---

## 1. What this is, and what it is not

**It is** a reasoning agent built into Jack: a harness component that the **harness** invokes at a
choice point. It is made of recall from the store (the agent's own lived experience), a handful of
short thinking-off sub-calls (one directive per recalled lesson), and code (kind check, precedence,
removal, trial, adoption). It has no hidden chain of thought: its "thinking" **is** that loop, which is
why it is inspectable and why it can run on small fast calls.

**It is not:**
- a plugin, a tool the model may choose to call, or a sub-agent the model spawns — the model never has
  to decide to reason;
- a feature that recalls facts into the prompt — it emits a *narrowed option list* and a few *standing
  one-line directives* and nothing else reaches the worker;
- a generate-and-judge loop — that variant was tested and lost (§1). Do not reintroduce it.

**Its two jobs** are one component:

| job | when | thinking | output |
|---|---|---|---|
| **Directive** | at a choice, before the actuator's next call | **off** | a narrowed option list + ≤4 standing one-line directives |
| **Reflection / rewrite** | after a task ends FAILED | **on** (the one place) | a candidate lesson generation, tried then adopted or rejected |

---

## 2. Place in the loop: inputs and outputs

### 2.1 Where it is called

```
loop turn ──► code computes the choice point for a DOMAIN (§2.4)
              │
              ├─ no choice in that domain (see §2.3) ──────► nothing happens (zero calls)
              │
              ▼
          REASONING AGENT  ── options in, pick out ──►  the short decision call (§9.2)
              │                                            or code, when code can decide (§7.4)
              └─ trace: one journal event per choice (§10)
```

**Today nothing is armed**, and the planner split is **not** the armed point — an earlier draft of this
page said it was, and that was wrong (M8). The armed v1 domains are the **code-created alternative
sets** (§11.1): recovery ladder, stagnation, done-or-continue, agent type. The planner split keeps
today's behaviour and is only the surface the (unarmed) PARTS domain would attach to; it is
`apply_planner_split` (`crates/jack-core/src/agent.rs:5278`), which pushes the planner's prose steer
onto the meta-`User` channel at `:5301-5305`, and arming it stays behind `JACK_REASONING_AGENT_PARTS`
(§13.1).

### 2.2 The interface

**Input — the task state and the options.** This is the one shape the component may see, and it is
exactly what the maze reproduction's `options` reply supplies (note 33595: "The `options` reply IS the
task-state + options interface the spec must define"):

```
Choice {
  domain:    DomainSpec                            // §2.4 — kinds, wording, bounds for THIS choice
  goal:      { id, summary }                       // the acceptance criteria, code-rendered
  known:     state facts code has proved          // observations/artifacts, not prose
  options:   [ Option { label, kind, description, match_text, relation, group } ]  // ≤ 6, labels A–F
  completing: Option?                             // code-PROVED completion only (§7.4.1)
}
```

**Output:**

```
Verdict {
  removed:    [label],           // only among ALTERNATIVE siblings, only while another remains
  directives: [ { label, verb: Prefer|Avoid, reason, lesson_id } ],   // ≤ 4, one line each
  pick:       label | None,      // who picked is stated by `source` (§9.2)
  source:     Code(Completed|LastRemaining) | DecisionCall | DomainDefault,
  abstained:  bool, reason,
}
```

**Who picks is explicit, because it was ambiguous (M8).** Tested behaviour is that the **short
thinking-off decision call** makes the pick (§9.2), seeing the known state, the remaining options and
the standing directives. `source` records which actor actually produced the pick, so the trace can tell
"the agent decided" from "code did" without inference. `source: Code(..)` is used only on the two paths
where code decides by rule (§7.4.1 completing option, §7.4.4 one option left); `DomainDefault` is the
domain's declared fallback (§2.4) for a domain that arms no decision call at all.

`abstained: true` means the choice is handed to today's path unchanged: nothing removed, nothing
emitted (§8.3).

### 2.3 "Choice", "open option", and what the agent is not consulted on

Defined once, here, for every use in this repo (note 33599):

- **Open option** — an open subtask with no unmet dependency that can be started now.
- **Choice** — two or more open options **that are ALTERNATIVE siblings of the same group** (§3.4):
  selecting one of them forecloses the others. A set of PARTS is **not** a choice, however many
  rows it has, because every part must be done regardless of order.
- **"A queue is not a choice."** This rule **stands unchanged**, and this page does **not** replace
  it. It is in code at `crates/jack-core/src/planner.rs:29` and cites **#611 note 33216**, which
  measured the failure it fixed: **13–45 planner inferences per task** spent ordering work that was
  one row in progress plus a queue. The frontier predicate that implements it is `>1 ready`
  **or** `stalled > 0` (`planner.rs:562-563`, `branches()`), pinned by
  `crates/jack-cli/tests/planner_split_611.rs:410`
  (`a_multi_step_linear_task_spends_no_planner_turn`), which asserts **zero** planner inferences on
  a four-row serial task.
- **Consulted only where the relation is ALTERNATIVE — not at a PART frontier unless the PARTS switch
  is on.** The agent is invoked at a choice as defined above — alternatives in one group. This
  deliberately **narrows** an earlier draft of this section, which said "consulted at every choice
  (two or more open options)" and would have re-opened the measured 13–45-inference regression above
  for work that has no alternatives to rank. v1 arms the code-created ALTERNATIVE sets only (§11.1).
  PARTS ranking **is** specified (§3.4: PREFER = *first*, AVOID = *later*, nothing removed), so the
  agent **is** consulted at a PART frontier when `JACK_REASONING_AGENT_PARTS` is switched **on** — but
  that switch is **off by default**, because PARTS ranking is unmeasured and would otherwise confound
  the A/B. "Not consulted" therefore means **not in v1's armed configuration**, not "unsupported".

So the two predicates stay different, and the difference is now principled rather than asserted:
the **planner** fires on a branch **or** a stall, because a stalled subtask needs re-planning; the
**reasoning agent** fires only where alternatives compete, because that is the only shape the
evidence covers.

The pre-filter (§7.2) is what makes even that affordable: with no lesson whose declared kind is on
the table, the agent makes **zero calls** and is a no-op.

### 2.4 The choice DOMAIN — the parameterisation that makes this one mechanism (M1)

An earlier draft of this page had **one global list of six kinds, one set of prompt words, one match
text and one set of bounds**. That was wrong, and the review was right to block on it (M1): it would
have forced the maze reproduction to special-case its own four kinds, and it would have made v1's own
choice points unlearnable (M2). The correction is structural, and it is the whole shape of the page:

> **A choice domain is the closed set of parameters that describe one kind of choice.** Every choice
> belongs to exactly one domain, and the agent is the same code for all of them. The maze is a domain.
> Each of Jack's code-created alternative sets is a domain.

```
DomainSpec {
  id:              "maze" | "recovery" | "stagnation" | "done-or-continue" | "agent-type" | "parts"
  kinds:           [Kind]                    // CLOSED list for this domain, code-owned
  prompts:         { directive, decision, rewrite }   // three COMPLETE prompt strings per domain (§9)
  match_text:      <how an option's match string is derived>   // supplied by the producer (§7.5)
  outcome_rank:    [Outcome]                 // best → worst, for trial/adoption (§9.5)
  bounds:          { choices: ChoiceBound, tokens: TokenBound, latency: LatencyBound }  // §8
  completing_kind: Kind?                     // code-provable completion, else None (§7.4.1, S1)
  decides:         DecisionCall | DomainDefault        // who picks (§9.2, M8)
  when_no_directive: DecisionCall | TodaysPath         // §8.1, N1
  adoptions_per_phase: N | Unlimited         // adopted generations per scope per phase (§6.3, S3)
  end_of_phase_revert: bool                  // revert to best at a phase boundary (§6.3, S3)
}
```

**Why this is not cosmetic.** Each parameter is a place where the tested behaviour and a Jack
alternative genuinely differ, and hard-coding either one silently changes the other:

| parameter | the maze's value | v1's value (a Jack alternative set) | consequence of hard-coding one |
|---|---|---|---|
| `kinds` | `unexplored / one-way / beacon / goal` | **the members**: `retry / narrow / change-approach / stop`, … (§3.2) | the maze cannot run without special-casing; v1's members collapse into one kind and no lesson can tell them apart (M2) |
| `prompts` | maze wording, verbatim | Jack wording, same structure | the reproduction stops being faithful to the frozen run |
| `match_text` | `"an option leads " + <what is sensed>` | the code-known **situation** (§7.5) | lessons can only be unconditional (M3) |
| `outcome_rank` | completed > out of budget > stuck | completed > stopped-unproven > stalled-out > stuck > out of budget (the `done-or-continue` order) | adoption compares on the wrong axis |
| `bounds` | **unlimited** choices, no latency budget | capped (§8) | capping the maze makes the reproduction exceed the reference's own choice count (M5) |
| `completing_kind` | `goal` (the exit tile) | **None** for done-or-continue (S1) | "declare done" becomes exempt from AVOID and blocks the most valuable lesson |
| `decides` | the short decision call | the short decision call | handing directives to a free-form call is the "paste into the prompt" variant that lost (M8) |
| `when_no_directive` | **the short decision call, with `(none)` as the instructions** | **today's path** | the maze loses its control arm and its before-training check becomes meaningless; Jack's on-arm would replace a code decision for a reason that is not the lessons (N1) |
| `adoptions_per_phase` | **`Unlimited`** | `ADOPTIONS_PER_PHASE = 3` (§6.3) | capping the maze would stop the reproduction before the reference's own rewrite count (S3) |
| `end_of_phase_revert` | **`false`** — no end-of-phase revert | `true` — one revert at a phase boundary (§6.3) | a revert the frozen run never performed changes which generation is live when the maze is scored (S3) |

**And the thing that makes it one mechanism rather than a table:** `kinds`, `prompts`, `match_text`,
`outcome_rank`, `bounds`, `completing_kind`, `decides`, `when_no_directive`, `adoptions_per_phase` and
`end_of_phase_revert` are **all domain parameters**, and every one of them is supplied by the *producer*
of the choice — the maze environment, or the code that raises the alternative set. The agent validates,
matches, removes, decides and traces against whatever the domain declares. Nothing in the agent's logic
is maze-specific or Jack-specific.

**Consequence for lesson scope, which M2 also caught:** lessons are scoped per
`(project, role, **domain**)`, not per `(project, role)`. Sharing one set of 8 lessons across a
recovery ladder and a done-or-continue choice would be sharing lessons across two unrelated kinds of
decision — the kinds would not even be from the same closed list. Scope becomes
`(project, role, domain)` in §6.1, and the storage path carries it (§6.2).

---

## 3. Point 1 — the closed list of kinds, and how code assigns one

### 3.1 Why kinds are needed at all — and what v1 is actually blocked on (M1, M2)

The maze's four kinds (`unexplored | one-way | beacon | goal`) were supplied by the environment. Jack's
free-form subtasks have **no declared kind today** — the tree-read confirms it. A subtask node carries
`priority`, `content` and `active_form` (`crates/jack-tools/src/todo.rs:123-125`) inside a free-form
`fields` map, and that is all. Note 33588's own table row C says this is *missing: subtasks have no
declared kind*.

Kinds are needed because **every safety rule in §7.3 resolves a directive against a closed list** — a
directive naming an option of the wrong kind is dropped, and that drop is what stopped v4's goal-lesson
from removing a safe exit. So a choice point cannot be armed unless code can name each option's kind
against a list the agent also knows.

**An earlier draft concluded from this that the mechanism must not ship until a six-kind list of
free-form subtask kinds existed, and filed it as a blocker. That was wrong (M2).** The code-created
alternative sets — the surfaces v1 actually arms (§11.1) — **already have closed, code-owned option
sets**: the recovery ladder's four rungs, the stagnation pair, done-or-continue's three, one per agent
type. Those members **are** each domain's kind list (§3.2), so **v1 is not blocked on anything**. The
six-kind free-form list is still filed as its own small issue for jack-core, and it is needed only by
the **PARTS** domain, which this page specifies but does not arm (§11.1).

### 3.2 The kinds are per domain — and v1's kinds are the alternative set's MEMBERS (M1, M2)

There is **no global kind list**. Each domain (§2.4) declares its own closed list, and the agent only
ever reasons about the kinds of the domain it is invoked in. Two lists matter for v1:

**The maze domain** — four kinds, supplied by the environment and used **verbatim**, because the
reproduction must run the tested wording, not a renamed one:

| kind | what selecting it commits you to |
|---|---|
| `unexplored` | obtaining information you do not have: moving where you have not been |
| `one-way` | a move that cannot be undone; may be the only way out, may be the trap |
| `beacon` | useful, not the goal: a partial signal toward the goal |
| `goal` | the productive exit — satisfies the objective outright |

> **This table is DOCUMENTATION ONLY and is never rendered into any prompt.** The glosses in it ("may be
> the trap", "a partial signal toward the goal") are things the agent **was never told** in the frozen
> run, and they are exactly the domain hint §9.4 forbids (A.12). What reaches a prompt is the kind
> **name** only. Any implementation that interpolates this column into a prompt has broken the
> reproduction and the A.12 test.

**The v1 Jack domains** — the kinds are the **members of the alternative set**, and this is what
unblocks v1 (M2). An earlier draft gave every member of a set the set's single declared kind; that
made `retry`, `narrow` and `change-approach` indistinguishable, so no lesson could ever prefer one over
another and every kind rule was void. The sets are already closed and code-owned, so the members
**are** the closed list:

| domain | closed kinds (= the members) |
|---|---|
| `recovery` | `retry`, `narrow`, `change-approach`, `stop` |
| `stagnation` | `continue`, `change-approach` |
| `done-or-continue` | `declare-done`, `continue`, `investigate-more` |
| `agent-type` | one kind per agent type in `crates/jack-core/src/agents.rs` |

**So v1 is NOT blocked on the six-kind list.** The six-kind list below is needed **only for the PARTS
domain**, which is specified but unarmed (§11.1). This is a correction to the earlier draft, which
claimed the whole mechanism was blocked on it (§3.1).

**The PARTS domain** — six kinds, the ones a free-form subtask can be classified into, code-assigned
from the subtask's own shape (§3.3):

| kind | what selecting it commits you to |
|---|---|
| `investigate` | obtaining information you do not have: read, search, probe, run-and-observe |
| `deliver` | producing an artifact: a create/modify at a path, a commit, a written answer |
| `verify` | establishing that a criterion holds: a test, a script, an endpoint, a build |
| `repair` | changing something that already exists and has failed |
| `configure` | changing the environment or tooling without changing the deliverable |
| `escalate` | leaving the harness: ask the user, stop, hand off to another agent type |

`repair` is the trap analogue on purpose: it is the kind whose selection most often has an
irreversible consequence (a fix that breaks the build, a revert that loses work), which is exactly what
the AVOID rule exists for (§5). **The PARTS domain makes no claim beyond this list being closed and
code-assigned**; it is unarmed, and its kinds never reach the maze or the alternative sets.

### 3.3 How code assigns a kind — deterministic, never from a model

**For the code-created alternative sets, assignment is trivial and exact:** the code that raises the
set knows which member each option is, so it writes the member as the kind. No rules, no heuristics, no
possibility of `null`. This is the whole reason v1 is not blocked (§3.2).

**For the PARTS domain only**, assignment runs once at creation, in code, first match wins:

| # | condition, read from the subtask's own shape | kind | `kind_source` |
|---|---|---|---|
| 2 | has an acceptance/criterion reference, or names a command, script, test or endpoint | `verify` | `code-rule:verify` |
| 3 | names an existing failing thing ("fix", "repair", "revert", "make X pass" where X exists) | `repair` | `code-rule:repair` |
| 4 | names a write target — a path to create/modify, a commit, "write", "add", "implement" | `deliver` | `code-rule:deliver` |
| 5 | names an environment/tooling change — install, set a limit, enable a flag, config | `configure` | `code-rule:configure` |
| 6 | read-only discovery — find, read, search, "check whether", probe | `investigate` | `code-rule:investigate` |
| 7 | a human or a hand-off — ask, stop, delegate, spawn | `escalate` | `code-rule:escalate` |
| 8 | none of the above | **no kind** (`null`) | `unassigned` |

Rules 2–7 are ordered, so `"fix the failing acceptance script"` is `verify` (rule 2) not `repair`
(rule 3): the thing being established outranks the verb. The order is part of the spec because the
order is the decision, and an implementer who reorders it silently changes what the check means.

**When code cannot assign one, `kind = null`, and the agent abstains for that option.** An option with
no kind can never match a lesson (a lesson matches **by kind**, §7.2), so it is never removed, never
ranked, and never receives a directive. That is the safe failure: unknown kind means invisible to the
agent, which means exactly today's behaviour for that option.

**Never from a model.** Note 33599 proposed "otherwise one constrained classification at creation,
recorded with its source, and its error rate measured". **v1 refuses that**, deliberately:

- The whole value of the kind check is **independence** — the model that writes the directive must not
  be the model that assigned the kind, or the check is self-certification and validates nothing
  (note 33599 states this rule itself).
- An unmeasured classifier would put a second, unquantified error source on the single field the
  safety rule depends on. The record's measured failure was exactly a confident model belief removing
  a safe option (v4: "a goal memory produced AVOID A: beacon tile is not the goal").
- `code-rule:*` assignment is testable against a fixed corpus with no model in the loop; a classifier
  is not. Shipping the measurable half first is the whole discipline of this issue.

The classifier is recorded as a **rejected option with a path**: it may be proposed later, and it must
then arrive with a measured error rate on a held-out corpus before the kind check may consume its
output.

### 3.4 `relation`: PART vs ALTERNATIVE — the unified model

The operator's ask is ONE graph for task work and reasoning (note 33599). The two graphs differ in one
thing that matters: the maze frontier is a set of **ALTERNATIVES** (take some; a wrong one can be
fatal), while Jack's frontier is mostly **PARTS** (all must be done). So the unified model must say
which each sibling is, and what a directive may do to it:

- **On every subtask:** `kind` (§3.2), a **code-rendered description** in fixed wording (§7.5), and
  `relation ∈ {part, alternative}` plus, for alternatives, a `group` id. **Default `part`**, which is
  today's meaning, so an un-annotated graph is unchanged.
- **State `superseded`** — closed without execution because a sibling alternative succeeded, or the
  goal was proved. A new `NodeState` variant; today's five are `open, running, blocked, exhausted,
  done` (`crates/jack-graph/src/lib.rs:143`). The frontier must exclude it exactly as it excludes
  `done`.
- **Completion rule:** a goal's parts all `done` → goal done. An alternative group: any one `done` →
  siblings `superseded`.
- **What a directive may do depends on the relation** — this is the reconciliation, §5:
  - among **ALTERNATIVES**: PREFER ranks; a checked AVOID **removes the option for this decision**
    while another remains.
  - among **PARTS**: PREFER means *first*, AVOID means *later*. **Nothing is removed**, because a part
    must be done anyway. For mandatory work this **restores the original first-hand-only rule** without
    weakening alternatives.
- **An AVOID is per decision.** The subtask stays open in the graph and is offered again at the next
  choice. **Lessons never write to the graph** — facts and beliefs are separate stores, and nothing is
  deleted from the graph on a lesson's say-so.
- **Code-created alternative sets become ordinary ALTERNATIVE subtasks** with code-assigned kinds at
  the moment they arise: the recovery ladder (retry / narrow / change approach / stop), stagnation
  (continue / change), done-or-continue, agent type. These are the closest thing Jack has to the maze —
  enumerated by code, closed kinds, real consequences — and with them in the graph, "other choice
  points later" is the same mechanism rather than four integrations (§11).

**Compatibility note (this is what keeps §12 true).** Adding the `NodeState` variant and the `fields`
entries is additive: an old journal never contains them, so replaying an old journal is unchanged.
`TodoWrite`'s retirement keeps writing `Done` (`crates/jack-tools/src/todo.rs:151-174`, whose comment
explains the graph has no removed state) — **it must not be changed to write `superseded`**, because
that would alter the journal on the flag-off path and break byte-identity. `superseded` is written only
by code-created alternative sets, which exist only when the flag is on.

---

## 4. Point 2 — the removal rule Jack takes

**Decision: (a) a validated AVOID removes an option while another remains — but only among
ALTERNATIVE siblings.** Among PARTS nothing is removed; there the original invariant survives intact
(PREFER = first, AVOID = later).

The alternatives are the ones the record states (§7, note 33586 §2):

- **(a) the tested rule** — a validated AVOID removes an option while another remains.
- **(b) the stricter original** — only a first-hand observed bad outcome may remove an option;
  generalised rules may only rank.

**Why (a), stated against (b):**

1. **(a) is the rule that was scored.** It produced the result — 339/360 vs 255/360, and at size 13,
   110/120 vs 58/120 (§4.7). (a) was introduced *because* (b)'s weaker form failed: with PREFER and
   AVOID side by side the model picked the avoided option and got stuck (v2). The measurable gain is
   specifically in avoiding irreversible mistakes: at size 13 the control ended stuck on a trap 57/120,
   memory 4/120, and routes on mazes **both** solved were *not* shorter. Ranking alone cannot express
   "this option is fatal" where the consequence is irreversible — a ranked list still lets the actuator
   walk into the trap, and a thinking-off actuator demonstrably does.
2. **(b) is untested, and the reason it is untested is that it was never needed.** In the maze the
   danger was first-hand: the agent had already fallen into the trap on a training maze. So (b) is not
   a safer measured thing — it is an unmeasured thing whose safety is asserted.
3. **The risk (b) protects against is bounded by rules already in the required list.** A confident
   generalised belief making the solution unreachable is exactly what these five prevent: the kind
   check (A.11/#9), at least one declared kind (A.2's "do not copy"), the AVOID-needs-an-alternative
   check (v5a), never the last option, and per-decision-only scope (the option returns next choice).
   Add to those: the completing option is **exempt from AVOID** (note 33599 row 5), so the one option
   that would finish the task can never be the one a belief removes.
4. **The strict rule is not discarded — it is applied where it is right.** Note 33599's split does the
   reconciliation: for mandatory work (PARTS) nothing is removed. "Only first-hand evidence removes"
   governs exactly the case where the invariant was designed — a false belief must never make required
   work vanish.

**This is a deliberate choice, and the record says so** (§7: "a deliberate choice to revisit, not an
oversight"). To make revisiting possible, every removal is a trace event carrying the lesson id that
caused it and the option's kind (§10), so the A/B can price the risk and a later switch to (b) is a
rule change with data behind it.

---

## 5. Point 3 — the code-visible FAILED signals, mapped to existing Jack mechanisms

Lessons are written **only after a FAILED task, never after a clean success** (§4.3: success-only
lessons collapsed into one platitude; the study that wrote only from successes ended *below* both
no-learning baselines). So the trigger is the important half of the mechanism. Each item below is a
signal **code can see in Jack today** — the tree-read locations are in §14.

### 5.1 The list — task-END failures trigger the rewrite; mid-task events are evidence it sees (S2)

An earlier draft listed six signals as if all six triggered a rewrite. That mixed two different things
(S2), and the split matters: **one rewrite happens per task, at task END, triggered by the task's final
outcome.** F5 and F6 are **events shown to that rewrite**, not extra triggers.

**Triggers — the task's final outcome is a wall (F1–F4):**

| # | signal | Jack surface (verified) | why it is a wall |
|---|---|---|---|
| F1 | **turn-end verification blocked** | `TurnOutcome::BudgetExhausted` for a spent refusal budget (#647), or `TurnOutcome::StopGatePrevented` (`crates/jack-core/src/stop.rs:33`) — the turn is not verified | the work was claimed done and was not |
| F2 | **a criterion's evidence was rejected** | `Unverified` — `crates/jack-core/src/verify.rs:934`, variants `NoEvidence:936`, `Missing:942`, `Failed:949`, `Stale:958`, `NotEvidence:968`, `AcceptanceGap:989` | names *which* criterion and *why* — the best sentence a rewrite can get |
| F3 | **out of budget** | `TurnOutcome::BudgetExhausted` `stop.rs:37`; `ChildBound(Bound)` `stop.rs:44`; `MaxTurns` `stop.rs:22` | spent the allowance without finishing |
| F4 | **the reply was unusable twice** | `TurnOutcome::Degenerate(DegenerateClass)` `stop.rs:50`; the six classes at `crates/jack-core/src/degenerate.rs:34` (`WrongLanguage, RepetitionLoop, StraySpecialTokens, CutOff, InvalidToolCall, Empty`) | the approach produced output the harness had to throw away |

**Events, not triggers — what the rewrite is SHOWN (F5–F6):**

| # | event | Jack surface (verified) | why it is evidence rather than a trigger |
|---|---|---|---|
| F5 | **a graph row was exhausted** | `NodeState::Exhausted` (`crates/jack-graph/src/lib.rs:143`), the hard-failure class — retry class `Failure` at `crates/jack-graph/src/claims.rs:420` | a hard tool failure the run *routed around*; the task may still succeed, so on its own it is a wall it survived |
| F6 | **stagnation** | `Stagnation` `crates/jack-core/src/planner.rs:651`, `STAGNATION_REPEATS = 3` `planner.rs:72`; `budget_pressure()` `planner.rs:390` with `BUDGET_FIRE_FRACTION = 2/3` `planner.rs:380` | no progress — a cost, and often the *precursor* of F3; a run can stagnate and still finish |

Why the split is not pedantry: triggering a rewrite on F5/F6 would fire on tasks that **succeeded**,
which is the "wasteful" trigger (§5.3) arriving through the back door and the exact churn the v4
failure recorded. It is also what S3 protects against — about half the benchmark trials end on the time
limit, so a per-event rewrite would fire on nearly every task.

### 5.2 What is deliberately NOT a signal

- **`Aborted`** (`stop.rs:28`) — the user interrupted. It must never teach a lesson: the cause is the
  user's, not the task's, and teaching from it is how a system learns to avoid doing what it was
  asked.
- **`NodeState::Blocked`** (`lib.rs:143`, a *transient* model/provider failure, retried) — a retry is
  not a dead end; a lesson written from it would encode a network hiccup as a property of the task.
- **`UNAVAILABLE_MARKER`** — `crates/jack-core/src/verify.rs:2418`, the no-judge case, formatted into
  the operator-facing reason at `:2430` with the axis `AXIS_UNAVAILABLE` at `:2444`. "Unverified is
  never a pass", but it is also **never a failure of the task**: an unavailable judge is the harness's
  fault. Excluding it is the same discipline the dynmem spec applies to a `null` answer — *we could
  not tell* and *it was wrong* are different outcomes and must not be scored together.
- **A `Done` node** — note 33599's warning: do not learn from done nodes. Success is not evidence of a
  wall.

### 5.3 No "wasteful" trigger in v1 — a real difference from the experiment

The experiment's rewrite fired after a maze that **failed or took more than 1.5× the route now known**,
and note 33594 §B says the 1.5× trigger "produced a share of the rewrites".

**v1 is task-END-failure-only (F1–F4).** Reason: Jack has no "the route now known" — no post-hoc cost
baseline against which 1.5× is computable. Inventing one would be inventing a mechanism the experiment
did not test, on top of one it did. The **maze reproduction keeps 1.5×** so it stays comparable to the
frozen run (note 33594 §C).

**S2's question answered explicitly.** If F5/F6 *should* one day trigger a rewrite on an otherwise
successful task, that is precisely Jack's "wasteful" trigger — **allowed** as a later change, and it
must then arrive with its own baseline defined first (options: wall-clock percentile for the task
class, or steps-to-completion against the task's own first attempt). v1 does **not** have it: F5/F6 are
shown to the rewrite (§5.1) and never fire it. Naming this now is what stops "the task succeeded but
wasted work" from being quietly reintroduced as a failure trigger.

---

## 6. Point 4 — lesson scope, the generation pointer, and best-generation revert

### 6.1 Scope is `(project, role, domain)`

A lesson set is scoped by the triple `(project, role, domain)` — the working project, the lane's role,
and the **choice domain** (§2.4). All three are held as **fields in the record**, not as separate keys
or per-lane credentials. Lane identity is one user key per operator ruling, with a lane distinguished
by what that key is *assigned* (`docs/spec/sage/sage-lane-identity.md` §1 item 11, §2.1), so scope
cannot be a key.

**The domain is in the scope because M2 caught that 8 lessons cannot be shared across unrelated choice
types.** A recovery-ladder lesson ("prefer `narrow` when the prompt is too long") is not the same
vocabulary as a done-or-continue lesson ("avoid `declare-done` while `continue` is on the table") — the
kinds are from different closed lists (§3.2), so a shared set would spend its 8 slots on lessons that
can never match at the other choice, and the kind filter would throw most of them out. One set per
`(project, role, domain)`.

Consequence, stated because it is the intended benefit: two lanes with the **same**
`(project, role, domain)` share lessons. That is how experience compounds across lanes of the same kind —
and it is also why the pointer needs a refresh rule (§6.4).

### 6.2 Lessons must NOT be written to the memory gate's facts domain

This is a correctness requirement, not a preference, and it follows from Jack's own code. `sage_remember`
files facts into the one domain the memory gate judges — `request.domain = Some(jack_sage::facts_domain())`
with `memory_type = Fact` at `crates/jack-cli/src/sage.rs:1208-1213` — and the comment there states why:
*"The gate scopes by domain prefix, so a fact filed anywhere else would be stored without a verdict; a
task or observation filed HERE would be judged and could be rejected irreversibly."* And the role
wiring at all is `sage = sage.with_domain(role)` (`sage.rs:797-799`).

A lesson is **not a fact about the world**. It is the agent's own experience, and the REPLACES
supersession judge (`docs/spec/dynmem/memory-supersession.md`) is the wrong judge for it: it asks
"does the NEW replace the OLD value for the same thing", which is a question about facts. A lesson that
a supersession check rejected would be destroyed before the trial mechanism ever saw it — losing
exactly the generations the trial rule exists to compare.

**So:** lessons are stored under their own namespace,
`domain = jack-lessons/<project>/<role>/<domain>`, deliberately **outside** the memory gate's facts
prefix, so they are not judged as facts, and per choice-domain so the 8 slots are spent on lessons that
can match (§6.1). `[belief]` The residual risk, stated plainly: lessons therefore sit outside the gate,
so the gate does not police them.
Their quality control is the **trial and adoption rule** plus the pointer (§6.3) — a different
mechanism, and an evidenced one, whereas the gate is not.

### 6.3 Generations, the pointer, and revert — with the caps and scoring S3 named

- **Generation** = one stored, numbered lesson set, per `(project, role, domain)`:
  `{ gen: u64, lessons: [≤ 8], from_failure: <attempt id>, trial: {result, adopted, score} }`.
- **Pointer** = one record per scope: `{ scope: (project, role, domain), live: gen, best: gen }`.
- **A candidate is never live half-written** (A.8). The order is: store the **whole** set, try it, and
  only then move the pointer. The pointer write is the **single commit point** — a crashed rewrite
  leaves the previous generation live, always.
- **Rejected candidates stay stored and numbered.** The next candidate is `max + 1`, never a reused
  number. Nothing is deleted, so a rejected set is still inspectable and a revert costs nothing.

**The per-task rule, and the cap that actually matters (S3, corrected twice).** The per-task rule is
**one rewrite per failed task** — and it never needed a number, because a task has at most one task-end
failure to rewrite from, and the A.7 parse ladder (`5 000 → 8 000 → 1 400`) is **one** rewrite retried,
not several. An earlier revision capped this at `REWRITES_MAX = 2` per task; that was **the wrong
axis** and limited nothing that hurt.

The churn was **across tasks**, so the cap belongs there: **at most `ADOPTIONS_PER_PHASE` adopted
generations per scope in one training phase** (`[belief]`, 3 is the value v1 starts with). Rationale
from the measured failure, not taste: the v4 churn was **29/30 → 23/30** with an uncapped rewrite, and
about **half the benchmark trials end on the time limit** (F3, the most common trigger — note 33588 §9),
so an uncapped rewrite fires on nearly every second task and the set oscillates. A cap on *adoptions*
bounds the oscillation directly, where a cap on rewrites-per-task did not. Counted and traced (§10: the
`task` row records rewrites; the `generation` row records the adoption decision).

**What `best` means (S3 — a rate, not a raw count).** A raw count of successes favours whichever set
happened to live longest, which is the wrong winner. `best` is therefore the generation with the
**highest success *rate* over the tasks it was live for**, and a comparison against the incumbent is
made **only once the newer set has at least `MIN_TASKS_FOR_COMPARISON = 5` tasks** behind it
(`[belief]`); below that it is recorded but not ranked, so the pointer cannot move on one lucky task.
Ties go to the **earlier** generation, so the pointer is stable rather than oscillating between equal
sets. Both numbers are stored per generation in `trial.score` (`{ successes, tasks }`, never a bare
count).

**Adoption and ranking are two different tests — do not merge them (corrected).** A candidate is
**adopted on the single same-task trial if not worse** (§9.5); **`best` is ranked by success rate once a
generation has the minimum sample**. The minimum sample applies **only to ranking `best`**, **never to
adoption** — adoption is decided by the one paired same-task trial that §9.5 defines, and `MIN_TASKS_FOR_COMPARISON`
(5, `[belief]`) governs only when a generation becomes comparable for the `best` pointer.

**Revert: not automatic in v1 (S3 — this is a scope reduction, stated as one).** Since an untrialled
candidate is never adopted (§9.5), the provisional *adopt-and-revert-on-the-next-failure* case **no
longer exists** — a set is only live because it won its same-task trial. So automatic revert-on-failure
is **dropped from v1**. What remains is: `best` is **recorded** per scope, and a **revert happens once,
explicitly, at the END of a training phase**, if the live set's rate is below `best`'s. That is also
what covers the **6-versus-12 finding** (the record's score peaked mid-training and did not improve
after), because the comparison is made at a checkpoint boundary rather than in the middle of a task
stream.

**Non-replayable tasks (S3 — this case was dropped, it is back).** A task that cannot be replayed
identically (a shared repo moved under it, a live endpoint, a time-limit ending that is not
reproducible) **cannot be trialled**, and a candidate that cannot be trialled is never adopted: it is
stored and numbered as `rejected-untrialled` and the pointer does not move. So:

> **v1 learns only where tasks replay.** That is a real limit on v1's learning rate, and it is stated
> rather than papered over. The clustered alternative is the A/B's training set (§12.2), which is
> chosen to be replayable — which is exactly why the A/B needs a training phase at all (M7).

- **Best-generation revert** is a **pointer move back to `best`**, never a deletion or a re-store. This
  applies the record's own invariant (*recall, do not prune* — §2 lesson 2, §6 lesson 13) to the agent's
  own experience.
- **No pointer = no lessons.** Which means zero extra calls (§12), and the store is asserted empty at
  the start of a unit so a leak from a previous unit is a loud test failure, not a quiet confound (B).

### 6.4 The pointer-refresh rule — my decision

The amendment (note 33592) leaves this to the architect: a pointer changed by another lane in the same
`(project, role)` scope may be picked up **at next session start**, or by a **cheap periodic pointer
check** — **never per choice**.

**Decision: read at session start, and re-read exactly once more, immediately before this lane commits
a rewrite. Never during a run.**

Reasons:

1. **Experimental validity.** The trial rule compares a candidate against the live set on the same task
   with the same budget. If the set could change *mid-run* — because a peer lane adopted a generation —
   the two halves of a paired comparison would be run under different lessons and the trial would be
   measuring noise. "Stale but consistent for the session" is a **feature** for an A/B, not a defect.
2. **It is the amendment's own design.** §5.0 says the live set is loaded at session start and when the
   pointer changes, with **no store call per choice**; matching happens in-harness against vectors
   computed once at load. A per-run refresh would put a store call back inside the run.
3. **The one dangerous moment is the rewrite commit**, and that is covered. Committing a candidate
   without looking at the pointer would overwrite a peer's newer generation with one numbered from a
   stale view — the half-written failure A.8 forbids, arriving from a different direction. So the
   re-read happens there.
4. **A periodic check was rejected** because it adds a background call on a shared node whose recall
   cost is a known open problem (`#603`, note 33603), and it buys nothing the session-start read does
   not: a lane that wants a peer's lessons simply starts a session.

**If the pointer moved since session start, the candidate is `rejected-stale` (S4).** This is the
corollary of point 3 and it was missing: the trial compared the candidate against the set that was live
**when the trial began**, so if a peer lane adopted a different generation in the meantime, the
comparison is against a set that is no longer live and the result does not mean what adoption would
claim. The rule:

> On the pre-commit re-read, if `pointer.live` is no longer the generation this lane trialled against,
> the candidate is stored, numbered, marked **`rejected-stale`**, and **the pointer does not move** —
> not to the candidate, and not to this lane's `best`. The next task picks up whatever is live.

The candidate is **not** deleted (recall-don't-prune) and **not** adopted on a stale comparison. A
`rejected-stale` record carries both generation numbers, so the trace says which peer won and against
what. This is the same discipline as A.8 from the other side: A.8 stops a half-written set going live;
S4 stops a correctly-written set going live on a stale verdict.

`[belief]` — this is a design decision, not a measurement. It is testable: the A/B trace records which
generation each choice used, so a mid-session divergence is visible rather than assumed absent.

### 6.5 What this actually requires of SAGE — nothing unreleased

Note 33603 states the dependency, and it is deliberately small. **Anything from SAGE v11.25.5 onward
works**; no branch, no fork, no unreleased patch is needed for v1.

**What v1 uses, and only this:**

1. **Durable storage of lesson generations** and of **the pointer record per
   `(project, role, domain)`** (§6.3) — ordinary stored records, written under
   `domain = jack-lessons/<project>/<role>/<domain>` (§6.2).
2. **One read at session start** (§6.4) that loads the live generation and the pointer.
3. Nothing else. **Nothing is recalled from the store per choice** (§7.1), so the recall path — the
   part with the known cost problem (`#603`) — is not on v1's hot path at all.

**The experiment's setup, as a limit rather than a requirement.** The research ran on **v11.25.5 plus
one local, non-upstream commit** that reports cosine similarity on query results. **The result did not
depend on it** — the winning agent reads the value and never uses it. Stated plainly: the run was
**not re-run on a release build**, so "release parity" is an inference from "the value was unused",
not a measurement.

**Upstream work that exists and is NOT a dependency.** **Five** PRs were filed 2026-11-20; **three are
relevant to v1** and are listed below, and none of the five is merged (latest release v11.25.10 at the
time of writing). The two not listed do not touch anything this page uses.

| PR | what it does | why v1 does not need it |
|---|---|---|
| #569 | exclude-by-tag on recall + commit-first `replace()` | the reader it enables is a rejected-generation exclusion; the pointer (§6.3) already does that job |
| #570 | node-local recall outcome feedback (helped / hurt / unused), opt-in | it is the **future consumer** of §10's per-lesson counters, not a producer they need |
| #571 | embeddings stored as float32 instead of JSON, ~13× faster vector recall | it addresses recall cost on the shared node (`#603`); v1 does no per-choice recall (§7.1) |

**Design rule that follows:** v1 must not be built around any of them. They are named so a later
reader can find them, and so that #570 is on record as the reason the per-lesson counters are emitted
from the start (§10.1) even though **nothing reads them yet**.

**The maze reproduction (§12.4) needs no SAGE branch at all** — its lessons live in the harness.

---

## 7. The directive path: matching, the kind check, precedence

### 7.1 Load, then match in the harness (amendment 5.0/5.1 — supersedes per-option store queries)

The research record queried the store **per option** (top 2 by embedding relevance). **The amendment
supersedes the storage half of that**: the live generation is loaded into the harness at session start
and on pointer change, and there is **no store call per choice**. The store is the durable record only.

**What is NOT superseded is the per-option SHAPE of the match (M4).** An earlier draft replaced "top 2
per option" with "pre-filter by kind, then rank globally, then cut" — and that re-creates the exact
failure v3 recorded: when lessons are ranked globally against the whole choice, the lesson about the
dangerous option gets crowded out by lessons about easier options, and that is the failure acceptance
item 2 exists to prevent. So the per-option selection is restored **verbatim**; only the store call is
gone, because the vectors are already in memory.

**Known difference from the experiment, stated:** there, the store was queried per option. Here, the
same **per-option selection rule** runs in-harness against the loaded set. That is the amendment's
intended substitution, and the matched-lesson trace (§10) exists precisely so the A/B can show whether
it held.

### 7.2 Matching, in the harness — per option, then de-duplicate, then cut (M4)

The tested rule, restored:

1. **For each option, in option order**, take that option's **2 most similar lessons** by embedding
   similarity — the option's `match_text` (§7.5) against the lesson's embedded **whole record**.
2. **De-duplicate** by lesson text, keeping the **first** occurrence — so a lesson that is nearest to
   an earlier option keeps that option's position.
3. **Cut to 4** distinct lessons, in option order (nearest option's lessons first).

**Per option is the point, not an optimisation.** It is what makes the lesson about the dangerous option
survive next to three lessons about cheap options — the v3 failure in one sentence.

**Where the kind filter goes — before the selection, and stated as a deliberate difference.** The
reference applied its kind filter **after the cut**, to the four already-selected lessons; Jack applies
the pre-filter **before** the per-option selection (§7.3 is the check, this is the match). **Jack's
order is the better one, and the difference is deliberate:** filtering after the cut spends the 4 slots
on lessons that are then discarded by the kind check one step later, so a filter-after-cut wastes slots
a legal lesson could have used. Jack's order is **filter → per-option select → cut**, so the 4 slots
are spent only on lessons that could actually issue a directive. An earlier draft did the filter before
the cut but ranked globally; the correction is that the filter survives and only the *global ranking*
is replaced by the *per-option selection*. If filtering changes which lessons survive at some seed,
that is visible in the matched-lesson trace.

**If the pre-filter leaves nothing, no directive call is made at all** (A.3) — zero cost, not four
calls that all return `not relevant`.

**What is embedded is the WHOLE record** — cue + lesson + declared kinds — not the cue alone (§9.6).
Embedding only the cue loses the kinds the filter and the check depend on, and the tested version
embedded the whole record.

**Deliberate decision — "most important first" is NOT used by matching.** The rewrite prompt asks the
model for "at most 8, most important first". In the experiment that ordering was **asked but not used**.
This page keeps it out of matching and **logs it**: the stored order is preserved as a field, matching
uses per-option similarity only, and the trace records the stored rank of every matched lesson so the
A/B can test whether honouring it helps. Reason: the cap of 4 means ordering could start to matter, so
the choice is made explicitly rather than inherited by accident (note 33594 §B asks exactly this).

### 7.3 The kind check — a directive is dropped if any check fails

Per directive (A.11, A.2, note 33588 §5). All kind comparisons are against **the domain's own closed
list** (§2.4, §3.2), never a global one:

1. the label exists among the options on the table;
2. a **PREFER** names an option of one of the lesson's declared `prefer` kinds; an **AVOID** names one
   of its declared `avoid` kinds — both resolved within the current domain's kinds;
3. **at least one kind must be declared** — a lesson with no declared kind can issue **neither**. This
   is the rule note 33594 A.2 flags as **"do not copy from the reference"**: there a lesson with no
   declared prefer kind could still issue an unchecked PREFER. Jack's rule (kind must match; at least
   one kind declared) is the intended behaviour.
4. an **AVOID** from a lesson that also declares a `prefer` kind stands only if an option of that
   preferred kind is **actually on offer** (v5a: without it, "prefer beacon, avoid unexplored" removed
   the only safe exit when no beacon exit existed).

Dropped directives are counted with the check that dropped them (§10) — never silently discarded.

**A lesson whose kinds are not in this domain is simply not matched** — the domains have disjoint kind
vocabularies, so a recovery lesson can never issue a directive at a done-or-continue choice. That is
the scope rule (§6.1) doing its job, not a check failure.

### 7.4 Precedence (code) — and what the decision call is shown

1. **Only a code-PROVED completion is exempt from AVOID (S1).** An earlier draft said "the completing
   option", which let **`declare-done`** count as completing — and that is a serious error: it would
   make the most valuable lesson in the done-or-continue domain (*do not declare done too early*)
   impossible to express, because the option it protects against would be exempt from the very
   directive that guards it. So `completing` is set **only** when code has proved the acceptance
   surface holds (`crates/jack-core/src/verify.rs:1188`, `acceptance_gap`), which is the same proof the
   stop gate uses. **`declare-done` is an ordinary alternative**, avoidable while `continue` is on the
   table.
   **Per domain:** the maze sets `completing_kind = goal` (the exit tile is a code-known completion);
   `done-or-continue` sets `completing_kind = None` and relies on the code proof alone (§2.4).
   If a proved completion is the only such option, **code takes it** and no decision call happens (A.1).
2. **AVOID removals**, while another option remains. **Never the last option** (A: "The last option is
   never removed"). Among PARTS, no removal at all — AVOID means *later* (§3.4).
3. **After removals:** PREFER directives naming a removed option are **dropped**, and **the AVOID
   directives are not shown to the decision call** — the option is already gone, so re-stating the
   avoidance is a wasted line that invites the actuator to reason about what is no longer there.
   **AVOIDs are shown only when nothing was removed** (A.4).
4. **One option left → taken, no decision call** (A.5). `source: Code(LastRemaining)`.
5. **Single option → no model call and no agent call at all** (A.2).

### 7.5 Option descriptions are produced by CODE — and carry the SITUATION (A.11, M3)

Lessons carry **no task-specific identifiers**, the cue is worded like the option descriptions, and the
descriptions are code-rendered — that is precisely what makes matching and the kind check work.

**M3's correction — this is the difference between unconditional and useful lessons.** An earlier draft's
description was `<label>: a <kind> subtask — <target>, <cost-to-start>`, which carries **no situation**:
a lesson could then only say "avoid `retry`", never "avoid `retry` when the prompt was already too long
twice". The producer must supply, in **fixed wording**, the code-known situation of *this* choice:

```
<label>: <kind> — <situation>, <how often this rung was used in this task>, <budget share left>
```

For each v1 domain the situation is code-known and therefore renderable:

| domain | `<situation>` (fixed wording, from code) | example |
|---|---|---|
| `recovery` | the degenerate class or the axis that failed: `after a repetition loop`, `after the prompt was too long`, `after the verify axis said <axis>` | `A: retry — after a repetition loop, used once already, 41% of budget left` |
| `stagnation` | `after <n> turns with no progress` | `B: change-approach — after 3 turns with no progress, 62% of budget left` |
| `done-or-continue` | the open acceptance criteria by name, and whether each has evidence | `A: declare-done — 1 of 3 criteria unproven (criterion 2 has no evidence), 18% of budget left` |
| `agent-type` | the shape of the work code has observed: files touched, whether a build or test exists | `C: <agent type> — 4 files touched, a test target exists, 55% of budget left` |
| `parts` (unarmed) | `startable now` / `n steps` and the relation | `D: a deliver subtask — the config file, startable now` |

**M3's second correction — `match_text` is separate from the shown description.** The task-specific
`target` (a path, a criterion id) must **not** be in the match text: lessons carry no identifiers, so a
target token can only add noise to a similarity. So the option carries **two** strings, both produced by
the code that raises the choice (§2.4):

- `description` — what the directive and decision calls are **shown** (the line above, target included).
- `match_text` — what the option is **matched** by: the situation and kind, with the target dropped.

`"an option leads "` + `match_text` is the query. The model's free text is kept as `detail` **outside**
both and is never shown to the directive or decision call. **Simplest correct implementation, and the
one the review asked for:** the producer supplies `description` and `match_text` as plain strings; the
agent does not derive either from the graph.

---

## 8. Point 5 — the per-choice cost bound (M5, M6, S6)

### 8.1 What a choice costs, in calls — and in BOTH token directions (S6)

| situation | directive calls | decision calls |
|---|---|---|
| no lesson's kind on the table (pre-filter) | 0 | **per `when_no_directive`** (N1) |
| single option | 0 | 0 |
| a code-proved completing option | 0 | 0 (code takes it) |
| after removals, one left | as matched | 0 (code takes it) |
| otherwise | ≤ 4 (one per matched lesson) | 1 |

**What happens when nothing stands — `when_no_directive` (N1, new).** The row above is the one the
review caught, and it is a **domain parameter**, not a policy: `DomainSpec.when_no_directive` (§2.4).

- **The maze sets `DecisionCall`** — it still makes the **short decision call, with `(none)` as the
  instructions**. This is not a convenience: in the frozen run, the tested **control arm** and every
  memory-arm choice where nothing matched used exactly that call. Handing the maze back to "today's
  path" would delete the control arm, and the before-training check (§12.2) would compare two things
  that are no longer the same shape. So the maze has **no** path today to hand back to.
- **The Jack domains set `TodaysPath`** — stated explicitly, because the mirror-image mistake is the
  dangerous one here: **if lessons matched but every directive was dropped by the kind check or came
  back "not relevant", the Jack domains hand the choice to today's path unchanged.** Otherwise the
  short call would replace a code decision the domain already makes, with **no memory input at all**,
  and the on-arm would differ from the off-arm for a reason that is not the lessons. That would
  silently invalidate the A/B (§12.2) — the one thing the gate exists to prevent.
- **The pre-filter's zero-cost case is unaffected either way:** with no lesson whose kind is on the
  table there are **zero directive calls**, and only the `when_no_directive` choice decides whether a
  decision call happens.

**Worst case per choice: 5 calls.** Directive calls cap at **32 output tokens**; the decision call at
**4**. So ≤ 132 output tokens of new model spend per choice. Both are an order of magnitude below
`PLANNER_MAX_TOKENS = 4_000` (`crates/jack-core/src/planner_spend.rs:36`), the bound on the one planner
inference this page's predecessor used to be measured against — note that **nothing feeds a planner
call any more** (§11.1: the armed domains are the alternative sets), so the comparison is a ceiling on
an analogous call, not a saving this page claims.

**S6 — counting output tokens alone understates the cost by the factor that matters.** The ~5× cost
measured in the maze was **INPUT** tokens: each directive call carries the option list, and each
decision call carries the options plus the standing directives. So the counter records, per choice and
per run, **prompt tokens and output tokens separately**, and the cost claim in the A/B (§12) is made on
the **sum**. The 132-token figure above is the *output* half; the input half is
`4 × (options block + one lesson) + 1 × (state + options + directives)`, which is roughly an order of
magnitude larger and is why the **wall-clock/budget gate is the real veto** (§8.3, §12.2) rather than a
token ratio.

### 8.2 The per-run cap — a budget SHARE, not a call count (M5)

An earlier draft capped a run at `REASONING_CHOICES_MAX = 4`, mirroring `PLANNER_TURNS_MAX = 4`
(`crates/jack-core/src/agent.rs:626`). **That was wrong and the review is right (M5):** the maze agent
was consulted at **every** choice, **20–60 per attempt**, and the fatal choice is often **late** — a cap
of 4 would silently stop listening exactly where the run is going wrong, and would make the Jack A/B
measure something different from what the maze measured.

**So the bound is on cost, not on count, and it is a domain parameter (§2.4):**

```
bounds.choices = Unlimited | { max_share_of_choice_calls: f32 }   // default 1.0 = every choice
```

- **The maze domain sets `Unlimited`** — the reproduction must be consulted at every choice, as tested.
- **Jack domains default to every eligible choice** (`1.0`), bounded by the **token/latency** budget
  below rather than by a count. A count is the wrong instrument because choices are not
  interchangeable: the twenty-fifth may be the one that loses the task.
- If a count-like bound is ever needed, it is expressed as a **share of the domain's eligible
  choices**, so it scales with the task instead of punishing long ones — and it appears in the trace so
  the A/B can see how often the bound was actually hit.

`[belief]` There is no measured Jack value for this bound. That is stated rather than invented: the
review asked either for a bound justified by data or for a parameter with the maze unlimited, and v1
takes the second because it is the honest one. The A/B reports the share of eligible choices consulted,
so a future bound can be argued from Jack's own numbers.

### 8.3 The latency budget, and abstain-on-overrun (amendment 5.6, M6)

A wall-clock budget per choice for the whole agent, checked against a deadline taken **before the first
call**. On overrun the remaining calls are abandoned and the agent **abstains**: no options removed, no
directives emitted, a trace event recording `abstained` with the reason, and the choice proceeds
exactly as today.

**M6's first correction — the directive calls must run in PARALLEL.** An earlier draft had four 800 ms
directive calls plus a 400 ms decision call inside a 2 000 ms budget, **sequentially**, which does not
fit: 4 × 800 + 400 = 3 600 ms. The four directive calls are independent (each sees the options and
**one** lesson, §9.1), so they are issued concurrently against one shared deadline, and the decision
call follows the join. The budget then reads: `max(directives) + decision ≤ CHOICE_BUDGET_MS`, i.e.
800 + 1 500 = 2 300 ms against 3 000, leaving 700 ms of headroom for queueing.

**M6's second correction — a slow endpoint must not silently make the on-arm the off-arm.** Because
overrun abstains, an endpoint that is merely slow turns every choice into "no directive" and the A/B
then reads **"no effect"** when the truth is **"never ran"**. So the abstain rate is:

1. **a reported counter** — `choices`, `eligible`, `abstained`, and the abstain reason, per run (§10);
2. **an A/B validity gate** — if **more than 10% of eligible choices abstained**, the run is
   **INCONCLUSIVE**, not negative. It is re-run or the budget is raised; it is never reported as
   "memory does not help".

**Values — `[belief]`, parameters for the A/B to tune, not measured laws:**

| constant | value | reason |
|---|---|---|
| `CHOICE_BUDGET_MS` | 3 000 | the agent's whole contribution to one decision |
| `DIRECTIVE_TIMEOUT_MS` | 800 | one ≤32-token thinking-off call; **parallel** |
| `DECISION_TIMEOUT_MS` | 1 500 | one ≤4-token call; **raised from 400**, see below |
| `ABSTAIN_INCONCLUSIVE_SHARE` | 0.10 | above this the run did not test the mechanism (M6) |

**The decision ceiling was raised from 400 ms to 1 500 ms after the first experiment (#640, note
36649), and the budget with it.** Every decision call in that run failed: the endpoint answers in
**565–600 ms** from inside a container, so a 400 ms ceiling aborted *every* call and every pick was
the parser fallback. The arm measured the fallback rather than the model — M6's second correction
arriving by a route it did not anticipate, where the ceiling is short enough to make the on-arm the
off-arm. `CHOICE_BUDGET_MS` moved from 2 000 to 3 000 so the M6 invariant
`max(directives) + decision ≤ CHOICE_BUDGET_MS` still holds with headroom (800 + 1 500 = 2 300
against 3 000).

Both ceilings are **operator-overridable per run** — `JACK_REASONING_DIRECTIVE_MS` and
`JACK_REASONING_DECISION_MS` — because latency is a property of the deployment, not of the domain.
A value that is not a positive count leaves the default in place, and a raised pair widens
`choice_ms` to at least their sum so the budget cannot abort every choice by construction. The
record also journals `decision_ms_actual` and `decision_hit_ceiling`, so "the endpoint was too slow
for the setting" is readable from the journal rather than inferred from a fallback that also looks
like a bad answer.

The calibration is against Jack's existing side-call timeouts, which are the only comparable numbers in
the tree: `AXIS_TIMEOUT_MS = 20_000` (`verify.rs:92`), `DEFAULT_JUDGE_TIMEOUT_MS = 20_000`
(`crates/jack-dynmem/src/judge.rs:96`), `GUARD_TIMEOUT_MS = 10_000`
(`crates/jack-core/src/language_guard.rs:43`). Those are single calls with 20 s to spend; the agent
makes a parallel fan-out plus one call inside a decision that itself has a sibling 20 s budget. 2 s is
the point beyond which the marginal value of a directive is not worth the wall clock — and note 33588
§9's fifth open question is that **Jack's tasks already end on the time limit**, so an agent that can
push a run over the limit to improve a choice is a net loss. The abstain path is what makes the budget
safe: a slow node degrades to today's behaviour, never to a slower run.

**The maze reproduction switches the latency budget OFF (§12.4, S8).** The reference ran with no such
budget, so imposing one would change the thing being reproduced and could manufacture abstentions that
the frozen run never had. `bounds.latency = None` is a domain parameter, not a special case.

---

## 9. The three calls, and the parameters that are easy to lose

**All three are COMPLETE PROMPT STRINGS per domain (M1, corrected), not one fixed wording with slots.**
Each domain supplies its own `prompts` (§2.4) as **three whole prompt strings** — directive, decision,
rewrite — because a small fixed set of slots cannot produce the maze prompts **verbatim**, and the
reproduction must run the tested wording rather than a near-copy of it. So the slots of the earlier
revision are gone: a domain owns the full string.

**What is enforced instead of a slot template** is a **structural test** over each domain's three
strings, asserting only the parts that must be present and the parts that must not:

| required | why |
|---|---|
| the directive output form (`PREFER`/`AVOID` line, or `not relevant`) | the parser (§9.1) depends on it |
| the decision output form (**one option label**, ≤ 4 tokens) | the parser (§9.2) depends on it |
| the rewrite's JSON schema with the declared keys | the parse ladder (§9.3) depends on it |
| **no statement about any option kind** | A.12: a prompt that hints at a kind is the domain hint §9.4 forbids |

The maze domain supplies the maze wording **verbatim** (§12.4); the Jack domains supply the wording
below with their own kind list substituted. **Nothing in the agent's code inspects a prompt string** —
it is passed through — so the test is the only place the structure is checked.

**S7 — sub-call thinking is not the main model's setting.** All three calls below run **thinking-off**
(except the rewrite's attempts 1–2, §9.3, which run thinking-**on** deliberately). That is a property of
the *call*, not inherited from the main model's `JACK_THINKING`: if the main model runs with thinking on,
the agent's directive and decision calls still run off, because a ≤4-token answer does not need it and
the whole cost argument (§8) assumes it. **And in the A/B, the main model's thinking setting is pinned
identically in both arms** (§12.2) — otherwise the arms differ in two things and the result is
unattributable.

**Scope statement (#371 step 1) — what the thinking knob covers today.** Shipped behaviour at
`origin/main`, no default changed here. Citations are to the code:

- **The main-loop turn follows the run's thinking mode.** `crates/jack-cli/src/turn.rs:149-190`
  resolves it once per launch: the `thinking` settings key first
  (`crates/jack-config/src/lib.rs:1338-1360`), then `JACK_THINKING`
  (`crates/jack-provider/src/wire.rs:94, 115-123`), and pins it on the adapter
  (`crates/jack-provider/src/wire.rs:1026`; `crates/jack-provider/src/openai.rs:1293`). The main
  loop states it per call in `CallOptions` (`crates/jack-core/src/agent.rs:11477-11486`).
- **Precedence.** A `thinking` settings key wins over `JACK_THINKING`
  (`crates/jack-provider/src/wire.rs:115-123`, test at `:2262-2280`). An unrecognised value from
  either source is warned about and fails safe to `disabled`
  (`crates/jack-provider/src/wire.rs:140-168`).
- **Neutral default.** Unset emits **no** `thinking` field on either wire
  (`crates/jack-provider/src/wire.rs:86, 170-176, 295-297`; `crates/jack-provider/src/openai.rs:393-410`;
  tests at `wire.rs:1271-1306` and `crates/jack-cli/tests/reasoning_thinking_setting_640.rs`).
  `ops/feature-switches.tsv:201` records `JACK_THINKING` as `never`, default `unset`.
- **The reasoning agent's directive and decision calls are NOT covered by it.** They state their own
  `disabled` (`crates/jack-core/src/reasoning.rs:10091, 10397`), and the rewrite ladder states
  `enabled` / `disabled` per rung (`crates/jack-core/src/reasoning.rs:11456-11466`); all ride
  `one_call` -> `stream_with` (`crates/jack-core/src/reasoning.rs:8859-8900`), forwarded by
  `crates/jack-cli/src/subagents.rs:87-111`.
  `crates/jack-cli/tests/reasoning_side_call_thinking_640.rs` proves the main turn and the side
  calls carry different values in one run.
- **The per-round `JACK_THINK_POLICY` is a separate knob.** `adaptive` can state `disabled` for a
  mechanical round (`crates/jack-core/src/think_policy.rs:10-20`; `crates/jack-core/src/agent.rs:11413, 11455-11460`);
  `budget` never states a thinking mode and only sets the per-call effort cap
  (`crates/jack-core/src/think_policy.rs:22-31, 65-72, 258-266`).
- **Note:** the comment at `crates/jack-core/src/reasoning.rs:8861` cites "§9.7" for the side-call
  rule, but the rule is **S7** (this section); §9.7 is the track record.

### 9.1 Directive call (thinking off, ≤32 tokens, temperature 0.3) — one per lesson

Sees **ONLY the options and one lesson. No task state, no history, no map.** Template, with the Jack
wording; the maze domain's wording is its own (`<domain-noun>`):

> You are working a <domain-noun>. Below are the options open to you right now, each with a label, and
> ONE memory from your earlier attempts. Write the single instruction this memory gives for THIS choice,
> in exactly one of these forms and nothing else:
> PREFER <label>: <reason, at most 10 words>
> AVOID <label>: <reason, at most 10 words>
> not relevant
> Use only labels from the list, and apply the memory ONLY to an option whose description matches
> what the memory is about. Be definite; no 'maybe', no restating the memory.

**Parsing:** the **first line only**; anything not starting `PREFER` or `AVOID` counts as "not
relevant" (A.6). Strip the model's stray end-of-text token (B).

### 9.2 Decision call (thinking off, ≤4 tokens, temperature 0.3) — **this call makes the pick (M8)**

Sees the **code-known state, the remaining options and the standing directives**. This is the tested
behaviour and it is not negotiable per domain: **the short call decides.** It is *not* handed to a
free-form actuator prompt, because that is the "paste the playbook into the prompt" variant that lost
(§4.6, 4/3/3 of 6).

> You are working a <domain-noun> to reach its acceptance criteria. Choose which open option to take
> next. The instructions listed come from your own past experience: follow them. If two conflict, obey
> the AVOID. With no instruction, prefer the option most likely to reach the acceptance criteria, then
> the cheapest to start. Respond with ONLY the option's label letter.

**Parsing:** an **invalid or missing label takes the first remaining option** (A.6) — a definite,
deterministic fallback rather than a second call. The result is returned in the verdict with
`source: DecisionCall` (§2.2), so "who picked" is recorded rather than assumed.

### 9.3 Rewrite call (thinking ON — the one place) — after a FAILED task only

Sees the **WHOLE attempt**: every choice, the options, **what its lessons said at each choice**, what it
picked, what happened; the final state; the outcome; the work wasted; the lessons it held.

> You just finished one attempt at a <domain-noun>. Below is the WHOLE attempt: every choice you faced,
> the options you had, what you picked and what happened, then the final state, the outcome, how much
> work you wasted, and the lessons you held going in. Work out which choices cost you the attempt or
> wasted work, and which lesson (if any) pushed you into them. Then rewrite your COMPLETE set of lessons
> for a DIFFERENT task of the same kind (same project, role and choice type, different request): keep
> the ones that still hold, merge ones that say the same thing, fix or DROP any that caused wasted work
> or contradict each other, add what is new. At most 8, most important first. Each lesson is an object
> with: 'when' — the trigger, worded like the option descriptions you are shown; 'lesson' — a direct
> instruction starting with PREFER or AVOID; 'prefer' and 'avoid' — the KIND of option the lesson says
> to prefer / avoid, each one of <kind-list> or null. No identifiers, no labels. Answer with ONLY a JSON
> array [...].

**`<kind-list>` is the domain's own closed list (M1).** For the maze it is the maze's four; for
`recovery` it is `"retry", "narrow", "change-approach", "stop"`; and so on per §3.2. The earlier draft
hard-coded the six PARTS kinds here, which would have made a recovery lesson unexpressible.

**Input shape (A.10):** the last **60 choices in short form** (forced choices included), the final
state, an outcome sentence and a waste sentence. Without per-choice "which directives my lessons gave",
the rewrite **cannot blame and drop a bad lesson** — that is why the trace in §10 is not optional.

**Token ladder on a parse or content failure (A.7):** attempt 1, thinking on, **5 000** tokens; attempt
2, thinking on, **8 000**; attempt 3, thinking **off**, **1 400**. If all three fail, **the old set
stays live** — an unparseable rewrite is never a live set.

### 9.4 Prompts carry no domain hints (A.12)

None of the three prompts contains a statement about any option kind. This is a regression test, not a
style note: in the experiment a hint in the directive prompt ("X is NOT the goal") was turned into
harmful AVOIDs and lost an A/B. Naming the closed kind list in the **rewrite** schema is not a hint —
it is the required output vocabulary, exactly as the maze prompt did. This applies to every domain's
template, so a new domain cannot introduce a hint without failing the test.

### 9.5 Trial and adoption (A.8, C, S3)

A rewritten set is a **candidate generation**, tried on the **same task with the same budget**. Rank comes
from the **domain's `outcome_rank`** (§2.4) — the maze's is
**completed (fewer steps better) > out of budget > stuck**; **`done-or-continue`'s** is **completed >
stopped-unproven > stalled-out > stuck > out of budget**. Two tiers are Jack's own, and the order between
them is the point: `stopped-unproven` (the refusal limit accepting an unproven end of turn — a **chosen
stop**, not a spent allowance) ranks **above** `stalled-out` (`ChildBound`/`MaxTurns` — a **wall**, but
not a stuck one), because a chosen stop must rank above any ending the run can reach merely by refusing to
stop, and `stalled-out` contains the turn cap. (Note that `stalled-out` is only reachable by never stopping
when `--max-turns` was set: with the default flags there is no turn cap, so such a run burns the
`--timeout` clock ceiling and ends `out-of-budget`. Both walls are therefore below the chosen stop.) Only
then does the pointer move (§6.3).

The **20 percent noise margin is `done-or-continue`'s**, not a property of "the Jack domains" in general.
That domain declares `CostTieBreak::SameEnding { margin_percent: 20 }` (`done_or_continue_phase_budget`,
`reasoning.rs`), so inside the same ending a cheaper attempt is the better one — but only when it is cheaper
by more than 20% of the dearer attempt's cost. Inside that band the pair is a **tie**, and the domain's tie
rule decides; the margin exists because a Jack replay is noisy, and without it the cost term would adopt a
candidate that merely failed a step sooner. The **maze** declares `CostTieBreak::CompletedOnly` instead:
there, two failures of the same kind are equal whatever their step counts, and steps order attempts only
inside `completed`, where finishing later is worse. Under either rule a **class** difference is settled by
the rank before cost is consulted at all, so the margin can never lift one ending above another. A refusal
always means the same thing: the pointer does not move, the refused set keeps its number and stays stored
(never recalled), and the next candidate takes the **next** number. A refused candidate therefore does
**not** make a scope warm: the next attempt is still a cold start.

**A tie repeats a setting, not a constant.** Three rules exist, as values rather than edits to the
comparator. **Two of them have been RUN** by the research track and one never has:

| rule | run? | tie with a live set | tie with no live set |
|---|---|---|---|
| `Candidate` (**the default**) | run — the scored run, and the old-rewriter arm | adopts | adopts |
| `CandidateOnColdStart` | run — the new-rewriter arm, which won together with the track record (the two arms were **not** separated) | **keeps the incumbent** | **adopts** |
| `Incumbent` | **never run** — reachable, unmeasured | keeps the incumbent | keeps — so a tie can leave a scope with no set at all |

`Candidate` stays the **default**, so the shipped behaviour is adopt-on-equal-or-better: a first set goes
live on a tie. `CandidateOnColdStart` is the rule neither of the other two can express, because it is
decided *by whether a live set exists*: with no set there is nothing to keep, so the first set goes live
on a tie; once a set is live, a tie keeps it and only a **strictly better** candidate goes live. Better
and worse never consult a rule at all. All three are pinned row by row by
`the_tie_rule_truth_table_is_pinned_row_by_row`, and the reference configuration's own per-unit decisions
are vendored at `conformance/fixtures/core/adoption-record.json` and replayed by
`the_adoption_record_replays_every_decision`.

**The non-replayable case is in scope, not dropped (S3).** A task that cannot be replayed identically is
**not trialled**, so its candidate is stored as `rejected-untrialled` and the pointer does not move
(§6.3). **v1 therefore learns only where tasks replay**, and that is the reason the A/B's training set
(§12.2) must be replayable by construction rather than whatever happened to run.

### 9.6 The parameter table (note 33594 §B) — values are tested; the REASONS are `[belief]` (S5)

**S5's correction.** An earlier draft gave each row a confident justification. The *values* come from the
frozen run; the *explanations* are this page's guesses and are labelled as such. The table states which.

| parameter | value | tested or `[belief]` |
|---|---|---|
| temperature, directive | 0.3 | tested |
| temperature, decision | 0.3 | tested |
| temperature, rewrite | 0.2 | tested |
| cap, directive | 32 tokens | tested |
| cap, decision | 4 tokens | tested |
| options shown | **nearest six by known cost**, deterministic tie order, labels A–F | tested |
| matching | **per option top 2, de-duplicated by lesson text, option order (nearest first), cut to 4** | tested (M4) |
| match query | `"an option leads " + match_text` | tested wording; `match_text` is a domain parameter (§7.5) |
| lesson text embedded | the **whole** record (cue + lesson + kinds) | tested (M4) |
| lessons per set | 8 | tested |
| cue length | 200 chars | tested |
| lesson length | 300 chars | tested |
| kinds | normalised to **the domain's** closed list; **unknown → none** | Jack's requirement (§3.2); the maze's four supply the maze |
| directive context | options + **one** lesson only | tested — adding state re-creates the full-prompt failure (§4.6) |
| decision context | code-known state + remaining options + standing directives | tested |
| adoption | equal or better, ties adopt | tested |
| no pointer | no lessons | tested (acceptance part 1 item 8) |
| output hygiene | strip stray end-of-text token; first line only | tested |
| rewrite trigger | **task-end FAILURE only** in v1 (F1–F4); the maze keeps 1.5× **and the cold-start trigger** (§12.4) | Jack's decision (§5.1, §5.3) |
| rewrites per task | **1** (one per failed task; the parse ladder is one rewrite retried) | Jack's decision (§6.3) |
| adoptions per scope per phase | **3** (`ADOPTIONS_PER_PHASE`) | §6.3; the number is `[belief]` |
| minimum tasks before ranking | **5** (`MIN_TASKS_FOR_COMPARISON`) | §6.3; `[belief]` |
| "most important first" | asked in the rewrite, **not used by matching**, logged | tested behaviour; the logging is Jack's (§7.2) |
| `bounds.choices` | `Unlimited` for the maze; **every eligible choice** for Jack | Jack's decision (§8.2), value `[belief]` |
| `bounds.latency` | `None` for the maze; 3 000 ms per choice for Jack | Jack's decision (§8.3), value `[belief]` |

`[belief]` rows are parameters for the A/B to tune, not measured laws, and the A/B reports the values it
actually ran with (§12.2).

### 9.7 The track record — a code-counted record fed to the rewrite (Relates to #640)

In the research track's **swapped world** — one model, three units per arm (three training orders), held-out
mazes solved after twelve training mazes out of 120 — this block, together with the `CandidateOnColdStart`
tie rule, raised held-out solves from **59 to 93 of 120** (no memory: 44). That is the swapped world only.
In the **normal world** the two rewriters were **equal, 110 and 109** of 120 (no memory: 58), so the block
is not claimed to help unswapped; the swapped world is where the design is being tested. It is **counted by code, never by a model**, and it is
domain-parameterised: the mechanism knows no kinds and no domain words. Everything it says about a kind, an
ending or a lesson comes from the domain's `TrackRecordWording`; the renderer only substitutes counts into
those templates.

**What is counted.** One record per memory unit. It starts empty with the unit and is **never reset**: a
rewrite is fed the record, not shown a window of it. It is fed only by **training** attempts — the attempt
on each training maze, and the trial attempt of a candidate set. **Held-out evaluation attempts are never
counted.** The no-memory arm and the old-rewriter arm have none.

Input per attempt: its step records in order (one per choice, forced choices included), how it ended
(`goal` | `budget` | `no_option`), its moves, and the set number in use.

| counted | rule |
|---|---|
| per **kind** — the taken option's kind (`unexplored` / `one-way` / `beacon` / `goal` by the label the agent sees; missing or empty counts as `unexplored`) | `taken` +1 per step with that taken kind; `blocked` +1 if the step is failed; `next_failed` +1 if the step is **not** failed and the next step of the same attempt **is**; `near_end` +1 if the attempt ended `budget` or `no_option` and the step is one of its last two (`index >= steps - 2`; a one-step attempt counts that step) |
| per **lesson**, keyed by **exact lesson text** (not `when`, not the set number) | `used` +1 per standing source entry; `obeyed` +1 per such entry with `obeyed`; `attempts` +1 per attempt in which the lesson was obeyed at least once; `reached` +1 per such attempt that ended `goal` |
| per **attempt** | appended in order: `end`, `moves`, set number in use, step count |

`failed` means the walk to the option, or the final step through its exit, was **blocked** — any step result
other than a move or reaching the goal. **Running out of moves on the way is not `failed`.** A forced choice
has no sources, so it contributes to the kind tallies and to nothing in the lesson tallies.

**Order of feeding.** (1) the training maze's attempt ends → it is added (set number = the live set, `0` if
none); (2) the rewrite decision is made as before (skipped after a clean solve when a set is held) — the
attempt was added whether or not a rewrite follows; (3) if a rewrite happens, its message carries the record
**as it stands now**, so it includes the attempt just made and not the trial that has not been run yet; (4)
if a candidate set was written, its trial attempt is run and then added (set number = the candidate's); (5)
the adoption decision.

**The block.** Rendered by `TrackRecord::render`, appended to the rewrite **user** message after the memories
(§9.3 already reserved that slot). Kinds render by `taken` descending, ties in **first-seen** order, so a
fixed record does not reshuffle between rewrites. Lessons render in the **live set's** stored order — the
same order as the message's own "memories you held going in" block — and a lesson the record has never seen
renders a "no record yet" line rather than a row of zeros, which is the difference between *never applied*
and *applied and never obeyed*. Only the `In order:` list is cut, to the last `ends_shown` endings; **every
count is over all attempts.**

**The rewrite system prompt is replaced while a record is supplied.** The swap is keyed on the **input**: a
rewrite carrying a record sends the section-4 prompt; one carrying none sends the domain's ordinary rewrite
prompt, byte for byte. **For the tested configuration the caller supplies the record on every rewrite, the
first included** — the attempt is added to the record *before* the rewrite decision, so a unit's first
rewrite already carries one attempt and gets the new prompt (fixture example A is exactly that rewrite). The
no-record arm is therefore a *mechanism* guarantee, not a case the scored run exercised: a caller that has
counted nothing yet gets the old prompt. A domain that declares no track record (Jack's own) always sends its
own prompt, even when a block is supplied. Nothing else about the
call changes: the ladder, temperature 0.2, the reply parsing, the at-most-8 cut, the field-length cuts, the
skip rule, and both choice-time calls stand as they were. **The track record is shown only to the rewriter,
never at choice time.**

Both halves — the wording and the replaced system prompt — plus two real units' step records, the records
the run itself counted from them, and the blocks the research track's renderer produced, are vendored at
`conformance/fixtures/core/track-record-block.json`. Both real examples are replayed by a test that must
reproduce their counts and their blocks **character for character**.

### 9.8 Reasoning and review are two halves of one loop (note 34378 — Relates to #640)

The operator's direction (2026-11-21, to the research track, after the first swap test failed) is that
**reasoning and review are two parts of one thing**. "Review" here means the **memory rewriter** — the
per-attempt rewrite step that §9.3 and §9.7 describe. It does **not** mean Jack's completion check: the
stop gate, the criteria deriver and the judge are a separate mechanism, outside this loop, and nothing
below changes what they decide.

**What he asked, verbatim:**

> - "Well the memories it keeps in it's brain must be indeed general and not specific to the exact
>   case... are they ?"
> - "Well I thought these memories get revised every time to make them adopt to the world... also are we
>   using SAGE's DOs and DONTs functionality already?"
> - "Maybe there's a need of memory rewriter agent that has the bigger picture(memories context) to be
>   more precise"
> - "Yeah but I think we're getting more concentrated on beating this maze game rather than making
>   general approach for any type of task..."

(On the second sentence's DOs/DON'Ts question: the store's own facility is **not** in use — the mechanism
keeps its own lesson sets. The comparison is pinned on #640 and has not been run.)

**The review is the half that sees more than one attempt.** The old rewriter saw **one** attempt, the §9.3
input. The current one sees that same attempt **plus** the code-counted track record of **every** attempt so
far **in that scope** (§9.7): per kind of option, how often taken and how often the step failed; per lesson,
how often recalled, how often its directive was obeyed, and how those attempts ended. Its instruction says
the counts outrank what a name or description suggests.

**The single loop.** Neither half is measurable alone:

| step | what runs |
|---|---|
| 1. choose with lessons | the two choice-time calls (§9.2) — reasoning |
| 2. count by code | the track-record producer (§9.7) — it counts; no model does |
| 3. rewrite with the counts | the rewrite call, fed the record (§9.3 + §9.7) — review |
| 4. trial by choosing again | the candidate set on the same task (§9.5) — reasoning again |
| 5. adopt | code, on `outcome_rank` and the tie rule (§9.5) — never the model |

Why it is one loop rather than two ideas: the old arm had **both** halves and scored **59 of 120**;
giving the review half the record scored **93** — with strict adoption bundled, the two **not** separated
(§12.5.1). In the normal world the two rewriters were equal (110 and 109), so this is a swapped-world
finding and is not claimed to help unswapped.

**What is shared, and must stay shared:**

- **One lesson store** — the lessons the choice-time calls read are the same records the review rewrites.
  There is no "reasoning memory" and "review memory".
- **One trace** — reasoning produces the review's only evidence: which lessons were recalled at each
  choice, what the directive said, whether the decision obeyed it, what the step did. A choice-time call
  that leaves no such trace cannot be learned from (§10.1 makes every choice a journal event).
- **One adoption rule** — one comparator and one tie rule for every set, whichever half produced it
  (§9.5).
- **One journal** — the choice events and the counted record are one record read two ways, not two logs
  (§10).

**Never to be separated:**

| the invariant | what breaks without it |
|---|---|
| lesson **ids** stable between choice time and the record | a rewritten set whose entries cannot be matched to the choices that used them has no trace, so nothing can be blamed or dropped |
| the record kept **with the generation it describes** | a candidate's trial tallied against an older set reports the wrong lesson's outcome |
| the **same option kinds** at choice time and in the record | kinds are the join key between a step and a tally; a mismatch tallies nothing |
| **code counts, the model only reads** the counts | a model that counts can be persuaded by its own prose (§9.5, §9.7) |

**What is NOT shared: the prompts.** The three calls differ deliberately (§9.4) — the rewrite is the one
that thinks; the two choice-time calls are short and thinking-off.

**Already on main** — the parts this needs, each merged: the track-record producer and its renderer
(§9.7); the replaced rewrite prompt with the "counts outrank names" clause (§9.7); the token ladder
(§9.3); and trial and adoption with the cold-start tie rule (§9.5). What is missing is not mechanism but a
domain: a faithful maze driver, and a real Jack domain that feeds the loop.

**His two tests of whether the memory is doing its job, in his words:**

1. **Lessons are general, not specific to the exact case** — a lesson that only helps on the task that
   produced it has been memorised, not learned.
2. **Lessons are revised until they fit the world** — the rewrite is skipped after a clean solve within
   1.5× the known route when a live set exists, and runs after every attempt only when no live set
   exists; so a set is a generation under test rather than a record of one experience. (`TriggerPolicy`,
   `reasoning.rs`: the tested policy fires on a failure, on a **wasteful** success — more than 1.5× the
   route now known — or on **any** attempt while holding no lessons, and skips only a clean success with
   lessons held.)

Two further tests are the same requirement seen from the mechanism's side: nothing task-specific anywhere
in the mechanism, and the maze is only a quick check — the real proof is on Jack tasks (§12.5).

**DECIDED — the operator, 2026-11-22.** His phrase was "the bigger picture (memories context)". As built,
the reviewer sees **one scope**: that choice's lesson set (at most 8) and that scope's record. Nothing
wider exists in the research agent either. His decision, in his own words (issue 640 note 34704):

> keep it narrow for the test, but also build the wider view and add it as a separate test to compare

So the maze run uses the **narrow view** — one scope, the code-counted record of every attempt in that
unit — **unchanged**; nothing in the driver or the protocol changes. The **wider view** (memory beyond the
one scope: related lessons in other scopes, the history of earlier generations and why they were
rejected, the session's wider memory) is a **separate arm with its own frozen rules, compared against the
narrow one, not folded into it**, and is designed after the research track's wider-view result is in — so
its design starts from a measured result rather than a guess. It does **not delay the first run**: the
narrow run goes first (driver cleared, protocol frozen, smoke unit, scored run).

---

## 10. Counters and trace

Draft-1 §7, extended by amendment 5.1 and by note 33603's requirement that counters be recorded
**per lesson**, not only as task totals — because that is what `#570` (node-local recall outcome
feedback) would later consume to let a lesson that hurts sink.

### 10.1 Every choice is a journal event

Note 33599: *"Every choice is a journal event: options offered, lessons matched, directives, what the
check dropped, the pick."* The graph journal is append-only (`crates/jack-graph/src/lib.rs:369`,
`apply`), so a choice record is an ordinary event and replay reproduces it.

| scope | recorded |
|---|---|
| **choice** | `domain`; options offered (label, kind, `description`, `match_text`); generation used; lessons matched with similarity and stored rank; the pre-filter's decision; every directive issued; every directive **dropped, with the check that dropped it**; every option **removed, with the lesson id that removed it**; the pick; **`source`** (`Code(Completed|LastRemaining)` / `DecisionCall` / `DomainDefault`); `abstained` + reason; wall clock; calls; **prompt and output tokens separately** (S6) |
| **lesson** | matched, directive issued, dropped-by-check, followed, overridden, and the **task outcome** |
| **task** |`domain`; eligible choices; choices consulted; **abstentions with reason and their SHARE** (M6); rewrites (one per failed task); model calls; **prompt tokens, output tokens**; wall clock |
| **generation** | gen number, trials, adoption decision (`adopted` / `rejected-stale` / `rejected-untrialled` / `rejected-lost`), score as **`{successes, tasks}`** so the rate is recoverable, tasks-live (whether the minimum sample was reached), which failure prompted it |

### 10.2 Emitting it

Follow the pattern the planner already uses: **one `debug::log` line plus one observer event per
committed inference**, emitted **before** the call so an agent that hangs or is killed is still visible
(`crates/jack-core/src/agent.rs:5247`; the observer methods at `agent.rs:431` / `:444`). The reasoning
agent gets the same shape — `reasoning_choice`, `reasoning_directive`, `reasoning_rewrite` — added to
`TurnObserver` with default no-op bodies, so an existing observer compiles unchanged.

### 10.3 What the counters must show

Every decision shows **which lessons were recalled, which directives were issued, dropped, followed** —
that is the acceptance item, not a diagnostic nicety. If a run cannot answer "which lesson pushed this
pick", the rewrite input (§9.3) does not exist and A.10 is unsatisfiable.

---

## 11. The growth path, and v1's choice point

### 11.1 v1's choice point — decided on evidence

The planner split over PARTS is the **weakest** fit for what was proven (note 33599). Three facts
decide it:

1. What was scored is a choice among **ALTERNATIVES** with consequences. "That the gain transfers to
   parts is not shown anywhere" (note 33599, closing line).
2. Jack's split trigger is `>1 running` **or** `stalled > 0` (`planner.rs:562-563`), and `TodoWrite` is
   today's only production writer of `running` (`planner.rs:489-490`) — so in practice a run is
   usually a serial chain and the split rarely branches.
3. The **only** surface in Jack that already has code-enumerated alternatives with closed kinds and real
   consequences is the **code-created alternative sets**: the recovery ladder (retry / narrow / change
   approach / stop), stagnation (continue / change), done-or-continue, agent type.

**Jack's own datum points the same way, and it is the only one available to this page.** Jack's plain
thinking-off arm on Terminal-Bench was **falsified here: 8 vs 14 passes** (#592 ledger, quoted at note
33586 §8 row F and note 33588 §8). That is the same finding as the research's phase-0 spike — *thinking
off with nothing to replace the thinking loses* — and it says the replacement must exist before the
default flips (§11.3).

**What this page cannot see, stated as a gap.** The per-task failure classification for #592 — how many
failures were timeouts, budget exhaustion, or wrong answers — is **not in the notes pasted on this
issue**, and no log is in this tree. So this page does **not** claim a failure distribution and does
**not** let one choose the choice point. It records the gap as work: **mining Jack's own failed runs**
("which decision preceded the failure") is the **confirmation** step that selects the A/B's task list
(§12.2), and whichever alternative set those failures actually cluster on is the set v1 should arm
first. Until that mining exists, the choice below rests on the three facts above, not on a
distribution.

`[belief]` — that the reasoning agent converts failures at those choice points is **not** measured, and
it is the hypothesis the A/B in §12 exists to test.

**So v1 arms the agent at code-created ALTERNATIVE sets only.** This is the faithful first target: the
options are enumerated by code, their kinds are known, and a wrong one has a real consequence — the
three properties the experiment's result actually depends on (note 33599's row 1).

**PARTS ranking is specified (§3.4) but NOT armed in v1.** It sits behind its own switch,
`JACK_REASONING_AGENT_PARTS`, default off, because it is unmeasured and because arming it would confound
the A/B: a single flag that changed both would make the effect unattributable.

`[belief]` The mining of Jack's own failed runs — "which decision preceded the failure" — is named as
the **confirmation** step that selects the A/B's task list (§12.2), not as the evidence for this
choice. It is not available to this page (the logs are not in the tree).

**STATUS — 2026-11-22 (corrected): the base rate of the choice named above is NOT MEASURED, and its
producer is paused.** Recorded here because everything below assumed this target would carry the
comparison.

1. **Not measured — and an earlier count of it was wrong.** An earlier version of this block stated
   that the stop gate refused an unproven end of turn in 2 of 240 trials. That figure read a counter
   which does **not** record refusals: it counts a different event entirely, and zero is its normal
   value. The refusal count itself is **recorded nowhere** — it is a local of the turn loop and never
   reaches the result line — so **how often this choice arises is unknown in every arm**, rather than
   known to be low. An earlier "the check was never asked" reading does not survive either: the
   `verified` key is written by only one of several terminal emitters, and a run stopped from outside
   ends through one that omits it, so an absent key cannot be read as intent. The definition stays
   **merged and unarmed**, and the producer stays **paused** until the stop gate's own decisions are
   recorded in the result line — evaluations, refusals handed back, the verdict per evaluation, the
   ending and why, and an explicit "the gate did not decide" marker rather than an omitted key — and
   **one measuring pass** has run on that instrumented build.
2. **Next candidate under evaluation: the choice after a failed command.** Volume is the reason
   (tens per task, against a few for planner splits) and it has a step-level failure signal code can
   compute. It is gated by five counts and four thresholds **fixed in advance** so they cannot be
   read to taste: the median trial has at least **10** failure choices; at least **three** kinds each
   exceed **10%**; the repeat-failure rate differs between the best and worst kind by at least
   **15 points**; and failed trials spend at least **twice** the share of steps in failure streaks
   that passed trials do. Proceed only if **all four** hold.
3. **If they miss**, the finding is that this mechanism has **no fitting choice point on this
   benchmark**, and the completion check is examined instead. One observation there does stand: a
   done the judge **accepted** on a task the benchmark **failed** was seen in **2 of 34** frames of a
   **partial** run. Nothing else from that table survives — the rest of it turned on the same
   absent-key and refusal reading corrected in point 1, so the failure split is **not** quoted here.

### 11.2 Then, the same mechanism, not four integrations

| later choice point | Jack surface today | why it is the same mechanism |
|---|---|---|
| recovery rung | the prompt-too-long / degenerate recovery ladders | code-created ALTERNATIVE set |
| stagnation | `Stagnation` (`planner.rs:651`) | code-created ALTERNATIVE set (continue / change) |
| done or continue | the #600 done-check (`verify.rs:140`) | code-created ALTERNATIVE set |
| agent type | `crates/jack-core/src/agents.rs` | code-created ALTERNATIVE set |

**End state:** every deliberate choice in Jack goes through this agent, and model thinking is off by
default. That is the thesis; it is **not** proven (§11.3).

### 11.3 The datum that says this must land first

Jack's own result: plain thinking-off on Terminal-Bench was **falsified here — 8 vs 14 passes** (#592
ledger, note 33586). That is the same finding as the research's phase-0 spike: *thinking off with
nothing to replace the thinking loses*. This component is the replacement. So "turn thinking off by
default" is the **last** step, not the first, and the only thing that may justify it is the A/B in §12
plus the follow-up arm.

---

## 12. Point 6 — the A/B, and what "off" must prove

### 12.1 Where 40+ branching tasks come from

**Terminal-Bench will not do**: the planner split fires **0 times** on linear TB tasks (note 33592), and
a task set on which the agent is never invoked measures nothing.

**The set:** 40+ tasks **on which a code-created alternative set arises at least once with the switch
off**. That condition is directly selectable from the journal — instrument a switch-off survey, keep
every task that recorded a code-created alternative set, and stop at 40+. Because v1's choice point *is*
the code-created set (§11.1), the selection predicate and the arming predicate are the same thing, which
is what makes the set well defined rather than aspirational.

`[belief]` Where those tasks come from concretely is the research track's and the operator's call, and
the candidate sources are: Jack's own failed runs from #592's ledger (each failure is a task the
alternative sets actually fired on), and the maze reproduction bundle, which is a task set by
construction. The maze reproduction (§12.4) is the **instrument check** that comes first regardless.

### 12.2 Design — TWO sets, a training phase, and the before-training arm (M7, S7)

**M7's correction: without a training phase the A/B measures nothing.** Flag on with no lessons makes
**zero** calls (§6.3, §13.2), so an on-arm run straight against a fresh store is byte-identical to the
off arm by construction — it is not an experiment, it is a no-op with two names. The design therefore
has three phases and two **fixed, disjoint, pre-registered** task lists:

| phase | set | writing? | what it measures |
|---|---|---|---|
| **P1 before training** | held-out | **off** | the on-arm with **no lessons**: **zero agent calls (exact)**, solve rate **within noise** of the off arm — the *proof that off = on when there is nothing to learn* |
| **P2 training** | training (replayable, §9.5) | **on** | the run where rewrites happen and generations accumulate; the held-out set is evaluated **at least twice mid-training** |
| **P3 evaluated** | held-out | **off** | the on-arm **with** the trained generations — the measurement |

- **P1's check is two-part, because runs are stochastic (corrected).** An earlier draft said P1 "must
  equal the off arm", which no stochastic run can satisfy. The claim splits into what is exact and what
  is statistical: **(a) zero agent calls in P1 — exact, asserted, non-zero is a bug**; and **(b) solve
  rate within noise of the off arm — a tolerance, pre-registered, not equality**. (a) is the real
  guard: if anything calls or writes in P1, **P3 is uninterpretable** — stop.
- **P2 is sized and checkpointed (this was missing).** Training is **12 mazes/tasks** in the
  reproduction (§12.4) and **`TRAINING_TASKS = 40` (`[belief]`) for the Jack A/B**, with the held-out
  set evaluated **at least twice during training** — not only at the end. The reason is measured: the
  reference's score **peaked at 6 of 12** and did not improve after, so a single end-of-training
  evaluation would report a number that may be past the peak in either direction.
- **The two lists are disjoint and fixed before the run**, and **never used for tuning** (the record's
  own discipline: fixed and hashed before the run, §4.7). A held-out task that also trained would
  report the training set's own improvement.
- **Two runs per task**, paired per task, in **P3**; P1 is a single paired run per task (it has a
  binary expected outcome, equal).
- **The main model's thinking setting is pinned identically in both arms (S7)** — `JACK_THINKING` fixed
  in advance and hashed with the gates. The agent's own sub-calls are thinking-off regardless (§9).
- **Two arms: flag off and flag on. Nothing else differs** — same model, same env, same lists, same
  thinking setting.
- **Gates: solve rate at least +5 points; wall-clock regression at most 15%.**
- Solve rate is the primary; wall clock is the veto — a gain that costs more than 15% of the run is not
  shippable when Jack's tasks already end on the time limit (§8.3).
- **The reported share that proves the agent ran:** of the held-out choices, **what share received any
  directive**, and **what share of eligible choices was consulted at all** (§8.2). Both are reported in
  P1 and P3. In P1 they must be **zero**; in P3 a run where they are near zero is **inconclusive**, not
  negative (M6's abstain gate, §8.3).
- **Eval runs never write** (A.9) — P1 and P3 are eval; only P2 writes. And the store is asserted empty
  at the start of a unit (B).

### 12.3 The follow-up arms — the real question for Jack

**Not v1**, and named here so it cannot be quietly dropped: **thinking-off + memory vs thinking-on
without memory**, on solve rate, wall clock, **and tokens**.

The record is explicit that this was never run (§7: "The final run had no thinking-on arm"; "That it is
cheaper than thinking … the comparison with thinking-on was not made"), and note 33586 makes it the real
question for Jack. The memory arm used ~5× the tokens of the thinking-off control, so "cheaper than
thinking" is unproven even in the maze. v1 must land first because a comparison against thinking-on is
meaningless until the memory arm is demonstrated to beat its own no-memory control **in Jack**.

### 12.4 The maze reproduction — the instrument check, not the A/B

This is acceptance point 3 and it comes **before any Jack A/B**. The research track supplies, built off
the laptop: maze data as JSON (120 held-out + 108 training mazes with the unit layout), a text protocol
(reset / step / what is sensed / budget / how options, kinds and descriptions are derived / route cost),
an environment-only reference process speaking JSON lines, a results format, an analysis script, and
their per-maze outcomes for both arms (note 33595; bundle sha256 `b230446d…`, 228 mazes, 1 548 reference
attempts).

**Interface consequence:** the component under test needs only **options in, pick out**, plus its own
matching, directives, checks, rewrite, trial and adoption — the `options` reply **is** the interface
defined in §2.2. The bundled environment is the only part that runs, and it is the environment, not the
agent.

**S8 — the exact model, and the maze domain's overrides as DOMAIN PARAMETERS, not special cases.**
The model is **DeepSeek-V4.1-Flash**, thinking off. Everything the maze needs that the Jack domains do
not is a value in its `DomainSpec` (§2.4):

| `DomainSpec` field | maze domain's value | Jack domains |
|---|---|---|
| `kinds` | `unexplored / one-way / beacon / goal` | the alternative set's members (§3.2) |
| `prompts` | the maze wording **verbatim** | the Jack wording (§9) |
| `match_text` | `"an option leads " + <what is sensed>` | the situation, target dropped (§7.5) |
| `outcome_rank` | completed (fewer steps) > out of budget > stuck | completed > stopped-unproven > stalled-out > stuck > out of budget (`done-or-continue`) |
| `bounds.choices` | **Unlimited** | every eligible choice |
| `bounds.latency` | **None** | 3 000 ms per choice |
| rewrite trigger | **three cases, all supplied by the driver**: (1) the attempt **failed**; (2) it took **> 1.5× the known route**; (3) **any attempt taken while no live lesson set exists** — the **cold-start trigger**, which fires whatever the attempt's outcome | task-end failure only (F1–F4) |
| `completing_kind` | `goal` (the exit tile) | `None` for done-or-continue (S1) |
| `when_no_directive` | **`DecisionCall`** — the short call with `(none)` as the instructions, which **is** the tested control arm (N1) | **`TodaysPath`** (§8.1) |
| `adoptions_per_phase` | **`Unlimited`** — the reproduction is not capped | `ADOPTIONS_PER_PHASE = 3` (§6.3) |
| `end_of_phase_revert` | **`false`** — **no end-of-phase revert** | `true` (§6.3) |

**The 1.5× wasteful trigger is the driver's**, and that is the correct placement under M1: the agent
cannot compute "the route now known", so the maze driver — which can — supplies the trigger as an
input, the same way it supplies the options. No special case in the agent.

**Pass rule, concretely:** same model as the experiment (**DeepSeek-V4.1-Flash, thinking off**),
**size 13 only**, **40 held-out mazes**, **2–3 replicates**, **12 training mazes**, checkpoints at **6
and 12**. Expected: no-memory ≈48%, memory before training ≈ equal, memory after training ≈90%.
**Pass = at least +20 points, with before-training within 10 points of control.**

**If Jack's implementation cannot reproduce that, the port is wrong and nothing else is measured.**

### 12.5 The Jack-task comparison — the test that matters, pre-registered (Relates to #640)

> **STATUS — 2026-11-22 (corrected): NOT SCHEDULED.** The base rate of the choice point this section
> is built on is **NOT MEASURED** — an earlier count read a counter that does not record refusals, so
> nothing is known about how often the choice arises. **No arm of this section will run** until the
> stop gate's decisions are recorded in the result line and one measuring pass has run on that
> instrumented build, so the section is kept as the merged, unarmed definition. See the STATUS block
> in §11.1 for the correction, the next candidate under evaluation, and what is examined if that
> candidate misses. Everything below is **unchanged and unamended**.

**The operator's standing condition, stated first because everything below is subordinate to it:** a
maze-only gain counts as a **FAILURE**. §12.4 above is an **instrument check** — it shows Jack runs the
same agent the research track ran, and it says nothing about Jack tasks (note 34203 says so itself, in
terms: *"Passing all three layers shows Jack runs the maze agent as the research agent does. It says
nothing about Jack tasks."*). This section is the comparison the operator is actually waiting for, and
it is specified now so it can be **pre-registered and hashed before any arm runs**.

The research result it follows, from note 34158 — solved of 120 held-out mazes, 40 held-out by 3 training
orders, size 13:

| world | no memory | old rewriter (tie adopts) | new rewriter |
|---|---|---|---|
| swapped (labels lie) | 44 | 59 | **93** |
| normal | 58 | 110 | 109 |

New vs none: **+0.408, CI [+0.250, +0.567]**. New vs old: **+0.283, CI [+0.183, +0.392]**. Normal world,
no harm: −0.008, CI [−0.083, +0.058]. Tokens per held-out maze: old 50.4k, new 47.3k (swapped) / 42.2k
(normal) — **no extra cost**.

#### 12.5.1 The four arms, defined as configurations

The arms are **configurations of the shipped binary**, not branches of code. Nothing in arm (b), (c) or
(d) may exist only in the harness.

| arm | `JACK_REASONING_AGENT` | rewrite input | `TieRule` | `done-or-continue` policy | what it tests |
|---|---|---|---|---|---|
| **(a) plain Jack** | **off** | — | — | the model's own choice | the control; also the byte-identity case of §13.2 |
| **(b) old rewriter** | on | §9.3's normal rewrite message | `Candidate` (§9.5, the default) | the model's own choice, lessons supplied | memory with no track record |
| **(c) new rewriter** | on | §9.7's code-counted track record appended | `CandidateOnColdStart` (§9.5) | the model's own choice, lessons supplied | memory **+** strict adoption |
| **(d) fixed rule** | **off** | — | — | **`continue` while any criterion is unproven — code, not a model call** | whether the lessons add anything the trivial rule does not already do |

**Arm (d) is a control, and it is the arm that decides this section.** It carries **no lessons** and
makes **no model call** at the choice point: `done-or-continue`'s failure mode is one thing —
declaring done too early — and the trivial fixed policy against it, *never declare done while a
criterion is unproven*, is a few lines of code that need no store, no track record and no adoption
rule. If a rule of that shape reproduces the learning arms' gain, the lessons are **not** what did the
work and §12.5's claim reduces to a code change. That is a live falsification of this section, so the
rule is **priced as an arm** rather than answered in prose. It is grouped with the controls (a), not
with the memory arms (b) and (c), and §12.5.4's decision rule treats it that way.

**Arm (d)'s own cost is real and is reported, not netted out.** A policy that never declares done while
a criterion is unproven also never declares done *at all* on a task whose criterion it cannot prove, so
arm (d)'s losses concentrate in `ceiling`/budget exhaustion rather than `declared_done` — the two facts
§12.5.5's H3 keeps apart. Its pass rate is therefore the fixed rule's **honest price**, and a (c) win
over (d) is what a lesson has to buy to be worth its tokens.

**The honest limit, which must be printed wherever these results are reported.** Parts (1) and (2) of arm
(c) were **bundled in one arm** in the research run, so *which part did the work is unknown* (note 34158
says this explicitly: *"one arm bundles both parts, so which part did the work is unknown"*). The maze's
own two arms therefore cannot attribute the gain, and neither can this one. A **fifth arm** — track
record with `Candidate`, or strict adoption without the record — is the only thing that separates them,
and it is named here as the follow-up rather than smuggled into v1's claim. It is **not** arm (d): (d)
asks whether *any* of the memory arms beats a trivial code rule, which is a different and prior question,
and it is the one that can void this section rather than merely refine it.

`[belief]` The maze's swapped world is the analogue of a *misleading* environment, and Jack's real
environment — a repo, a test suite, a compiler — is not swapped. That matters for the expectation and is
why §12.5.2 does not assume the +0.408 port.

#### 12.5.2 The task set, selected without peeking at outcomes

**Corpus:** Terminal-Bench 2. **Predicate:** the task must record **at least one code-created
`done-or-continue` alternative set** (§11.1's v1 choice point, the set named in §3.2) **with the flag
off**. That is §12.1's predicate narrowed to a single, named domain, and the reason it is legitimate is
the reason §12.1 gives: selection is on **the presence of the choice event**, which is directly
selectable from the journal, and **never on whether the task passed**.

**Why `done-or-continue` and not "any alternative set".** It is the set §11.1 identifies as v1's target,
it has three closed members (`declare-done` / `continue` / `investigate-more`, §3.2), and its failure
consequence is the one the operator names repeatedly: declaring done too early. Widening the predicate to
any alternative set would mix four domains' lessons in one arm and make the result unattributable.

**Procedure — the survey comes first.**

1. **Switch-off survey.** Run the corpus once with `JACK_REASONING_AGENT` off, recording only the journal.
   Keep every task that fired a `done-or-continue` set at least once. This is a **cost**, not a free
   step: it is one additional full pass over the corpus before any arm runs (§12.5.6 counts it).
2. **Fix the list.** The selected task ids, their order of presentation, and the list's **sha256** are
   committed **before** any scored run. A task added after this point invalidates the run.
3. **Freeze alongside it:** the model, the thinking setting (`JACK_THINKING`, pinned identically in every
   arm, per S7), the harness commit, and the two lists' hashes.

**The selection effect, stated rather than hidden.** Tasks that reach a stall or a done point are
**disproportionately the long or already-failing ones** — a task that solves cleanly never asks the
question. So the selected set is **biased toward tasks that are hard for Jack today**, which is exactly
where a gain would be welcome *and* exactly the population where a harm-free result is least assured.
Two consequences: (i) the arms' absolute pass rates on this set will be **lower than on the full 89** and
must never be compared to the §592 full-89 figures; (ii) a null result here does not mean the agent is
useless on the tasks that never branch.

**Runs per task and model order.** **Two runs per task per arm**, per §12.2. **DeepSeek V4.1 Flash
first**; **Qwen3.6 after** — the Qwen cell is a **second cell, not a repeat**, and its result may not be
extrapolated from Flash's. Runs are **not seeded** (note 34204: *"sampling beyond temperature is the
server default and runs are NOT seeded, so two runs of one unit differ"*), so two runs per task is a
variance estimate, not a repeat of an identical draw.

#### 12.5.3 Training tasks are disjoint from scored tasks

Lessons must be learned on tasks the scored set never sees, or the measurement is the training set's own
improvement (§12.2 makes the same point for the maze).

- **The training set:** `TRAINING_TASKS = 40` (`[belief]`, inherited from §12.2 and held identical), drawn
  from the same corpus, **disjoint by task id** from the scored list. The two lists' disjointness is
  asserted mechanically and the assertion is part of the pinned pre-registration.
- **Fixed in advance:** the training set's **size**, its **order** (the order matters — §9.7's record is
  order-dependent and never reset), and **per-task wall clock**, all hashed before the run.
- **Replayability is a precondition, not a hope.** §6.3 is explicit: *v1 learns only where tasks replay*,
  and an untrialled candidate is never adopted. So the training set is chosen to be replayable **by
  construction** — no live endpoints, no shared mutable repo, a time limit that reproduces. A training
  task that turns out **not** to replay is **counted and reported** (`rejected-untrialled`, the pointer
  does not move, §6.3) — never silently dropped, because a silent drop changes the denominator.
- **Phases:** reuse §12.2's names rather than inventing a parallel vocabulary. **P1** (held-out, flag off,
  no lessons) must show **zero agent calls — exact, asserted**; a run with non-zero calls in P1 makes P3
  uninterpretable and stops the experiment. **P2** is training (writes; the held-out set evaluated **at
  least twice mid-training**, because the reference's score peaked mid-training and did not improve
  after — §6.3). **P3** is the scored evaluation.

#### 12.5.4 Measures, and a decision rule with a MEASURED noise floor

**Primary:** **pass rate over `reward_valid` runs, paired per task.** An invalid trial is not a pass; it
is reported separately, and a cell whose invalidity differs between arms is reported on both denominators
(the discipline note 33699 established for the full-89 ledger).

**Secondary:** **turns**; **the share of runs ending `verified`**; and **rewrites adopted versus refused**
(the churn measure §6.3's caps exist to bound). Note that "ended verified" and "passed" are **different
facts** and the difference is where this error is imposed: `declared_done` (Jack ended and the graded check
failed) is distinct from `ceiling` (the trial's wall clock expired) — those two are the harness's to
report, not Jack's (timeout-detection §10.3).

**The watch list — four secondary measures, recorded and reported, never decisive.** Each is chosen
because it can show the mechanism degenerating *without* changing the pass rate, which is where a
one-number decision rule is blind. None of them may be promoted to a STOP after the data arrives; they
are named now so a bad reading cannot be quietly omitted later.

- **Degeneration of the lesson set:** the **share of final lesson sets containing ONLY "avoid
  declare-done / prefer continue"**. This is the **direct measure** of whether the rewriter learned the
  same content arm (d) hard-codes, and it is the mechanism-side counterpart of the pass-rate contrast
  (c) vs (d). Report it per phase, and report the **count of sets**, not just the share — 3 of 3 is not
  a rate. A high share with a (c)-over-(d) null is the sharpest possible statement of the confound; a
  high share with (c) beating (d) says the fixed rule's *content* is not sufficient without the lesson
  machinery around it.
- **Conditioning on the asked-count or the budget:** **whether any adopted lesson conditions on the
  asked-count or the budget** (§11.1's other choice inputs). A lesson that says *"after three questions,
  continue"* is a different object from *"avoid declare-done"*, and only the first is the adaptive
  behaviour §12.5 is trying to demonstrate. Report the adopted lessons' **conditioning variables**
  verbatim — a lesson with no condition is arm (d) in a lesson's clothing.
- **Cost against plain Jack:** **tokens per task** and the **out-of-budget count**, against arm (a).
  H6 (§12.5.5) carries the telemetry caveat — until the counters are fixed this row is **unavailable, not
  zero** — so record it opportunistically and say so, rather than reporting a fabricated zero.
- **The error rate itself:** **how often `declare-done` is taken while unproven**, measured **before and
  after** (P1 versus P3, and across the scored arms). This is the proximate behaviour the mechanism
  claims to change; a pass-rate gain with **no** movement in this rate is either a different mechanism or
  a coincidence, and either way it must be said out loud. Arms (d) and (c) should **both** drive it down;
  the interesting question is which drives it further, and at what `ceiling` cost.

**The noise floor — §12.2's gate is inside it, and this is the correction this section exists to make.**
§12.2 currently sets *"solve rate at least +5 points"*. With **n tasks × r runs**, the per-task difference
`d = (k_b − k_a)/r` has, at worst case `p_a = p_b = 0.5`,

> `var(d) = [p_a(1−p_a) + p_b(1−p_b)]/r = 0.5/r`, so `sd(mean) = sqrt(0.5/(r·n))`

and the 95% normal-approximation half-width is `1.96·sd(mean)`. The minimum effect detectable at 80%
power (that is, with the interval's lower bound above zero) is `(1.96 + 0.8416)·sd(mean)`. Both are
closed-form; no simulation is needed to check the table:

**A fourth arm makes the family three contrasts, not one.** Requiring arm (c) to beat (a), (b) **and**
(d) is three pairwise comparisons, and three 95% intervals each miss a true zero 5% of the time, so
judging all three at 95% and reporting any that clears inflates the family-wise false-positive rate to
`1 − 0.95³ = 0.1426` — ~14%, not 5%. There are only two honest ways to handle that: raise the per-contrast
level so the family is 5%, or state the family and its error rate plainly. **The pre-registration takes
the correction**, Bonferroni over a fixed family of three: per-contrast two-sided level
`α = 0.05/3 = 0.01667`, i.e. `z = 2.3940` in place of 1.96, so the half-width is `2.3940·sd(mean)` and
the 80%-power MDE is `(2.3940 + 0.8416)·sd(mean) = 3.2356·sd(mean)` — about **16% larger** than the
single-contrast `2.8016·sd(mean)`. That is the price of asking three questions of the same data, and it is
paid in the table rather than discovered after the fact:

| tasks `n` | runs `r` | 95% half-width (1 contrast) | MDE at 80% (1 contrast) | **half-width, family of 3** | **MDE at 80%, family of 3** | power for a true **+0.15**, family of 3 |
|---|---|---|---|---|---|---|
| 40 | 2 | ±0.155 | 0.221 | **±0.189** | **0.256** | **0.31** |
| 40 | 4 | ±0.110 | 0.157 | ±0.134 | 0.181 | 0.61 |
| 60 | 2 | ±0.127 | 0.181 | ±0.155 | 0.209 | 0.47 |
| 80 | 2 | ±0.110 | 0.157 | ±0.134 | 0.181 | 0.61 |
| 89 | 2 | ±0.104 | 0.148 | ±0.127 | 0.171 | 0.67 |

Reading it honestly: **at 40 tasks × 2 runs a +5 point gain is indistinguishable from noise** — the
interval is ±15.5 points wide before any effect is even considered, and ±18.9 points once the family of
three is paid for. A **+15 point** gate, which is the form the research track froze for the maze (note
34162 §7: *"a contrast holds at >= +0.15 with its 95% interval above 0"*), has only **48% power** at that
size on a single contrast and **31% power** across the family, so it would fail to detect a real win about
two times in three. Only the maze's own **+0.408** effect size is comfortably detectable at 40×2. The
fourth arm buys a falsification test with power the design did not previously spend; it does **not** buy
any power to detect a small effect, and the two must not be confused.

**The decision rule, pre-registered, in the frozen form. It takes TWO contrasts, not one.**

> A contrast **holds** when it is **at least +0.15**, its interval is **above zero at the family-adjusted
> level** (`α = 0.01667`, `z = 2.3940`, Bonferroni over the fixed family of three), paired per task over
> the pinned list, **10 000 draws**, seed fixed before the run.
>
> **The claim of this section requires BOTH: (c) new rewriter must beat (a) plain Jack AND (c) must beat
> (d) fixed rule.** (c) vs (b) is the third member of the family and is **reported**, but it is not the
> gate — the shipped default is (a), and the falsification question is (d).
>
> **Beating (a) alone is insufficient and does not carry the section.** Arm (d) needs no store, no track
> record and no model call, so a (c)-over-(a) win that (d) matches is a win for **a code rule**, not for
> memory. This rule is written to make that outcome a **pre-registered failure**, not a prose apology
> discovered in the results.

**The named outcome, and what it means.** If (c) beats (a) but does **not** beat (d), the result is
**`GAIN-IS-THE-FIXED-RULE`**: the lessons are not shown to add anything, the mechanism's v1 claim is
**not** established, and the honest write-up is that a trivial `continue`-while-unproven policy captures
the effect. That outcome is **informative and is not a bug in the experiment** — it is the falsification
this arm exists to make possible. The follow-up then changes: ship the fixed rule (it is cheaper, has no
training set and no adoption risk), and treat the lessons as unproven until a task domain exists where the
fixed rule does not already win. Symmetrically, if (d) itself is **below** (a) beyond the floor, the fixed
rule is **harmful** on this population — over-running the budget on tasks whose criterion is genuinely
provable only by declaring done — and that is reported as its own finding; it does not rescue or sink (c).

and, because the table above shows 40×2 cannot make that rule callable, **the sample size is stated with
it**: to give the rule 80% power **per contrast** (the family makes it stricter, not looser), the scored
set needs **≈116 paired tasks at r=2** — of which 89 is the round number the maze used and gives 67% — or
**≈58 tasks at r=4**, or **≈65 at r=2 with the gate raised to +0.20** (89 tasks at that gate gives 92%).
The pre-registration picks one and **may not move it after seeing data**. This is a decision for the
operator before the freeze; it is written as a choice because the honest answer at 40×2 is *"this design
cannot prove a 5-point gain, and can only prove a ~26-point one"*.

`[belief]` The table's worst case assumes a **common p and no per-task heterogeneity**. Real per-task
effect sizes vary — a lesson can help one task and hurt another — which **widens** the interval and
therefore makes the design **less** powerful than the table says, never more. Two runs of the same task
are also correlated through the task, which the paired analysis absorbs; the `sqrt(0.5/(r·n))` form is
deliberately the conservative one. The three contrasts are also **dependent** — they share arm (c)'s
draws — so Bonferroni is **conservative** here relative to the true family-wise rate; that direction is
chosen on purpose, because the error this section most needs to avoid is declaring a fixed-rule win to be
a memory win.

#### 12.5.5 Harm: what stops the rollout, and what only gets reported

| # | finding | disposition |
|---|---|---|
| H1 | pass rate in **either memory arm (b) or (c)** **below plain Jack beyond the noise floor** of §12.5.4 | **STOP.** The rollout does not proceed, whatever the point estimate. Arm (d) is a control and is **not** covered by H1 — its own pass rate is a finding, not a veto |
| H2 | wall-clock regression beyond **15%** (§12.2's veto — Jack's tasks already end on the time limit) | **STOP** |
| H3 | **a rise in `ceiling` endings** — the trial's wall clock expiring — attributable to the agent | **STOP.** This is #645's principle applied to this change: a fix must not convert a wrong `declared_done` into a timeout (timeout-detection §10.3). A done-check that starts stalling is a regression wearing a correctness costume |
| H4 | **adoption churn** — adopted generations swinging, the failure pattern §6.3's `ADOPTIONS_PER_PHASE` cap exists to bound | **STOP** if churn exceeds the cap's intent; otherwise report |
| H5 | **P1 is non-zero-calls**, or the store is not empty at a unit's start | **STOP, immediately** — the experiment, not the idea, is broken (§12.5.3) |
| H6 | tokens per task **up** materially (the maze saw no cost; a Jack rise is new information) | **REPORT**, with the caveat below |
| H7 | turns up, or the `verified` share down, with pass rate flat | **REPORT** — a harness that works harder for the same result is a real finding |

**The H6 caveat is a reporting defect in Jack that must be fixed before this A/B can price itself.**
Note 32189 measured Jack's token counters as **all zero on every trial** —
`usage.input_tokens`, `.output_tokens`, `.cache_read_input_tokens`, `.cache_creation_input_tokens`,
`duration_api_ms: 0`, `total_cost_usd: null` — while `num_turns` and `duration_ms` are correct. So today
Jack reports **no token telemetry at all**. Until that is fixed, this A/B can report **turns and wall
clock only**, and its token row is **unavailable, not zero**. The maze's "no extra cost" claim (note
34158) cannot be assumed to transfer precisely because Jack cannot yet measure it.

#### 12.5.6 Cost, derived

Per §12.5.2 and §12.5.3, with `n` scored tasks, `r = 2` runs, **4 arms**, `TRAINING_TASKS = 40`:

| block | runs | note |
|---|---|---|
| switch-off survey (selects the set) | **1 × corpus** (89) | one full pass, flag off |
| P1 (held-out, flag off, no lessons) | `n × 1` | exact zero agent calls |
| P2 (training, writes) | `40 × generations` | ≤ `ADOPTIONS_PER_PHASE` 3 adopted, but every training task runs |
| P3 (scored) | **`4 × n × r`** | the measurement |

At `n = 40, r = 2`: **320 scored runs**, plus 40 P1, plus 40 survey, plus P2. At the §12.5.4 alternative
`r = 4`: **640 scored runs**. Arm (d) is a propagated control, not a free one: it spends a **full scored
cell** (80 runs at 40×2) to answer a question that prose cannot, and at 40×2 that is what makes the scored
block grow from 240.

**Wall clock** uses the per-task figures note 32189 measured on the current binary — **280, 369 and
445 s** for three real trials, i.e. **~350 s mean at 30–55 turns**. 320 runs ≈ **31 wall-hours serial**
(`320 × ~350 s ≈ 112 000 s`); concurrency divides that, and §12.2's rule applies: **not concurrently with
another run on the same gateway model**, which the maze protocol also requires (note 34204) because
contention disturbs both readings. Re-runs for `reward_valid = false` are additional and are budgeted at
the observed invalidity rate (note 33699's original run lost 19 of 89 cells to invalidity — **21%**, a
figure that must be budgeted for, not assumed away).

**Tokens — a BOUND, derived from the per-request figures note 32189 measured, not a measurement of
Jack.** Jack's own counters are all zero (note 32189), so the number below is built from the two
quantities that *are* measured: **~40 turns per run** (30/33/55 observed) and Terminus's
**2.7k–6.5k prompt tokens per request** with **~412 completion tokens**, 77–94% cache-served. Jack runs
4.1× Terminus's steps, so its per-request figures are the closer analogue and its turn count is measured
on its own binary:

| per run | low | high |
|---|---|---|
| prompt (40 turns × 2.7k–6.5k) | 108k | 260k |
| completion (40 × ~412) | ~16k | ~16k |
| **total per run** | **124k** | **276k** |

| block | runs | tokens (low–high) |
|---|---|---|
| switch-off survey | 89 | 11M – 25M |
| P1 (held-out, flag off) | 40 | 5M – 11M |
| **P3 (scored, 4 arms × 40 × 2)** | **320** | **40M – 88M** |
| P2 (training, at ~2 passes) | 80 | 10M – 22M |
| **whole experiment** | **529** | **66M – 146M** |

The arithmetic, so it can be checked rather than trusted: `320 × 124k = 39.68M ≈ 40M`,
`320 × 276k = 88.32M ≈ 88M`; the whole-experiment row is `11 + 5 + 40 + 10 = 66M` and
`25 + 11 + 88 + 22 = 146M`; the run count is `89 + 40 + 320 + 80 = 529`. Against the pre-amendment
figures (240 runs, 30M–66M, 449 total, 56M–124M) the fourth arm adds **80 runs and 10M–22M tokens**.

At the `r = 4` alternative the scored block doubles to **80M–176M** and the whole experiment to
**~106M–234M** (`89 + 40 + 640 + 80 = 849` runs). **Cache-adjusted, the scored block's effective cost is
~7M–27M token-equivalents** (77–94% of the prompt served from cache at roughly a tenth of the input
price) — the *billed* figure is far below the raw token count, and which one is reported must be stated
in the pre-registration.

`[belief]` Both ends of the range are estimates: the low end assumes prompt reuse stays at the measured
ceiling and Jack's turns sit near 30, the high end assumes no reuse and 40 turns at Terminus's largest
prompt. The true value is only obtainable by fixing the telemetry defect in H6 — until then this is the
figure to *budget against*, clearly labelled as a bound rather than a reading. **Arm (d) is likely to sit
at the top of the range rather than the middle**: a policy that never declares done while a criterion is
unproven runs *longer* on exactly the tasks that would otherwise end early, so its turns — and its tokens
— are the ones most likely to exceed the 40-turn basis. Its 80-run cell is therefore priced at the same
per-run bound as the memory arms, which is probably an **under-estimate** of it and is the conservative
direction for the budget, not for the comparison.

For scale only — **not** Jack's figure: the maze's memory unit is **3.1–5.9 M tokens, 2.5–4.9 h wall**,
and its whole 9-unit check is **~30 M tokens, ~5 h wall** with 6 memory units in parallel (note 34204).
The Jack comparison is **more expensive per unit**, because a maze unit is thousands of tiny choice calls
while a Jack task is tens of large requests with real tool output — and its whole cost lands in the same
order of magnitude as the maze's entire check, on **529 runs rather than 9 units**.

#### 12.5.7 What this does not show

- **It does not show the maze result ports.** The swapped world is an adversary the operator's repo is
  not; a null result here would not falsify the maze finding, and a positive one would not confirm
  +0.408.
- **It does not attribute the gain** to the track record versus strict adoption (§12.5.1) — that needs
  the **fifth** arm named there. Arm (d) answers the prior question, whether *any* of the memory arms
  beats a trivial code rule; it cannot split (c)'s two bundled parts.
- **It does not show the lessons are necessary** unless (c) clears **both** (a) and (d) (§12.5.4). A (c)
  win over (a) that (d) matches is the fixed rule, not the memory, and the section says so in advance.
- **It says nothing about PARTS** (`JACK_REASONING_AGENT_PARTS` stays off, §11.1), and nothing about the
  thinking-off default, which §12.3's follow-up arms own.
- **Selection is on a biased population** (§12.5.2): the tasks that branch. A good result on them is
  evidence about those tasks, and only those.

---

### 12.6 How a batch of headless runs shares lessons (note 34418 — Relates to #640)

Every other section describes **one** run. A benchmark is **many** — each a fresh process, most in a
fresh container — and this section answers one question only: **how do the lessons travel between
them?** It does not design the choice point (§12.5's STATUS: that waits for measurement), and it is not
about recall: why a container has no *semantic* recall is note 34418's subject and nothing here changes
it.

**Status first.** Neither the lesson store nor the embedding metric is on a turn's path today:
`LessonFileStore` is constructed only inside `crates/jack-core/src/reasoning.rs`'s tests (every
`LessonFileStore::open` call sits past the `mod tests` boundary at `:8651`), and `lesson_embed` is
declared (`crates/jack-core/src/lib.rs:146`) but never called. So this section specifies the contract a
batch **must** run under, not a behaviour already in use. Line numbers are read from `origin/main`
`87847b6fd`.

**A trial must never start a memory node.** A fresh container has no node, and booting one does not fit
inside a trial: `START_TIMEOUT` is 30 s with `START_ATTEMPTS = 3` (`crates/jack-cli/src/sage_node.rs:263`,
`:265`) — **up to 90 s** before a single choice is made — and the embed sidecar adds a
`STARTUP_TIMEOUT` of 120 s (`crates/jack-sage/src/embed_server.rs:131`). The rule is **attach to a
pre-started node, or run without one**.

**The lesson store is why lessons do not need that node.** Lessons are Jack's own records on disk:
`LESSONS_DIR = "lessons"` and `LESSONS_FILE = "lessons.jsonl"` (`crates/jack-core/src/reasoning.rs:5614`,
`:5617`), **one file per scope** (`:5683`), kept deliberately outside the memory gate's facts domain
(`:5619`). No read on that path is a network call.

**So a batch shares lessons by mounting one directory.** Four rules, and the lock behaviour that makes
them work:

| rule | why it is this and not something else |
|---|---|
| **mount the same lesson directory into every trial** | the file store is the only channel; there is no server to point at, and none is started (above) |
| **read-only while scoring** | a scored trial must not be able to change the evidence it is scored on. Reads take **no** lock — only the write paths do (`:5840`, `flock(LOCK_EX)` at `:5857`) — so a read-only mount is sufficient for a scored trial |
| **writable only in the training phase** | training is where a generation is written and trialled. The lock is **per scope** and **exclusive**, so the store's single-writer rule already holds across processes with no second mechanism |
| **the generation is pinned for the whole scored phase** | every scored trial must see **the same set**, or the cell measures several different agents. This is §6.3's pointer held still: the scored phase does not adopt |

**What a trial must record about its memory** — four facts, because a cell that cannot state them
cannot be interpreted:

1. **whether the lesson directory was readable at all** — absent and empty are different claims, and a
   trial that ran with no lessons is a **cold start** (§9.5), not a memory failure;
2. **how many lessons were recalled**, per choice — already the acceptance item (§10.3);
3. **whether they came from the pinned generation**, so a trial can be shown to belong to the same cell
   as its neighbours;
4. **the embedding endpoint the ranking used, named in the trial record.** `EmbeddingSimilarity`
   (`crates/jack-core/src/lesson_embed.rs:627`) resolves its triple from `JACK_EMBED_URL` /
   `JACK_EMBED_MODEL` / `JACK_EMBED_API_KEY` via `config_from_env` (`:581`), and it does not exist at
   all unless **both** URL and model resolve (`crates/jack-dynmem/src/embed.rs:54`); the call is
   `embed_texts` (`:113`) under a **20 s** timeout (`:118`), width `EMBED_DIM` = 1536
   (`crates/jack-sage/src/embed_tier.rs:30`). **A run that fell back to `TokenOverlap` is a different
   experiment** — the stand-in pins the selection *rule*, not the metric the frozen run tested
   (`reasoning.rs:3284`) — so the metric actually used, not merely the endpoint configured, is recorded.

   **Reachability is a precondition, not a given.** It is the one part of this row the record does not
   establish: note 34418 lists "whether anything answers `:8791`/the embed port there" among what it did
   **not** verify in the benchmark image. So the batch must **confirm** the endpoint from inside a trial
   (one probe, and the metric named in the record) rather than assume the container can reach it. A
   container that cannot is a `TokenOverlap` cell and must be reported as one.

**Training tasks and scored tasks are disjoint.** Already a precondition of the comparison (§12.5.3),
and the same requirement here: lessons learned on a task the scored set contains make the scored cell
the training set's own improvement.

**OPEN — concurrent training trials and the lock.** The lock makes writers **serialize per scope**; it
does not say what a batch should do with several training trials at once. Two trials on **different**
scopes do not contend. Two on the **same** scope serialize, and the loser's trial runs against a pointer
that moved — which §6.4 already classes as `rejected-stale`, a wasted trial rather than a false one.
Whether a batch should therefore be **one writer per scope by construction** (partition the training
set, or queue it) is **not decided here**: it needs the cost of a wasted trial, which is OPEN 2.

**OPEN — whether replay trials are affordable per training task.** §6.3's precondition is that v1 learns
only where tasks replay, and every candidate costs a trial (§9.5). A training phase inside a batch
therefore spends its budget on **trials as well as training runs**, and no figure in this page
establishes that this fits. That is a measurement, not a design question, and it belongs with the other
pre-registration gaps (§12.5.6 counts the switch-off survey the same way).

---

## 13. Flag off by default, and how byte-identity is proven

### 13.1 The switch

`JACK_REASONING_AGENT` (default **off**), resolved through a `ReasoningSettings` struct that mirrors
`VerificationSettings` exactly — `Default` is the **neutral in-process** value (off), and the install
policy lives in the CLI resolver, so a library embedder or a test constructing an `AgentConfig`
directly is untouched (the pattern and its rationale are `crates/jack-core/src/verify.rs:116-155`).
Existing precedents for the naming: `JACK_VERIFY_GATE`, `JACK_GRAPH` (`planner.rs:116`),
`JACK_DYN_MEM_THREAD`.

`JACK_REASONING_AGENT_PARTS` (§11.1) is a second, **off** switch.

### 13.2 Off = byte-identical, and the four tests that prove it

This is a claim to be **demonstrated, not asserted**. The record's own warning: "Memory can hurt: the
no-lesson path must be identical to today, with its own test" (note 33599), and acceptance part 1 item
8: "With no live generation: zero extra calls and byte-identical behaviour."

| # | test | what it proves |
|---|---|---|
| T1 | **request byte-identity** — with the flag off, capture every `Request` handed to the provider across a scripted loop and assert the serialized bytes equal a fixture recorded from the pre-change build. The `RecordingProvider` in `crates/jack-core/src/planner_spend.rs` already records `Request`s and is the seam to reuse. | the prompt/wire is unchanged |
| T2 | **inert arming** — the agent is constructed but inert; `planner_inferences` and the plan gate's state advance exactly as today | no accidental spend or state change |
| T3 | **journal identity** — replay a recorded journal with the flag off; assert the event stream is byte-equal, with no `kind`, no `relation` and no `superseded` written | the graph format is unchanged on the off path |
| T4 | **no store call** — with the flag off, an armed transport recorder asserts **zero** calls to the store | no latency or cost on the off path |

Plus the flag-**on**-with-no-lessons case, which must also be zero extra calls (acceptance part 1 item
8): no pointer, no lessons, no spend — this is A.9's and §6.3's "no pointer = no lessons" doing double
duty as the cost test.

---

## 14. Acceptance

### 14.1 Part 1 — the operator's list (note 33593)

"Implemented" means **all** of the following, not a green pipeline. Each is a **named regression test
built from the failure that motivated it** (research §4.6, §4.7, §6).

| # | item | the failure it is built from |
|---|---|---|
| 1 | PREFER and AVOID on the same option: **AVOID wins, in code** | v2: the model picked the avoided option |
| 2 | matching is **per option**, so the lesson about the dangerous option is never crowded out | v3 |
| 3 | a directive naming an option of a kind other than the lesson's declared kind is **dropped** | v4: a goal lesson removed a safe exit |
| 4 | an AVOID from a lesson with a prefer-kind stands only if an option of that kind is **on offer** | v5a |
| 5 | **the last option is never removed** | — |
| 6 | lessons are written **only after FAILED**, never after a clean success | §4.3: success-only lessons collapsed into one platitude |
| 7 | a rewritten set is a **candidate**: **adopted on the single same-task trial if not worse (§9.5); best is ranked by success rate once a generation has the minimum sample**. The minimum sample governs ranking only, never adoption. Revert is explicit, at the end of a training phase; adoptions are capped per phase across tasks | v4: 29/30 fell to 23/30; §4.7: 12 scored below 6 |
| 8 | lessons are worded as **one directive per lesson at the choice**, never pasted wholesale into the prompt | §4.6 |
| 9 | with no live generation: **zero extra calls and byte-identical behaviour** | note 33599 |
| 10 | **`when_no_directive` is honoured per domain:** the maze makes the short decision call with `(none)`; a Jack domain whose lessons all dropped hands the choice to today's path | N1 — otherwise the maze has no control arm and Jack's on-arm differs from the off-arm for a reason that is not the lessons |

Also carried: **three complete prompt strings per domain**, checked by the **structural test** (the three
output forms, the rewrite's JSON schema, no statement about any kind) rather than by a slot template —
§9, and **the maze reproduction before any Jack A/B** (§12.4).

### 14.2 Part 2 — the twelve more tests (note 33594 §A), one each

| # | test | where specified |
|---|---|---|
| A.1 | **completing option taken by code:** an option satisfying the acceptance surface outright is taken with no model call, even if not among the options shown | §7.4.1 |
| A.2 | **single option = no model call, no agent call** | §7.4.5 |
| A.3 | **lesson pre-filter:** a lesson is used at a choice only if one of its declared kinds is among the options on the table; otherwise no directive call is made for it | §7.2 |
| A.4 | **after AVOID removals:** PREFER directives naming a removed option are dropped, and AVOIDs are **not** shown to the decision call; AVOIDs are shown only when nothing was removed | §7.4.3 |
| A.5 | **one option left after removals:** taken with no decision call | §7.4.4 |
| A.6 | **invalid decision output → first remaining option**; directive output: **first line only**, anything not starting PREFER/AVOID counts as "not relevant" | §9.1, §9.2 |
| A.7 | **unparseable rewrite keeps the old set live**; attempts: thinking on 5 000, then 8 000, then one thinking-off at 1 400 | §9.3 |
| A.8 | **a candidate is never live half-written:** the pointer is written only after the whole set is stored and the trial passed; rejected candidates stay stored and numbered; the next is **max + 1** | §6.3 |
| A.9 | **evaluation / non-learning runs never write** | §12.2 |
| A.10 | **the rewrite sees, per choice, which directives its lessons gave**, and is asked which lesson pushed it into the mistake; input = the last **60 choices** (forced choices in short form), final state, outcome sentence, waste sentence | §9.3, §10 |
| A.11 | **lesson vocabulary = option vocabulary:** lessons carry no task-specific identifiers; the cue is worded like the option descriptions; option descriptions are produced by **code in fixed wording** | §7.5, §3.2 |
| A.12 | **prompts carry no domain hints:** no statement about any option kind in any of the three prompts | §9.4 |

**Do NOT copy from the reference (note 33594 A.2):** there a lesson with **no declared prefer kind**
could still issue an unchecked PREFER. Jack's rule — **the kind must match, and at least one kind must
be declared** — is the intended behaviour and is specified as such in §7.3.3.

### 14.3 Part 2 — parameters (§9.6) and the maze pass rule (§12.4)

Both are acceptance items, not background: the parameter table is §9.6 (every row a test against the
constant), and the maze pass rule is §12.4 (**+20 points with before-training within 10 points of
control**, DeepSeek Flash thinking off, size 13, 40 held-out, 2–3 replicates, 12 training, checkpoints
6 and 12).

### 14.4 Counters (part 1 item, note 33593 §5)

The §10 counters are present, **per lesson as well as per task** (note 33603), so every decision shows
which lessons matched, which directives were issued, dropped and followed.

### 14.5 Review

The **research track reviews this spec and its MR against the reference behaviour before merge**
(note 33593 §4). Lanes do not read the prototype; the review is behavioural.

---

## 15. What is NOT proven, and what is out of scope

Stated plainly, from §7 of the record and note 33586:

- That thinking-off + **recalled** (not oracle) memory matches or beats native thinking. Parity was
  shown once, with hand-fed correct reasoning, on one model. **No thinking-on arm exists in the final
  run** — §12.3 is the follow-up that answers it.
- That it is cheaper than thinking. The memory arm used ~5× the tokens of the thinking-off control; the
  comparison against thinking-on was never made.
- That it works **outside mazes**: one environment family, one model, train and test at the same size,
  one temperature.
- That it improves the *quality* of solutions rather than avoiding fatal mistakes — routes on mazes both
  arms solved were **not** shorter.
- **That the gain transfers to PARTS.** The maze is search among alternatives; coding is mostly
  decomposition into parts. This is the largest unknown in the whole design and it is why §11.1 arms
  alternatives only.
- The generate-and-judge and simulate-and-prune variants: **both failed**; neither is specified here.
- The cost-decay claim ("generate once, recall forever"): seen in isolation (~10× cheaper per decision
  where exact recall hit), never together with a solve-rate gain.

**Out of scope for this page:** the **PARTS** six-kind list and its code-assignment rules as *armed*
behaviour — the list is proposed here (§3.2) and filed separately for jack-core, but v1's kinds are the
alternative sets' members, so nothing is blocked on it (§3.2); the classifier for unassignable kinds
(§3.3, rejected for v1); a "wasteful" rewrite trigger for Jack (§5.3); PARTS ranking being armed (§11.1).

---

## 16. How this page was verified

This is a **tree-read plus record-read**, not an execution against running software. Nothing in this
page was run; there is no build on this host by policy (CI is the build, and this is a docs-only change).

Each cited line was read from the committed blob at `origin/main` = `eaf8825f4` with
`git show origin/main:<path> | sed -n '<line>p'` — not the working tree — and §17 records what each one
returned.

**A note for the implementer on line numbers.** Two citations in the supervisor's brief had drifted by
the time of this read: the no-judge marker is `UNAVAILABLE_MARKER` at `verify.rs:2418` (not `:1937`),
formatted into `Unavailable::reason()` at `:2430` (not `:1952-1955`), with `AXIS_UNAVAILABLE` at
`:2444`. Both were taken from the blob and are used in this page at their **verified** positions. Treat
any line number here as a pointer to a blob, never as a stable address: re-read it before relying on
it.

---

## 17. Citations checked

Every row below was verified against `origin/main` `eaf8825f4`; the third column is what the line
actually contains.

| path:line | what is cited | what the line is |
|---|---|---|
| `crates/jack-graph/src/lib.rs:66` | the four node kinds | `pub enum NodeKind {` (`Goal`, `Subtask`, `Observation:72`, `Artifact:74`) |
| `crates/jack-graph/src/lib.rs:104` | edge kinds | `pub enum EdgeKind {` (`Spawns:106`) |
| `crates/jack-graph/src/lib.rs:143` | the five states | `pub enum NodeState {` (`Open, Running, Blocked, Exhausted, Done`) |
| `crates/jack-graph/src/lib.rs:333` | node record | `pub struct Node {` |
| `crates/jack-graph/src/lib.rs:369` | append-only apply | `pub fn apply(&mut self, event: &GraphEvent)` |
| `crates/jack-graph/src/claims.rs:420` | the retry classes | `pub enum Failure {` |
| `crates/jack-tools/src/todo.rs:123-125` | a subtask's only fields | `"priority"`, `"content"`, `"active_form"` |
| `crates/jack-tools/src/todo.rs:151-174` | retirement writes `Done` | the comment on the missing "removed" state, then the `NodeState::Done` write |
| `crates/jack-tools/src/todo.rs:347-351` | status mapping | `fn state_for`; `completed → Done`, `in_progress → Running` |
| `crates/jack-core/src/verify.rs:92` | side-call timeout | `pub const AXIS_TIMEOUT_MS: u64 = 20_000;` |
| `crates/jack-core/src/verify.rs:116` | the settings pattern | `pub struct VerificationSettings {` |
| `crates/jack-core/src/verify.rs:140` | the done-check switch | `pub done_check: bool,` |
| `crates/jack-core/src/verify.rs:143-155` | neutral default is OFF | `impl Default` with `gate: false, … done_check: false` |
| `crates/jack-core/src/verify.rs:934` | the rejected-evidence vocabulary | `pub enum Unverified {` — `936/942/949/958/968/989` |
| `crates/jack-core/src/verify.rs:1188` | the acceptance-surface check | `fn acceptance_gap(` |
| `crates/jack-core/src/verify.rs:2418` | the no-judge marker | `pub const UNAVAILABLE_MARKER: &str = "judge unavailable — cannot verify";` |
| `crates/jack-core/src/verify.rs:2430` | its reason text | `pub fn reason(&self) -> String {` (marker formatted at `:2436`) |
| `crates/jack-core/src/verify.rs:2444` | the unavailable axis | `pub const AXIS_UNAVAILABLE: &str = "U";` |
| `crates/jack-core/src/verify.rs:2448` | the judge verdict | `pub enum Evaluation {` (`Passed:2450`) |
| `crates/jack-core/src/stop.rs:20` | why a run stopped | `pub enum TurnOutcome {` |
| `crates/jack-core/src/stop.rs:28/33/37/44/50` | abort / gate / budget / child bound / degenerate | `Aborted`, `StopGatePrevented`, `BudgetExhausted`, `ChildBound(…)`, `Degenerate(…)` |
| `crates/jack-core/src/degenerate.rs:34` | the six classes | `pub enum DegenerateClass {` |
| `crates/jack-core/src/degenerate.rs:294` | the classifier | `pub fn classify(` |
| `crates/jack-core/src/cwd_deliverable.rs:221/225` | deliverable verdict | `pub const JUDGE_TIMEOUT_MS…`, `pub enum Verdict {` |
| `crates/jack-core/src/language_guard.rs:43/73` | language gate | `GUARD_TIMEOUT_MS = 10_000`, `pub enum Verdict {` |
| `crates/jack-core/src/preflight.rs:186` | preflight verdict | `pub enum Verdict {` |
| `crates/jack-dynmem/src/judge.rs:96` | judge timeout | `pub const DEFAULT_JUDGE_TIMEOUT_MS: u64 = 20_000;` |
| `crates/jack-core/src/planner.rs:29` | "a queue is not a choice" | `//! is one row in progress plus a queue, and a queue is not a choice (#611 note 33216).` |
| `crates/jack-core/src/planner.rs:72` | stagnation threshold | `pub const STAGNATION_REPEATS: usize = 3;` |
| `crates/jack-core/src/planner.rs:380/390` | budget pressure | `BUDGET_FIRE_FRACTION = 2.0/3.0`, `pub fn budget_pressure(…)` |
| `crates/jack-core/src/planner.rs:449/453` | the frontier | `pub struct Frontier {`, `pub stalled: usize,` |
| `crates/jack-core/src/planner.rs:489-490` | `TodoWrite` is the only writer of `running` | the known-limit comment |
| `crates/jack-cli/tests/planner_split_611.rs:410` | the zero-inference pin | `fn a_multi_step_linear_task_spends_no_planner_turn()` |
| `crates/jack-core/src/planner.rs:545/562-563` | the split trigger | `pub fn ready_total`, `pub fn branches` → `ready_total() > 1 || self.stalled > 0` |
| `crates/jack-core/src/planner.rs:574/606` | split + decision | `pub enum Split {`, `pub enum Decision {` |
| `crates/jack-core/src/planner.rs:630` | the pure decision | `pub fn decide(` |
| `crates/jack-core/src/planner.rs:651/671/675` | stagnation + triggers | `pub enum Stagnation {`, `pub enum Trigger {`, `FrontierBranch` |
| `crates/jack-core/src/planner.rs:705/858/922/1144` | observability | `Evaluation`, `PlanGate`, `impl PlanGate`, `evaluate_reporting` |
| `crates/jack-core/src/planner_spend.rs:36/39/51` | planner spend bound + decline | `PLANNER_MAX_TOKENS = 4_000`, `PLANNER_SYSTEM`, `DECLINE_MARKER` |
| `crates/jack-core/src/planner_spend.rs:110/112` | the #611 divergence | the comment, then `if !frontier.branches()` |
| `crates/jack-core/src/agent.rs:431/444` | observer defaults | `fn planner_inference`, `fn planner_stagnation` |
| `crates/jack-core/src/agent.rs:621` | the steer prefix | `const PLANNER_STEER_PREFIX: &str = "[planner] …"` |
| `crates/jack-core/src/agent.rs:626` | the per-run cap | `const PLANNER_TURNS_MAX: u32 = 4;` |
| `crates/jack-core/src/agent.rs:1780` | inferences counter | `planner_inferences` |
| `crates/jack-core/src/agent.rs:2099` | unarmed by default | `planner_split: None,` |
| `crates/jack-core/src/agent.rs:5174/5247` | steer + the per-inference event | `fn planner_steer`, `"jack-planner: inference trigger={} …"` |
| `crates/jack-core/src/agent.rs:5278/5301-5305` | where the steer lands | `fn apply_planner_split`, the meta-`User` push |
| `crates/jack-core/src/graph_workers.rs:54` | ready rows | `pub fn ready_subtasks(graph: &Graph) -> Vec<String>` |
| `crates/jack-sage/src/request.rs:53/64/160` | recall domain, reflect | `pub struct RecallRequest`, `pub domain: Option<String>`, `pub struct ReflectRequest` |
| `crates/jack-cli/src/sage.rs:797-799` | role → domain | `sage = sage.with_domain(role);` |
| `crates/jack-cli/src/sage.rs:1208-1213` | facts domain + the irreversibility warning | the `#436 S3` comment, `request.domain = Some(jack_sage::facts_domain())` |
| `crates/jack-core/src/hooks_prompt.rs:52` | the live-side-call precedent | `pub struct LivePromptTransport {` |
