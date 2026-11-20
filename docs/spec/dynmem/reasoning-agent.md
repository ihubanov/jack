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
**Parent:** #609 (graph single switch / dynamic worker sizing). **Blocked on:** the subtask-kind list
(§3), filed separately for jack-core.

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
loop turn ──► code computes the choice point
              │
              ├─ no choice (see §2.3) ──────────────────────► nothing happens (zero calls)
              │
              ▼
          REASONING AGENT  ── options in, pick out ──►  the actuator's next call
              │                                            (planner call today, §11)
              └─ trace: one journal event per choice (§10)
```

Today the one armed choice point is the **planner split** (`apply_planner_split`,
`crates/jack-core/src/agent.rs:5278`, which pushes the planner's prose steer onto the meta-`User`
channel at `:5301-5305`). §11 is the growth path to the rest.

### 2.2 The interface

**Input — the task state and the options.** This is the one shape the component may see, and it is
exactly what the maze reproduction's `options` reply supplies (note 33595: "The `options` reply IS the
task-state + options interface the spec must define"):

```
Choice {
  goal:      { id, summary }                       // the acceptance criteria, code-rendered
  known:     state facts code has proved          // observations/artifacts, not prose
  options:   [ Option { label, kind, description, cost_to_start, relation, group } ]   // ≤ 6, labels A–F
  completing: Option?                             // an option that would satisfy the goal outright
}
```

**Output:**

```
Verdict {
  removed:    [label],           // only among ALTERNATIVE siblings, only while another remains
  directives: [ { label, verb: Prefer|Avoid, reason, lesson_id } ],   // ≤ 4, one line each
  pick:       label | None,      // Some only when code decided (completing option, or one left)
  abstained:  bool, reason,
}
```

`pick: Some` means **no decision call was made** — code took it (§9.4). `abstained: true` means the
choice is handed to today's path unchanged: nothing removed, nothing emitted (§8.3).

### 2.3 "Choice", "open option", and what the agent is not consulted on

Defined once, here, for every use in this repo (note 33599):

- **Open option** — an open subtask with no unmet dependency that can be started now.
- **Choice** — two or more open options.
- **Consulted at every choice.** This **replaces** #609's "a queue is not a choice" for the purpose of
  *invoking the agent*. That rule is **retained** for what it was written for: whether to spin a
  planner at all, which is the `Split` gate's predicate — `>1 ready` **or** `stalled > 0`
  (`crates/jack-core/src/planner.rs:562-563`, `branches()`). The two predicates are deliberately
  different and the difference is intended: a queue of pending parts is not a reason to plan, but it
  is a reason to ask whether a lesson ranks them.

The pre-filter (§7.2) is what makes "consulted at every choice" affordable: with no lesson whose
declared kind is on the table, the agent makes **zero calls** and is a no-op.

---

## 3. Point 1 — the closed list of subtask kinds, and how code assigns one

### 3.1 Why this is the prerequisite

The maze's four kinds (`unexplored | one-way | beacon | goal`) were supplied by the environment. Jack's
subtasks have **no declared kind today** — the tree-read confirms it. A subtask node carries
`priority`, `content` and `active_form` (`crates/jack-tools/src/todo.rs:123-125`) inside a free-form
`fields` map, and that is all. Note 33588's own table row C says this is *missing: subtasks have no
declared kind*.

Without a closed list there is nothing for the code-side check (A.4, A.11) to validate against, so the
mechanism must not ship. **This list is filed as its own small issue for jack-core**; this page
specifies the shape the reasoning agent depends on, not the implementation.

### 3.2 The list (v1, closed, six kinds)

Each kind names **what the option is**, in terms of what choosing it can lead to. It is the direct
analogue of the maze's four:

| kind | what selecting it commits you to | maze analogue |
|---|---|---|
| `investigate` | obtaining information you do not have: read, search, probe, run-and-observe | `unexplored` |
| `deliver` | producing an artifact: a create/modify at a path, a commit, a written answer | `goal` (the productive exit) |
| `verify` | establishing that a criterion holds: a test, a script, an endpoint, a build | `goal` |
| `repair` | changing something that already exists and has failed | `one-way` (may be the only way out; may be a trap) |
| `configure` | changing the environment or tooling without changing the deliverable | `beacon` (useful, not the goal) |
| `escalate` | leaving the harness: ask the user, stop, hand off to another agent type | `goal` of a different task |

`repair` is the trap analogue on purpose: it is the kind whose selection most often has an
irreversible consequence (a fix that breaks the build, a revert that loses work), which is exactly what
the AVOID rule exists for (§5).

### 3.3 How code assigns a kind — deterministic, from the subtask's own shape, never from a model

Assignment runs **once, at creation**, in code, first match wins:

| # | condition, read from the subtask's own shape | kind | `kind_source` |
|---|---|---|---|
| 1 | created by a code-created alternative set (recovery ladder, stagnation, done-or-continue, agent type) | the set's declared kind | `code-set:<set>` |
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

### 5.1 The list

| # | signal | Jack surface (verified) | why it is a wall |
|---|---|---|---|
| F1 | **turn-end verification blocked** | `TurnOutcome::StopGatePrevented`, `crates/jack-core/src/stop.rs:33` — the gate blocked twice, the turn is not verified | the work was claimed done and was not |
| F2 | **a criterion's evidence was rejected** | `Unverified` — `crates/jack-core/src/verify.rs:934`, variants `NoEvidence:936`, `Missing:942`, `Failed:949`, `Stale:958`, `NotEvidence:968`, `AcceptanceGap:989` | names *which* criterion and *why* — the best sentence a rewrite can get |
| F3 | **out of budget** | `TurnOutcome::BudgetExhausted` `stop.rs:37`; `ChildBound(Bound)` `stop.rs:44`; `MaxTurns` `stop.rs:22` | spent the allowance without finishing |
| F4 | **the reply was unusable twice** | `TurnOutcome::Degenerate(DegenerateClass)` `stop.rs:50`; the six classes at `crates/jack-core/src/degenerate.rs:34` (`WrongLanguage, RepetitionLoop, StraySpecialTokens, CutOff, InvalidToolCall, Empty`) | the approach produced output the harness had to throw away |
| F5 | **a graph row was exhausted** | `NodeState::Exhausted` (`crates/jack-graph/src/lib.rs:143`), the hard-failure class — retry class `Failure` at `crates/jack-graph/src/claims.rs:420` | a hard tool failure, not retried |
| F6 | **stagnation** | `Stagnation` `crates/jack-core/src/planner.rs:651`, `STAGNATION_REPEATS = 3` `planner.rs:72`; `budget_pressure()` `planner.rs:390` with `BUDGET_FIRE_FRACTION = 2/3` `planner.rs:380` | no progress, which is a wall even when nothing "failed" |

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

**v1 is FAILED-only.** Reason: Jack has no "the route now known" — no post-hoc cost baseline against
which 1.5× is computable. Inventing one would be inventing a mechanism the experiment did not test, on
top of one it did. The **maze reproduction keeps 1.5×** so it stays comparable to the frozen run
(note 33594 §C), and a wasteful trigger for Jack is recorded as a follow-up that needs its own baseline
defined first.

---

## 6. Point 4 — lesson scope, the generation pointer, and best-generation revert

### 6.1 Scope is `(project, role)`

A lesson set is scoped by the pair `(project, role)` — the working project and the lane's role — held
as **fields in the record**, not as separate keys or per-lane credentials. Lane identity is one user
key per operator ruling, with a lane distinguished by what that key is *assigned*
(`docs/spec/sage/sage-lane-identity.md` §1 item 11, §2.1), so scope cannot be a key.

Consequence, stated because it is the intended benefit: two lanes with the **same** `(project, role)`
share lessons. That is how experience compounds across lanes of the same kind — and it is also why the
pointer needs a refresh rule (§6.4).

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

**So:** lessons are stored under their own namespace, `domain = jack-lessons/<project>/<role>`,
deliberately **outside** the memory gate's facts prefix, so they are not judged as facts. `[belief]` The
residual risk, stated plainly: lessons therefore sit outside the gate, so the gate does not police them.
Their quality control is the **trial and adoption rule** plus the pointer (§6.3) — a different
mechanism, and an evidenced one, whereas the gate is not.

### 6.3 Generations, the pointer, and revert

- **Generation** = one stored, numbered lesson set: `{ gen: u64, lessons: [≤ 8], from_failure: <attempt id>, trial: {result, adopted} }`.
- **Pointer** = one record per scope: `{ scope: (project, role), live: gen, best: gen }`.
- **A candidate is never live half-written** (A.8). The order is: store the **whole** set, try it, and
  only then move the pointer. The pointer write is the **single commit point** — a crashed rewrite
  leaves the previous generation live, always.
- **Rejected candidates stay stored and numbered.** The next candidate is `max + 1`, never a reused
  number. Nothing is deleted, so a rejected set is still inspectable and a revert costs nothing.
- **Best-generation revert.** `best` names the highest-scoring adopted generation. Adopting on
  equal-or-better (§9.5) means a set can be live while a better earlier set still exists; a revert is a
  **pointer move back to `best`**, never a deletion or a re-store. This applies the record's own
  invariant (*recall, do not prune* — §2 lesson 2, and §6 lesson 13) to the agent's own experience.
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
   re-read happens there, and a newer live generation from a peer is respected (this lane's candidate
   is still stored and numbered, but the pointer moves only on a valid comparison).
4. **A periodic check was rejected** because it adds a background call on a shared node whose recall
   cost is a known open problem (`#603`, note 33603), and it buys nothing the session-start read does
   not: a lane that wants a peer's lessons simply starts a session.

