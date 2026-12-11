# Spec: the child progress bound — a child that keeps reading is stopped and reports

**Area:** `area::agents` · **Issue:** #441 · **Status:** spec + failing gate (implementation
pending, H-15) · **Register:** `docs/harness-implementation-plan.md` H-15 (gap `B13`)
**Design source:** `docs/AGENTIC_HARNESS_SPEC.md` §12.1 (operator-authored target spec).
**Reference oracle:** **none — UNOBSERVED.** See §6. This is Jack's own bound, not a reproduction
of reference behaviour.

> Clean-room: no reference source was read and no reference CLI was launched for this page. The
> reference's sub-agent execution bytes were never captured (`docs/spec/agents/skills-subagents-teams.md`
> §2.3 / §4), so every claim below is either (a) a measurement of this repo's own code/tests, or
> (b) the target design in `docs/AGENTIC_HARNESS_SPEC.md` §12.1. Nothing is attributed to the
> reference.

---

## 1. The incident this bound must stop

GitLab #441, observed 2026-11-02 on build `g209d2404` (has !1037, not !1051):

| Observable | Value |
|---|---|
| child wall-clock | **9408 s** (2 h 36 m 48 s) |
| child tool calls | **1094** |
| file edits / commit / diff | **none** (worktree shows only resets and fast-forwards to main) |
| child end | mid-survey, a message about fast-forwarding |
| lead-visible signal while it ran | **none** — the lead's status row showed progress throughout |

Expected (`#441`): *"a child that has not edited anything after a bounded effort stops and
reports, and the lead notices."*

### 1.1 Why the existing bounds did not catch it

Jack already has a read budget (`crates/jack-core/src/read_budget.rs`, #373/#378/#385/#390). It is
necessary but **not sufficient** for this shape, and the incident is the proof:

- **It exempts read-only children.** `read_budget_refusal` returns early when the child holds no
  write tool (`has_write_tool` false): "writing it now" is unactionable for an `Explore`/`Plan`
  child, whose job is reading. A read-only child is therefore never refused. (The one request-time
  nudge still rides its requests; a nudge is not a stop.)
- **It does not count non-read, non-edit calls.** A `git reset`/`fetch`/fast-forward is a
  **mutating shell** call: it is not a read (so it does not increment the read budget) and not a
  `Write`/`Edit` (so it does not reset the window — only `Write`/`Edit`/`MultiEdit`/`NotebookEdit`
  do). The window therefore never advances toward a trip, whatever the child does that is neither a
  read nor a file edit. The incident reports exactly that shape — no edit, no diff, a worktree whose
  only movement is resets and fast-forwards to main.
- **There is no wall-clock bound at all**, and no signal to the lead while a child runs. A child can
  therefore run for hours and look healthy from outside.

The bound below is the **outer wall** for every child. The read budget stays as the inner,
per-read-streak detector; neither replaces the other.

---

## 2. The bound — two judge-free hard caps, first boundary wins

Both caps are computed only from signals the harness already has: the child's transcript (tool-use
count), the child's spawn instant (elapsed time), and the current tool-round boundary. There is **no
semantic judgement of "progress"** in the mandatory bound.

| Axis | Predicate (evaluated at every tool-round boundary, before the next model request) | Default |
|---|---|---|
| **A — wall-clock child lifetime** | `now - spawned_at >= MAX_WALL` | **2700 s** (45 min) |
| **B — total tool-call budget** | `tool_uses(transcript) >= MAX_CALLS` | **600 calls** |

- `tool_uses` is `crate::read_budget::tool_uses` — every `ToolUse` block in the child's transcript,
  whatever the tool (the same unit as the #390 verification budget).
- **Which trips first.** The two caps are co-equal and checked at the same point, so the **first
  boundary at which either holds** is a trip. On the #441 numbers (9408 s / 1094 calls ≈
  8.6 s per call) the **wall-clock cap trips first**, at ~2700 s ≈ call 314. The call cap alone
  would trip at 600 calls ≈ 5160 s, i.e. ~41 min later. The wall-clock axis is load-bearing
  precisely because a slow model can spend hours in few calls; the call cap is load-bearing for a
  fast tight loop. Neither subsumes the other, which is why both are hard caps.
- **Defaults are the §12.1 values** (600 calls / 45 min). They are constants, not guesses.
- **Operator overrides for tests and ops**, in the same shape as `JACK_READ_BUDGET`: set
  `JACK_CHILD_MAX_TOOL_CALLS` / `JACK_CHILD_MAX_WALL_SECS` to a positive integer to change one cap
  for a run. Unset, unparseable, or zero keep the default — a bad override must never disarm the
  bound. The gate (§7) uses the call override so it can trip in milliseconds.