`[belief]` — this is a design decision, not a measurement. It is testable: the A/B trace records which
generation each choice used, so a mid-session divergence is visible rather than assumed absent.

---

## 7. The directive path: matching, the kind check, precedence

### 7.1 Load, then match in the harness (amendment 5.0/5.1 — supersedes per-option store queries)

The research record queried the store **per option** (top 2 by embedding relevance). **The amendment
supersedes that**: the live generation is loaded into the harness at session start and on pointer
change, and there is **no store call per choice**. The store is the durable record only.

**Known difference from the experiment, stated as the amendment states it:** there, every choice queried
per option; here, the kind filter plus similarity does the same job. With 8 lessons that should pick the
same lessons, **but that is an assumption**, and the matched-lesson trace exists precisely so the A/B
can show whether it held.

### 7.2 Matching, in the harness

1. **Pre-filter by kind** — keep only lessons with at least one declared kind among the kinds on the
   table. If none match, **no directive call is made at all** (A.3). This is what makes "consulted at
   every choice" affordable.
2. **Rank by similarity** — option description vs lesson cue, using lesson vectors computed **once at
   load**, not per choice.
3. **Cap at 4 distinct lessons per choice**, de-duplicated by lesson text, kept in option order so the
   nearest option's lessons come first (B).

**Deliberate decision — "most important first" is NOT used by matching.** The rewrite prompt asks the
model for "at most 8, most important first". In the experiment that ordering was **asked but not used**.
This page keeps it out of matching and **logs it**: the stored order is preserved as a field, matching
uses kind + similarity only, and the trace records the stored rank of every matched lesson so the A/B
can test whether honouring it helps. Reason: the cap of 4 means ordering could start to matter, so the
choice is made explicitly rather than inherited by accident (note 33594 §B asks exactly this).

### 7.3 The kind check — a directive is dropped if any check fails

Per directive (A.11, A.2, note 33588 §5):

1. the label exists among the options on the table;
2. a **PREFER** names an option of one of the lesson's declared `prefer` kinds; an **AVOID** names one
   of its declared `avoid` kinds;
3. **at least one kind must be declared** — a lesson with no declared kind can issue **neither**. This
   is the rule note 33594 A.2 flags as **"do not copy from the reference"**: there a lesson with no
   declared prefer kind could still issue an unchecked PREFER. Jack's rule (kind must match; at least
   one kind declared) is the intended behaviour.
4. an **AVOID** from a lesson that also declares a `prefer` kind stands only if an option of that
   preferred kind is **actually on offer** (v5a: without it, "prefer beacon, avoid unexplored" removed
   the only safe exit when no beacon exit existed).

Dropped directives are counted with the check that dropped them (§10) — never silently discarded.

### 7.4 Precedence (code) — and what the decision call is shown

1. **The completing option is exempt from AVOID.** An option that would satisfy the acceptance criteria
   is never removed. If it is the only such option, **code takes it** and no decision call happens
   (A.1).
2. **AVOID removals**, while another option remains. **Never the last option** (A: "The last option is
   never removed"). Among PARTS, no removal at all — AVOID means *later* (§3.4).
3. **After removals:** PREFER directives naming a removed option are **dropped**, and **the AVOID
   directives are not shown to the decision call** — the option is already gone, so re-stating the
   avoidance is a wasted line that invites the actuator to reason about what is no longer there.
   **AVOIDs are shown only when nothing was removed** (A.4).
4. **One option left → taken, no decision call** (A.5).
5. **Single option → no model call and no agent call at all** (A.2).

### 7.5 Option descriptions are produced by CODE, in fixed wording (A.11)

Lessons carry **no task-specific identifiers**, the cue is worded like the option descriptions, and the
descriptions are code-rendered — that is precisely what makes matching and the kind check work. Fixed
form:

```
<label>: a <kind> subtask — <target>, <cost-to-start>[; <relation> of group <group>]
```

e.g. `B: a verify subtask — the acceptance script for criterion 2; startable now`.
`target` is the code-extracted target from the kind rule (§3.3); `cost-to-start` is steps to reach it
(`startable now` or `n steps`). The model's free text is kept as `detail` **outside** the description
and is never shown to the directive or decision call. Matching's query text for an option is
`"an option leads " + <the description tail: target + cost>` — the option's *tail*, not the whole
situation (B).

---

## 8. Point 5 — the per-choice cost bound

### 8.1 What a choice costs, in calls

| situation | directive calls | decision calls |
|---|---|---|
| no lesson's kind on the table (pre-filter) | 0 | 0 (agent abstains; today's path) |
| single option | 0 | 0 |
| a completing option | 0 | 0 (code takes it) |
| after removals, one left | as matched | 0 (code takes it) |
| otherwise | ≤ 4 (one per matched lesson) | 1 |