- **A trip is a checkpoint, not the end (#106).** The operator's standing rule is *a budget must
  never stop the job*: on the incident, a child tripped the request cap mid-task, wrote up nothing
  usable, and stopped, so the work sat undone until the supervisor spotted it 18 minutes later. A
  trip therefore **renews** the window and the child continues; only once the renewals are spent
  does it settle into the §3 write-up and stop. The caps above bound a single window; §3.2 pins the
  whole-run ceiling so continuation cannot become unbounded.

### 2.1 Scope — which children

Every child run (`AgentConfig.agent_id.is_some()`), **including a read-only child**
(`Explore`/`Plan`) and every `agent_type`. The **lead** (`agent_id: None`) is not bounded by this:
reading widely is its job (it keeps the #385 soft nudge). A child that legitimately needs longer
runs a fresh spawn; the user can raise the operator override.

### 2.2 Axes considered and rejected as the mandatory bound

| Candidate | Why not the mandatory bound |
|---|---|
| `N` consecutive calls with no *mutating* tool call | A read-only `Explore`/`Plan` child has no mutating call by design — the predicate would stop its normal work. |
| `N` consecutive calls with no filesystem change | The incident's `git reset --hard`/fast-forward **does** change files (it reverts them), so this reads a reset loop as progress. |
| Token budget | A tight cheap loop can burn few tokens; a legitimate thorough read can burn many. Not a bound on the failure. |
| Repeated-identical-read detector | Useful as a *suspicion* trigger (the §12.1 judge path, §8), but it is a semantic/structural judgement and cannot be the judge-free wall: varied reads are the incident's dominant shape. |

The existing #373 read budget remains the inner detector for read-capable children; the hard caps
are the outer wall for all children.

---

## 3. Child behaviour on trip (exact)

A trip has **two outcomes, in this order**. The first is the normal one; the second is the
fallthrough once it is unavailable.

### 3.0 Outcome 1 — continue (the default, #106)

A trip is read as a **checkpoint**, not an end. At the tripping boundary the child is continued with
its budget raised, and the work carries on:

1. **The window doubles on every axis**, and the counters are not reset — a raised cap is compared
   against the same run-long totals, so the next boundary is a real distance away. `MAX_RENEWALS`
   (2) bounds the raising, which is what keeps the run finite (§3.2).
2. **The advertised tools are handed back.** The trip's write-up turn had cleared them (§3.1), so
   they are rebuilt — from the selector's live loaded set when one exists, otherwise from the full
   catalogue. A child continued with no tools would trip again the moment it asked for one.
3. **The child is told, in one meta message**, which cap it hit, that it is being continued rather
   than stopped, and how many continuations remain:

   ```
   <child-bound>
   The <axis> was reached (<reason> at the trip) but the task is NOT finished, so you are being
   CONTINUED rather than stopped — the budget has been raised and your tools are back
   (continuation <n> of <MAX_RENEWALS>). Carry on with the work now. Spend the new window
   differently from the old one: a budget that expires twice the same way stops the run.
   </child-bound>
   ```

4. **The run does not end.** No `ChildBound` outcome is produced and no note is appended — the child
   keeps going and, if it finishes, ends `EndTurn` like any other. The lead sees the continuation as
   an `observer` notice and a debug line, not as a result.

### 3.1 Outcome 2 — stop and report (when the renewals are spent)

When a trip arrives with no renewals left, `child-bound` is entered and these steps run.

1. **No further tool runs.** The loop stops dispatching tools immediately. A tool call the model
   already emitted in the tripping round is answered (pairing is preserved), then no new round is
   offered tools.
2. **Exactly one write-up turn, with no tools offered.** The child is given one final model call
   whose request carries **no tool definitions**, with this meta instruction:

   ```
   <child-bound>
   You are being stopped because <reason>. Write up what you actually established — concrete
   findings with paths, lines, and values — then what is unknown. Do not plan further or claim
   anything you did not see.
   </child-bound>
   ```

   `<reason>` is one of the two exact machine tags in §3.3.
3. **Partial output is preserved, never replaced.** The write-up is the child's report. If the
   write-up turn fails, or returns no text, the **last substantive assistant text** the child wrote
   is returned instead (the existing `final_report` salvage path). Either way the bound note (§4) is
   **appended** to that text — the lead gets the findings *and* why they stopped.
4. **Terminal outcome is a bound stop, not a completed turn.** The child's run outcome distinguishes
   it from `EndTurn` (implementation choice: a new `TurnOutcome` variant, or a named
   `BudgetExhausted`-style outcome; the **observable** is the lead-facing note in §4, which is what
   this spec pins).
5. **Fail-open.** If the bound machinery cannot run, the child continues; the caps are computed
   locally from a counter and an `Instant`, so in practice they cannot fail. A write-up-turn failure
   still returns the salvaged partial report.

### 3.2 The whole-run ceiling (why continuing is still finite, #106)

Continuation must not mean "unbounded". Three limits pin it, and the third is the one that matters:

- `MAX_RENEWALS` (2) caps continuations, so the caps in force double at most twice: the whole-run
  ceiling is `2^MAX_RENEWALS ×` the cap the run started with (a 600-call window ends by 2400 calls,
  a 45-min clock by 3 h). Proportional to the cap the caller chose, not to a fixed default — an
  operator override or a tightened subtask budget sets both the window and the ceiling.
- The renewals are only spent by trips, so a child that trips rarely never reaches the ceiling early.
- **A stalled child is not continued at all.** If the no-progress stall ruler has fired
  (`consecutive_no_progress() > 0`), continuing would just spend another window on a child going
  nowhere, so the trip goes straight to the §3.1 stop. The stall arm owns that verdict; the bound
  only records it.

The child is also told to *spend each window differently*, and a continued child ends `EndTurn` with
its work done rather than reporting it as finished — that is the whole point of the rule.

### 3.3 The exact reason strings

| Axis | `child-bound:` tag | Human reason (child-facing and lead-facing) |
|---|---|---|
| Wall clock | `child-bound:wall-clock` | `wall-clock limit reached: <elapsed>s elapsed (limit <limit>s)` |
| Tool calls | `child-bound:tool-calls` | `tool-call limit reached: <calls> tool calls (limit <limit>)` |

The tag is stable and greppable; the counters are the values **at the boundary that tripped**, not
the final transcript totals. A continuation quotes them at its own trip, so on a renewed cap the
number is the renewed one (a second trip at a 1200 window reads `1200 tool calls (limit 1200)`).


---

## 4. What the lead observes

The `Agent` tool's `tool_result` for the spawn is the child's partial report with the bound note
**appended**:

```
<child write-up, or the salvaged last substantive text>

[child bound reached — child-bound:tool-calls (limit 600); 600 tool calls, 61s elapsed. Treat the
text above as PARTIAL findings: this is what the child established before it was stopped.]
```

The note always carries: the `child-bound:` tag (which axis), the counters at trip (tool calls and
elapsed seconds), the limit, the "PARTIAL findings" phrase, and the partial artifact location — for
a **background** spawn whose task owns an output file, the note names that path; for a **foreground**
spawn the partial text is this result, and the note says so.

The lead can distinguish the three terminal shapes without guessing:

| Shape | `is_error` | Transcript / result | Terminal |
|---|---|---|---|
| **finished** | `false` | the child's report | normal `EndTurn` |
| **stopped by a bound** | `false` | report ends with `[child bound reached — child-bound:…` | the bound outcome |
| **errored** | `true` (or `subagent failed: …`) | the harness error | `Err` / aborted |

A bound stop is **not** a harness error: the spawn succeeded and produced a usable partial report.
Marking it `is_error` would make the lead treat real findings as a failure. The `child-bound:` tag
is what makes it impossible to read as completion.

---

## 5. Interaction with existing mechanisms (do not contradict)

| Mechanism | Interaction |
|---|---|
| #373/#378 read budget | Inner, per-read-streak detector; unchanged. The hard caps sit above it. A write-capable child still gets the refusal + report request first; the hard caps are the wall if it ignores that. |
| #385 lead nudge | Lead-only; the lead is never bounded by §2. |
| #390 verification budget | Unchanged and authoritative for `verification` children (every tool call, hard stop at 40, report request). The §2 caps are an *additional* outer wall and cannot make a verifier run longer. |
| `max_turns` | Unchanged. It bounds model round-trips; §2 bounds calls and elapsed time. A child with `max_turns: None` is still bounded by §2. |
| `TaskStop` / cancellation | Unchanged: an explicit stop still wins immediately; the bound is for a child nobody stopped. |
| #434 fold fix (!1037/!1051) | Orthogonal. Folding preserves in-turn progress; it does not bound a child's lifetime. |
| `docs/AGENTIC_HARNESS_SPEC.md` §12.1 | This page **implements its judge-free half** (hard caps, write-up turn, appended PARTIAL note). The judge-based suspicion triggers (§12.1) remain **H-15 remainder** — see §8 — and are not required for the bound to fire. |

---

## 6. Reference status — UNOBSERVED

**No fixture pins any reference lifetime, call, or token bound for a child, and no reference
sub-agent execution was ever captured.** The nearest observable evidence is the `Agent` tool's
**model-facing schema only** (`conformance/fixtures/agents/tools-agents.json`): the parameters
`description`, `prompt`, `subagent_type`, `model`, `run_in_background`, `name`, `team_name`, `mode`,
`isolation`. The captured description says each invocation starts fresh and a name is addressable
while running; it says **nothing** about a cap, a stop reason, or partial-output semantics.
`docs/spec/agents/skills-subagents-teams.md` §2.3/§4 and `docs/provenance/agents.md` record the
subagent execution round-trip (`tool_use` → spawn → `tool_result`) as explicitly **not
observation-backed**.

Therefore:

- This is a **Jack divergence-by-design**, derived from `docs/AGENTIC_HARNESS_SPEC.md` §12.1 and
  register item H-15 (`docs/harness-gap-analysis.md:55` records gap `B13` as **ABSENT**: "No hard
  caps (600 calls / 45 min), no sliding window, no write-up turn").
- **NOT measured:** any reference wall-clock/call/token limit; any reference stop-reason string; any
  reference partial-output or lead-notification shape; any reference "stuck" judge behaviour. None
  of these is claimed.

---

## 7. The failing gate (RED today for the missing behaviour)

The gate is a Rust test, `#[ignore]`-marked per the repo's established known-red mechanism (the same
shape as `crates/jack-cli/tests/tui_pty.rs`'s tracker rows), so it does not redden a required CI job:

- **Test:** `crates/jack-core/src/agents.rs` →
  `agents::tests::a_read_only_child_that_never_edits_is_stopped_by_the_child_bound`
- **Shape:** a scripted child with **no write tool** issues one read-only call per round and never
  edits (the incident's read-only shape, which the #373 budget deliberately exempts). The call cap
  is set to 5 via `JACK_CHILD_MAX_TOOL_CALLS`. Today the child makes all its scripted calls and ends
  with its own text; the lead-facing result carries **no** `child-bound:` note. The assertion on
  that note is the red.
- **Compiles today** (it uses only existing types plus the env override), so it is RED for the right
  reason — **missing behaviour, not a compile error**.
- **Run it on demand** (Jetson only; this host does not compile):

  ```sh
  cargo test -p jack-core --lib \
    agents::tests::a_read_only_child_that_never_edits_is_stopped_by_the_child_bound \
    -- --ignored --nocapture
  ```

- **CI wiring is a follow-up:** remove the `#[ignore]` once §2–§4 are implemented, so the row
  becomes a live required test. Until then it is runnable on demand and skipped by the suite.

---

## 8. Implementation notes and follow-ups

- **Judge-free half only.** This slice is deliberately the part of §12.1 that needs no judge: hard
  caps, the one write-up turn, and the lead-facing PARTIAL note. H-15's judged suspicion triggers
  (failing-repeat streak, error flood; "stuck or narrowing in?" at P ≥ 0.7, at most 3 asks) remain
  open in H-15 and must not weaken the hard caps.
- **Counters.** `tool_uses` already exists (#390); elapsed time is `Instant` from spawn. No new
  accounting is needed beyond a per-child spawn instant and the existing transcript.
- **No new output file.** A foreground child's partial text is the tool result; a background child
  already has an output-file path at launch. The note names whichever applies.
- **Signal to the lead while running is out of this slice.** §4 makes the stop visible at terminal.
  A live progress/idle signal to the lead (the incident's "lead's status row showed progress
  throughout") is an orchestration concern tracked with H-15/H-18; it does not replace the bound.

---

## 9. Observations index

| Observation | Evidence | Established by |
|---|---|---|
| Incident: 9408 s, 1094 calls, no edit/diff, no lead signal | GitLab #441 description (2026-11-02, `g209d2404`) | the reported incident |
| `Agent` model-facing schema has no bound parameter | `conformance/fixtures/agents/tools-agents.json` | captured `POST /v1/messages` body (reference schema only) |
| Reference subagent execution is not captured | `docs/spec/agents/skills-subagents-teams.md` §2.3/§4; `docs/provenance/agents.md` | repo's own non-coverage record |
| Target design: hard caps 600 calls / 45 min; one tool-free write-up turn; appended PARTIAL note | `docs/AGENTIC_HARNESS_SPEC.md` §12.1; `docs/harness-implementation-plan.md` H-15; `docs/harness-gap-analysis.md:55` | operator-authored target spec (design, not observation) |
| Existing read budget exempts read-only children and counts only reads | `crates/jack-core/src/read_budget.rs` (`has_write_tool`, `is_read_only_call`) | this repo's code + tests |
| The gate is RED today for the missing note | `crates/jack-core/src/agents.rs` test (§7) | on-demand run (Jetson) |