**Worst case per choice: 5 calls.** Directive calls cap at **32 output tokens**; the decision call at
**4**. So ≤ 132 output tokens of new model spend per choice, against the planner call it feeds
(`PLANNER_MAX_TOKENS = 4_000`, `crates/jack-core/src/planner_spend.rs:36`) — an order of magnitude
below the decision it improves.

### 8.2 The per-run cap

`REASONING_CHOICES_MAX = 4`, **mirroring `PLANNER_TURNS_MAX = 4`** (`crates/jack-core/src/agent.rs:626`)
deliberately, so the two bounds cannot drift apart the way the planner's own bound and the gate's
predicate once did (`planner_spend.rs:110`, the #611 divergence). Worst case per run: 4 × 5 = 20 calls.

### 8.3 The latency budget, and abstain-on-overrun (amendment 5.6)

A wall-clock budget per choice for the whole agent, checked against a deadline taken **before the first
call**. On overrun the remaining calls are abandoned and the agent **abstains**: no options removed, no
directives emitted, a trace event recording `abstained` with the reason, and the planner call proceeds
exactly as today.

**Values — `[belief]`, parameters for the A/B to tune, not measured laws:**

| constant | value | reason |
|---|---|---|
| `CHOICE_BUDGET_MS` | 2 000 | the agent's whole contribution to one decision |
| `DIRECTIVE_TIMEOUT_MS` | 800 | one ≤32-token thinking-off call |
| `DECISION_TIMEOUT_MS` | 400 | one ≤4-token call |

The calibration is against Jack's existing side-call timeouts, which are the only comparable numbers in
the tree: `AXIS_TIMEOUT_MS = 20_000` (`verify.rs:92`), `DEFAULT_JUDGE_TIMEOUT_MS = 20_000`
(`crates/jack-dynmem/src/judge.rs:96`), `GUARD_TIMEOUT_MS = 10_000`
(`crates/jack-core/src/language_guard.rs:43`). Those are single calls with 20 s to spend; the agent
makes up to five sequentially inside a decision that itself has a sibling 20 s budget. 2 s is the point
beyond which the marginal value of a directive is not worth the wall clock — and note 33588 §9's fifth
open question is that **Jack's tasks already end on the time limit**, so an agent that can push a run
over the limit to improve a choice is a net loss. The abstain path is what makes the budget safe: a
slow node degrades to today's behaviour, never to a slower run.

---

## 9. The three calls, and the parameters that are easy to lose

### 9.1 Directive call (thinking off, ≤32 tokens, temperature 0.3) — one per lesson

Sees **ONLY the options and one lesson. No task state, no history, no map.** Structure carried from
§5 verbatim with only the domain words changed:

> You are working a task. Below are the options open to you right now, each with a label, and ONE
> memory from your earlier attempts. Write the single instruction this memory gives for THIS choice,
> in exactly one of these forms and nothing else:
> PREFER <label>: <reason, at most 10 words>
> AVOID <label>: <reason, at most 10 words>
> not relevant
> Use only labels from the list, and apply the memory ONLY to an option whose description matches
> what the memory is about. Be definite; no 'maybe', no restating the memory.

**Parsing:** the **first line only**; anything not starting `PREFER` or `AVOID` counts as "not
relevant" (A.6). Strip the model's stray end-of-text token (B).

### 9.2 Decision call (thinking off, ≤4 tokens, temperature 0.3)

Sees the **known task state, the remaining options and the standing directives**.

> You are working a task to reach its acceptance criteria. Choose which open option to take next. The
> instructions listed come from your own past experience: follow them. If two conflict, obey the AVOID.
> With no instruction, prefer the option most likely to reach the acceptance criteria, then the
> cheapest to start. Respond with ONLY the option's label letter.

**Parsing:** an **invalid or missing label takes the first remaining option** (A.6) — a definite,
deterministic fallback rather than a second call.

### 9.3 Rewrite call (thinking ON — the one place) — after a FAILED task only

Sees the **WHOLE attempt**: every choice, the options, **what its lessons said at each choice**, what it
picked, what happened; the final state; the outcome; the work wasted; the lessons it held.

> You just finished one attempt at a task. Below is the WHOLE attempt: every choice you faced, the
> options you had, what you picked and what happened, then the final state, the outcome, how much work
> you wasted, and the lessons you held going in. Work out which choices cost you the attempt or wasted
> work, and which lesson (if any) pushed you into them. Then rewrite your COMPLETE set of lessons for a
> DIFFERENT task of the same kind (same project and role, different request): keep the ones that still
> hold, merge ones that say the same thing, fix or DROP any that caused wasted work or contradict each
> other, add what is new. At most 8, most important first. Each lesson is an object with: 'when' — the
> trigger, worded like the option descriptions you are shown; 'lesson' — a direct instruction starting
> with PREFER or AVOID; 'prefer' and 'avoid' — the KIND of option the lesson says to prefer / avoid,
> each one of "investigate", "deliver", "verify", "repair", "configure", "escalate" or null. No
> identifiers, no labels. Answer with ONLY a JSON array [...].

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
it is the required output vocabulary, exactly as the maze prompt did.

### 9.5 Trial and adoption (A.8, C)

A rewritten set is a **candidate generation**, tried on the **same task with the same budget**. Adopt on
**equal or better** (ties adopt). Rank: **completed (fewer steps better) > out of budget > stuck**.
Only then does the pointer move (§6.3).

### 9.6 The parameter table (note 33594 §B) — with why each is easy to lose

| parameter | value | why it is easy to lose |
|---|---|---|
| temperature, directive | 0.3 | a "sensible" 0.0 makes the directives deterministic and removes the variation the A/B needs |
| temperature, decision | 0.3 | as above |
| temperature, rewrite | 0.2 | the only call where low variance is right |
| cap, directive | 32 tokens | a bigger cap lets the model restate the lesson instead of issuing one line |
| cap, decision | 4 tokens | a bigger cap lets it explain, and explanations get obeyed differently |
| options shown | **nearest six by known cost**, deterministic tie order, labels A–F | the tie order must be fixed or two runs show different labels |
| matching | per option top 2, de-duplicated by lesson text, option order (nearest first), cut to 4 | the *cut* is what bounds cost |
| match query | `"an option leads " + description tail` | the whole situation is the wrong query — the lesson is about what the option leads to |
| lesson text embedded | the **whole** record (cue + lesson + kinds) | embedding only the cue loses the kind that the filter uses |
| lessons per set | 8 | more than 8 and the cap of 4 lets the wrong lesson in |
| cue length | 200 chars | — |
| lesson length | 300 chars | — |
| kinds | normalised to the closed list; **unknown → none** | a typo'd kind silently becomes a lesson that can never match |
| directive context | options + **one** lesson only | adding state re-creates the full-prompt failure (§4.6: pasting the playbook scored 4/3/3 of 6) |
| decision context | known state + remaining options + standing directives | — |
| adoption | equal or better, ties adopt | a strict "better" never adopts and the set never improves |
| no pointer | no lessons | — |
| output hygiene | strip stray end-of-text token; first line only | — |
| rewrite trigger | **FAILED only** in v1; the maze reproduction keeps 1.5× | §5.3 |
| "most important first" | asked in the rewrite, **not used by matching**, logged | decided in §7.2 |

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
| **choice** | options offered (label, kind, description); generation used; lessons matched with similarity and stored rank; the pre-filter's decision; every directive issued; every directive **dropped, with the check that dropped it**; every option **removed, with the lesson id that removed it**; the pick; whether code picked; `abstained` + reason; wall clock; calls; tokens |
| **lesson** | matched, directive issued, dropped-by-check, followed, overridden, and the **task outcome** |
| **task** | choices, model calls, tokens, wall clock, abstentions with reason |
| **generation** | gen number, trials, adoption decision, score, which failure prompted it |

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

**So v1 arms the agent at code-created ALTERNATIVE sets only.** This is the faithful first target: the
options are enumerated by code, their kinds are known, and a wrong one has a real consequence — the
three properties the experiment's result actually depends on (note 33599's row 1).

**PARTS ranking is specified (§3.4) but NOT armed in v1.** It sits behind its own switch,
`JACK_REASONING_AGENT_PARTS`, default off, because it is unmeasured and because arming it would confound
the A/B: a single flag that changed both would make the effect unattributable.

`[belief]` The mining of Jack's own failed runs — "which decision preceded the failure" — is named as
the **confirmation** step that selects the A/B's task list (§12.2), not as the evidence for this
choice. It is not available to this page (the logs are not in the tree).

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

### 12.2 Design

- Two arms: **flag off** and **flag on**. Nothing else differs.
- **Two runs per task**, paired per task.
- **Pre-registered and hashed** before the run: the task list, the model, the environment, and the
  gates. The record's own discipline (the scored run was "fixed and hashed before the run", §4.7).
- **Gates: solve rate at least +5 points; wall-clock regression at most 15%.**
- Solve rate is the primary; wall clock is the veto — a gain that costs more than 15% of the run is not
  shippable when Jack's tasks already end on the time limit (§8.3).
- **Eval runs never write** (A.9), and the store is asserted empty at the start of a unit (B).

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

**Pass rule, concretely:** same model as the experiment (**DeepSeek Flash, thinking off**), **size 13
only**, **40 held-out mazes**, **2–3 replicates**, **12 training mazes**, checkpoints at **6 and 12**.
Expected: no-memory ≈48%, memory before training ≈ equal, memory after training ≈90%.
**Pass = at least +20 points, with before-training within 10 points of control.**

**If Jack's implementation cannot reproduce that, the port is wrong and nothing else is measured.**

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
| 7 | a rewritten set is a **candidate**: tried, adopted only if not worse; the **best** generation is kept and reverts go to it; rewrites are **capped** | v4: 29/30 fell to 23/30; §4.7: 12 scored below 6 |
| 8 | lessons are worded as **one directive per lesson at the choice**, never pasted wholesale into the prompt | §4.6 |
| 9 | with no live generation: **zero extra calls and byte-identical behaviour** | note 33599 |

Also carried: the **three prompts verbatim in structure** with only the domain words changed and the
output caps kept (§9.1–§9.3), and **the maze reproduction before any Jack A/B** (§12.4).

### 14.2 Part 2 — the twelve more tests (note 33594 §A), one each

| # | test | where specified |
|---|---|---|
| A.1 | **completing option taken by code:** an option satisfying the acceptance surface outright is taken with no model call, even if not among the options shown | §7.4.1 |
| A.2 | **single option = no model call, no agent call** | §7.4.5 |
| A.3 | **lesson pre-filter:** a lesson is used at a choice only if one of its declared kinds is among the options on the table; otherwise no directive call is made for it | §7.2.1 |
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

**Out of scope for this page:** the implementation of the subtask-kind list (its own issue, §3.1); the
classifier for unassignable kinds (§3.3, rejected for v1); a "wasteful" rewrite trigger for Jack
(§5.3); PARTS ranking being armed (§11.1).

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
| `crates/jack-core/src/planner.rs:72` | stagnation threshold | `pub const STAGNATION_REPEATS: usize = 3;` |
| `crates/jack-core/src/planner.rs:380/390` | budget pressure | `BUDGET_FIRE_FRACTION = 2.0/3.0`, `pub fn budget_pressure(…)` |
| `crates/jack-core/src/planner.rs:449/453` | the frontier | `pub struct Frontier {`, `pub stalled: usize,` |
| `crates/jack-core/src/planner.rs:489-490` | `TodoWrite` is the only writer of `running` | the known-limit comment |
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
