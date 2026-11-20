# Spec: what the planner and the stagnation detector must catch (#606)

**Area:** `area::core` · **Issue:** #606 · **Depends on:** #611 (Stage 2, merged !1615),
#609 §6 (the RFC's stagnation rule), #592 (the TB corpus), #605 (the turn record)
**Status:** **specified, not implemented.** Two of the three signals below do not exist in code;
the third exists but is **broken on the default path** (§6). Implementation is a later issue.
**Register:** none (no harness rung is assigned to this; it is a core-loop detector)
**Anchor:** every `crates/**` `path:line` below was re-read at `11d598d1a` (the `origin/main` tip
this page was written against). Every GitLab figure carries a bracketed source tag resolved in §8.

> **Clean-room:** Jack's own trial data and this repo's own documents only. No reference source was
> read and no reference CLI was launched for this page.

---

## 1. What this page settles, and what it does not

A planner split exists (`crates/jack-core/src/planner.rs`, armed from #611) and a stagnation
detector exists (§6). This page asks one question of both: **on the evidence we actually have, what
observable should they react to that they currently do not?**

It is a **specification of behaviour**, not an implementation. It fixes, for each signal:

- the observable,
- the threshold and why that threshold,
- the **counter-example that must not fire**, so the detector cannot become a noise source,
- how the behaviour is witnessed in a test.

It does **not** add a timeout, change `turn.rs` or `interactive.rs`, or implement a detector.
Where the current code is outright wrong, §6 says so and stops there.

---

## 2. The evidence recovered — and three things that are not recoverable

### 2.1 What the timeout census actually says

This is recoverable and is the load-bearing number set. From the #606 description [S1], independently
re-derived in #592 note 32603 [S2]:

| | value |
|---|---|
| denominator — failed-but-valid trials, both Qwen cells | **84** |
| of those, ended `AgentTimeoutError` | **55** (65.5%) |
| ceilings, task-specific | 900 s × **32**, 1800 s × **9**, 3600 s × **9**, 1200 s × **4**, 2400 s × **1** |
| of the 55, sitting exactly on 900 s | **32** |

Per-cell denominators [S2]:

| cell | results | valid | pass | failed-valid |
|---|---|---|---|---|
| `jack-qwen` | 89 | 58 | 3 | 55 |
| `jack-qwen-rerun` | 33 | 33 | 4 | 29 |
| **total** | **122** | **91** | **7** | **84** |

Ranked causes over the 84 [S2]: timeout **55** (65.5%), provider `HTTP 500` (Metal OOM) **15**
(17.9%), no exception file **5** (6.0%), provider sent no response in 600 s **4** (4.8%), image
content block unmappable **3** (3.6%), context overflow **1** (1.2%), nonzero exit **1** (1.2%).

**58 of 84 (69%) are harness/provider failures, not wrong answers.** That is the sentence that makes
this a detector problem and not a model-capability problem.

### 2.2 What was on disk at the kill — with an unresolved discrepancy

#606's own description [S1] and #592 note 32603 [S2] **disagree**, and the disagreement is not
reconcilable from the merged text:

| state at the kill | #606 description [S1] | #592 note 32603 [S2] |
|---|---|---|
| produced nothing (`summary.passed == 0`) | 23 | **29** |
| gradeable partial work (2–5 tests passing) | **22** | **22** |
| no verifier result | 4 | 4 |
| **sum** | 49 | **55** |

[S2]'s three buckets sum to the 55 timeout trials; [S1]'s do not. **The bucket that matters for this
spec — 22 trials had gradeable partial work — is the one both sources agree on.** The
"produced nothing" count is recorded here as **23 or 29, unresolved**; it is not used as a threshold
anywhere below, so the ambiguity never reaches a fixture.

The partial scores [S1], quoted because they show the work was real:

| task | tests passed at the kill |
|---|---|
| `cancel-async-tasks` | 5/6 |
| `custom-memory-heap-crash` | 5/6 |
| `llm-inference-batching-scheduler` | 5/6 |
| `portfolio-optimization` | 3/4 |
| `hf-model-inference` | 3/4 |
| `kv-store-grpc` | 5/7 |
| `circuit-fibsqrt` | 2/3 |
| `largest-eigenval` | 2/3 |

### 2.3 Not recoverable: a loop / same-action repeat distribution

**There is no timeout-census-plus-loop-metrics analysis attached to #611.** Issue #611 in this
project is *"Stage 2 — adaptive planner split (branch-triggered) + anti-stagnation"* [S3] — a
planner-split implementation issue whose acceptance criteria are the frontier-collapse rule, the
debounce, the quiet-check and a ≥3-repeat re-plan. MR !1615 [S4] is *"Completes #611: arm the
branch-triggered planner split in the CLI"*. Neither carries a timeout census or a loop-repeat
distribution; the census lives on #606 and #592 instead.

Consequently the following are **unknown — not recoverable from the merged evidence**:

- **Any measured distribution of "the same action repeated ≥ N times"**, and hence any measured
  percentile (median, p50, or "tail-50%") of repeat-run length. No such figure exists in the repo
  (`grep -rn 'tail-50\|tail_50'` → no match) or in GitLab issue/MR search.
- **What the ≥3-repeat loops looked like in the Qwen cells specifically.** Not derivable, because
  the timed-out trials left **no turn record at all**: on the Flash cell, all **13** timed-out trials
  held a byte-identical **2,317-byte** `agent/jack.txt` with zero stream-json events, while all
  **17** completed trials held the full frame group (`docs/spec/tui/stream-json.md:229`, the #605
  defect). On the Qwen cells, `jack.txt` carried zero stream-json events on **28 of 29** failed-valid
  rerun trials [S2]. A loop metric cannot be computed from a log that recorded no turns.
- **Steps / turns for the timed-out trials.** `step_results` is `null` on all 33 rerun results and
  `num_turns` appears on only 4 trials [S2]; on Flash, steps are recoverable on **44 of 89** valid
  trials and unrecoverable on the timeouts [S5]. #606 says the same: *"there is no per-turn record to
  say what Jack was doing when the clock ran out."* [S1]

**The one number the task brief expects and that this page therefore does not state is the repeated-action
rate.** The honest position is the RFC's: the ≥3 threshold is a **design value, not a measurement**.
RFC #609 §6 states the predicate as *"the same normalised subtask summary repeats ≥3× with no new
observation/artifact in between"* [S6], and #611's acceptance criterion restates it verbatim [S3].
It arrived at 3 by design, not from a distribution. §4.2 says what measurement would justify it and
what to do until then.

**The blocker is now fixed.** #605 (merged, !1568) made `--print --output-format stream-json` flush
per event, so a rerun *can* produce the loop record the timeouts never had [S7]. Until that rerun
exists, "not recoverable" is the truthful entry.

### 2.4 Two further figures that bound a wall-clock signal

| figure | source |
|---|---|
| Flash cell: **6** tasks Terminus passed and Jack failed — 4 `AgentTimeoutError` (at budgets 900, 900, 1800, 3600 s) and **2** wrong-output | [S5] |
| Observed step range on valid Flash trials: **10–154**; `mteb-leaderboard` **passed at 154**, so 53 is not a ceiling | [S5] |
| `ab-base` arm: **25** valid, **14** pass (mean 0.560); `ab-thinking-off`: 25 valid, **8** pass; timeout count **12 → 5** on thinking-off | [S8] |
| `train-fasttext` hit `AgentTimeoutError` at **3600 s** in both the base and done-check arms | [S8] |

---

## 3. What the two mechanisms do today

### 3.1 The stagnation detector

| behaviour | where |
|---|---|
| threshold constant, `= 3` repeats | `crates/jack-core/src/planner.rs:43` (`STAGNATION_REPEATS`) |
| the detector: `last_summary`, `last_evidence`, `repeats` | `crates/jack-core/src/planner.rs:345` |
| fold one step → `Progressing` \| `Repeating` | `crates/jack-core/src/planner.rs:363` (`observe`) |
| signal enum | `crates/jack-core/src/planner.rs:329` (`Stagnation`) |
| normalisation — whitespace-collapse, trim, lowercase | `crates/jack-core/src/planner.rs:406` |
| evidence = count of `Observation` + `Artifact` nodes | `crates/jack-core/src/planner.rs:416` |
| the summary it watches: a subtask's `summary`, else `content` | `crates/jack-core/src/planner.rs:447` |
| `Repeating` forces one planner inference even on a collapsed frontier | `crates/jack-core/src/planner.rs:308` (`decide`) |

**It detects exactly one thing today: the same *subtask summary text* recurring while the graph's
evidence-node count has not risen.** Not the same tool call, not the same action, not elapsed time.
The summary it compares is the `TodoWrite` mirror's `summary`/`content` field
(`crates/jack-core/src/planner.rs:447`), written through `crates/jack-tools/src/todo.rs:93`.

Reached from the live loop via `apply_planner_split` (`crates/jack-core/src/agent.rs:5025`) →
`planner_steer` (`crates/jack-core/src/agent.rs:4972`) → `PlanGate::evaluate`
(`crates/jack-core/src/planner.rs:582`).

### 3.2 The planner split, and its bound

| behaviour | where |
|---|---|
| spent only when the frontier branches | `crates/jack-core/src/planner.rs:246` (`branches`) |
| the loop's decision fold | `crates/jack-core/src/planner.rs:308` (`decide`) |
| never on the run's first request (`turns == 0`) | `crates/jack-core/src/agent.rs:5029` |
| at most 4 planner turns per run | `crates/jack-core/src/agent.rs:576`, checked `:5035` |
| the steer rides the meta-`User` channel | `crates/jack-core/src/agent.rs:571`, pushed `:5043` |

---

## 4. The specification

### 4.1 Mechanism A — the stagnation detector

#### The observable

**Repeated *action* with no intervening new evidence**, observed at the granularity the loop
actually has: the ordered pair (tool name, canonicalised argument vector) per assistant round.

Today's observable is the subtask **summary text** (`crates/jack-core/src/planner.rs:447`). That is
the wrong ruler for the failure #606 describes. A loop that re-issues the same `Bash` command while
the model rewords its todo item each cycle is invisible to a summary-text comparison, and a model
that keeps the todo text constant while doing genuinely different work is falsely flagged. The
existing ledger machinery already computes the right grouping — `crates/jack-core/src/progress_ledger.rs`
keys an action on `(name, args)` and collects the step indices it ran at
(`crates/jack-core/src/progress_ledger.rs:83-95`), rendering `N runs` from `steps.len()`
(`crates/jack-core/src/progress_ledger.rs:178`). **The detector should consume that grouping rather
than reinventing a weaker one.**

#### The threshold, and why

**Keep `3`** (`crates/jack-core/src/planner.rs:43`), and state plainly that it is a **design value
with no measured basis in the recovered evidence** (§2.3).

Why 3 is defensible as a design value:

- A repeat count of 2 is indistinguishable from an honest retry — the corpus contains 15 provider
  `HTTP 500` (Metal OOM) trials and 4 no-response-in-600 s trials [S2] where re-running the *same*
  action after an infrastructure fault is correct behaviour, and it must not be punished.
- The bounded spend already tolerates one wasted planner turn: `PLANNER_TURNS_MAX = 4`
  (`crates/jack-core/src/agent.rs:576`), so firing at 3 still leaves room to re-plan more than once.
- Firing on the **3rd** observation means the detector has seen the first action, one unproductive
  repetition, and then the repetition that establishes a loop — the earliest point at which "this is
  a loop" is a statement about the run rather than about one unlucky call.

**Why it must not be tuned now.** Picking any other number from the recovered data would be
inventing it: §2.3 shows no repeat distribution exists. The page therefore pins both the value **and
its unmeasured status**, so a later implementer cannot mistake 3 for a result.

#### What measurement would set the threshold properly

The rerun that #605 unblocked [S7]. Concretely, on trials with a flushed stream-json record:

1. For each completed valid trial, group tool calls by `(name, args)` exactly as
   `progress_ledger.rs` does.
2. Record the **maximum run length per trial** — the longest span of consecutive identical actions
   with no new `Observation`/`Artifact` node between.
3. Take the distribution over trials. Set the threshold above the **passing** trials' maximum and at
   or below the median of the **failing** trials' maximum.

That yields a number that is measured on both sides. Until it exists, 3 stands as a design value.

#### The counter-example that must NOT fire

Three, and each has a real trial behind it:

1. **An honest retry after an infrastructure fault.** The 15 `HTTP 500` (Metal OOM) trials [S2]: the
   same subtask, the same action, and a legitimate reason to re-run it. With new evidence between
   the attempts this must stay `Progressing` — which is exactly what `observe`'s evidence branch is
   for (`crates/jack-core/src/planner.rs:369-373`). **On the default path this branch is unreachable
   — see §6.1 — so today this counter-example fires falsely.**
2. **A single long-running build.** `compile-compcert` ran to its 2400 s ceiling with one command in
   flight [S2/S5]. One action, one step, no repetition — the detector must be silent, because there
   is nothing to repeat. `progress_ledger.rs:85-90` already refuses to count a call whose result never
   came back, which is the right posture.
3. **Reworded work.** The model renames its own subtask ("fix the parser" → "fix parser)") each
   cycle. Under the summary-text ruler this evades detection; under the *action* ruler it is caught.
   The counter-example here is the reverse direction: two genuinely different commands must not be
   collapsed because their summaries match, which is why the observable is `(name, args)` and not
   the summary.

#### How it is witnessed in a test

- **Positive:** one fixture graph, three successive rounds issuing the identical
  `(name, args)` with `evidence_count` unchanged → the third `observe` returns `Repeating` AND
  `decide` returns `Decision::Planner` even on a one-item frontier
  (`crates/jack-core/src/planner.rs:308`). The existing `a_changed_summary_starts_a_fresh_run`
  (`crates/jack-core/src/planner.rs:891`) is the shape to copy; the new arm must drive the *action*
  ruler, not the summary.
- **Negative 1:** identical actions with `evidence_count` *rising* between them → never `Repeating`,
  for any count. This is the honest-retry arm and it is the one §6.1 currently makes unrepresentable.
- **Negative 2:** three *different* actions in three rounds → never `Repeating`.
- **Negative 3:** one action with no result (the `compile-compcert` shape) → never counted, never
  `Repeating`.

---

### 4.2 Mechanism B — the planner, and the signal it lacks

#### The observable

**Accumulated wall-clock against the run's remaining budget.** The planner today is triggered only by
*frontier shape* (`crates/jack-core/src/planner.rs:246`) and by `Stagnation::Repeating`
(`crates/jack-core/src/planner.rs:318`). It has **no time dimension at all**, and neither does the
loop.

That is the gap the corpus points at. The agent loop has no run-level wall-clock deadline:
`AgentConfig` carries `max_turns: Option<u32>` and no duration field
(`crates/jack-core/src/agent.rs:84`), and the loop's end conditions are model-answered-without-a-tool-call,
`max_turns`, interrupt, or a stop gate (`crates/jack-core/src/agent.rs:3128`). The only clocks in the
tree are **per-call**, not per-run: `DEFAULT_STALL_SECS = 300` for mid-stream idle
(`crates/jack-core/src/tasks.rs:1325`) and `DEFAULT_TTFB_SECS = 600` for first byte
(`crates/jack-core/src/tasks.rs:1332`).

So when a 900 s harness ceiling killed 32 trials [S1], **nothing inside Jack could have known it was
near the ceiling.** Every one of the 55 timeouts was terminated by a clock Jack does not own and
cannot see. That is the mechanism the planner should be able to react to.

#### The threshold, and why

State the signal in the form the loop can act on, and keep the default off:

- **A fraction of a declared budget, not an absolute duration.** The ceilings are task-specific —
  900/1200/1800/2400/3600 s [S1] — so a fixed absolute number is wrong for most tasks, and #606 says
  so explicitly: *"the ceiling is not uniform, so 'raise the timeout' is a per-task question, not a
  global knob."* The signal must therefore be **fraction of the operator-declared budget consumed**,
  supplied by the caller exactly as `max_turns` is.
- **Proposed default: fire the planner at 2/3 of the declared budget**, and only when the frontier
  also shows no new evidence in the recent window. The 2/3 figure is chosen to leave one planner
  attempt plus a worker turn before exhaustion, mirroring why `PLANNER_TURNS_MAX` is 4 rather than 1
  (`crates/jack-core/src/agent.rs:576`). **It is a design value: no trial in the recovered corpus
  records a wall-clock-vs-progress trace, so there is no measured fraction to cite.** It must be a
  named constant and must not reuse `DEFAULT_STALL_SECS` or `DEFAULT_TTFB_SECS`, which answer
  per-call questions.
- **Declaring no budget must mean no signal.** With no budget declared the fraction is undefined and
  the mechanism is off — the same "unset is OFF" discipline `PlannerSettings::install_default` uses.

#### The counter-example that must NOT fire

1. **A linear task progressing normally.** One ready subtask, evidence rising, budget at 1/3 → no
   planner turn. The existing `a_linear_frontier_spends_no_planner_turn`
   (`crates/jack-cli/tests/planner_split_611.rs:334`) is the negative twin for the frontier half and
   must stay green.
2. **A long task with a large declared budget.** `mteb-leaderboard` passed at **154 steps** [S5]. At
   2/3 of a generous budget with real progress it must not fire; otherwise the signal punishes the
   only task in the corpus that shows long work succeeding.
3. **`train-fasttext` at 3600 s** [S8] — it timed out in *both* arms. A time-pressure re-plan cannot
   be credited with a task that never finished; the test must assert the signal fires *without*
   asserting it converts the task, or the arm becomes an unfalsifiable claim.
4. **A dead provider.** If the provider 500s or stops responding, the run is not making progress
   *because the provider is down*, not because the plan is wrong. Firing a planner inference into a
   dead provider spends a turn to learn nothing. The 15 `HTTP 500` and 4 no-response trials [S2] are
   this case; the signal must be suppressed when the previous call failed in the transport, not the
   task.

#### How it is witnessed in a test

- **Positive:** injected clock, a declared budget, the fake time advanced past 2/3 with
  `evidence_count` unchanged → `decide` returns `Decision::Planner`, and exactly one planner request
  reaches the scripted gateway. The `planner_split_611.rs` loopback-gateway driver
  (`crates/jack-cli/tests/planner_split_611.rs:221` `drive`, `:286`
  `a_branching_frontier_spends_a_planner_inference`) is the harness to reuse — it drives the real
  binary, not a `#[cfg(test)]` setter.
- **Negative 1:** no declared budget → zero planner requests, whatever the elapsed time.
- **Negative 2:** budget at 1/3 with evidence rising → zero planner requests.
- **Negative 3:** budget past 2/3 but the last provider call transport-failed → zero planner requests.
- **Negative 4:** the existing linear-frontier arm stays at zero (`:334`).

---

## 5. Why these two, and not a timeout increase

#606's own conclusion [S1] is that the fixable part is *not* "the model is slow": on 22 of the 55
timeouts Jack had gradeable work on disk, and 32 of the 55 sat on one 900 s value. Two of the three
mechanisms above are about the run knowing it is in trouble while it still has time to change plan;
the third (§4.1) is about recognising the loop that #611's §6 names. None of them raises a ceiling.
A ceiling change is a separate experiment and #606 sequences it after #605 so the retry is
diagnosable [S1].

---

## 6. Defects found in the current detector

Recorded because the specification above assumes a working detector, and today's is not one on the
default path. **Not fixed here.**

### 6.1 The evidence branch is unreachable on the default path — the detector cannot reset

`observe` resets the repeat run only when `evidence > self.last_evidence`
(`crates/jack-core/src/planner.rs:369`), and `evidence` is `evidence_count` — the number of
`Observation` and `Artifact` nodes in the graph (`crates/jack-core/src/planner.rs:416`).

- **`Observation` nodes are written in exactly one place in production**, `append_observation` in
  `crates/jack-core/src/graph_workers.rs:235`.
- That function is reached only through `run_graph_pool`, which **returns immediately when the pool
  size is ≤ 1** (`crates/jack-core/src/agent.rs:2186`), and the pool size defaults to **1**
  (`crates/jack-core/src/graph_workers.rs:106`; `DEFAULT_WORKERS = 1`,
  `crates/jack-graph/src/workers.rs:90`).
- **No code writes a `NodeKind::Artifact` at all.** The kind exists in the graph's validation
  (`crates/jack-graph/src/lib.rs:464`) and is read by `evidence_count`, but nothing produces one.

So with the graph pilot ON and its pool at one executor — the shipped default since #609 — 
`evidence_count(graph)` is permanently **0**. The
`evidence > last_evidence` branch never fires, and the only reset left is a *changed summary* — the
weaker ruler. An honest retry of the same subtask with genuine new evidence counts as a repeat, and
after three of them the detector says `Repeating`. **The counter-example in §4.1(1) is not merely
untested today; it is unrepresentable.**

### 6.2 The cheap guards are never armed in production

`CheapGuards` carries `paused_or_terminal` and `budget_exhausted`
(`crates/jack-core/src/planner.rs:147-151`) and is documented as running first, before any model
call. In production it is constructed only as `CheapGuards::default()`
(`crates/jack-core/src/agent.rs:4996`), i.e. **both fields false, always**. Nothing sets either field
outside `planner.rs`'s own tests. The budget guard the RFC describes does not exist on the live path.

### 6.3 The planner stops re-planning silently after four turns

`apply_planner_split` returns when `planner_turns_spent() >= PLANNER_TURNS_MAX`
(`crates/jack-core/src/agent.rs:5035`). The bound is right — it stops a stagnating run becoming an
unbounded one — but the *last* exhausted planner turn leaves no operator-visible signal, so a run
that has hit the ceiling looks identical to one that never needed a re-plan. The spec should require
that exhaustion be observable; the fix is not in this page.

---

## 7. What this page did not do

- No detector implemented, no timeout added, no token-ceiling changed.
- `crates/jack-cli/src/turn.rs` and `crates/jack-cli/src/interactive.rs` untouched: the two arming
  sites `with_planner_settings` (`turn.rs:2406`, `interactive.rs:1712`) and `with_planner_split`
  (`turn.rs:2420`, `interactive.rs:1723`) are read, not edited.
- The 23-vs-29 discrepancy in §2.2 is left unresolved rather than papered over.

---

## 8. Sources

Every number in this page appears above with a tag from this list. Nothing is restated from memory.

| tag | source, as read |
|---|---|
| **S1** | Issue **#606** description, `glab api projects/13/issues/606` — *"Qwen TB trials: 55 of 84 failed-valid trials die on the agent timeout ceiling, and 22 had gradeable work on disk"*: the 55/84 (65.5%), the ceiling table (900×32, 1800×9, 3600×9, 1200×4, 2400×1), the 32-on-900s note, the 23/22/4 split, the 22-vs-55 argument, and the partial-score table. Read 2026-11-19. |
| **S2** | Issue **#592** note **32603** *(ihubanov, 2026-11-18T04:26Z)*, `glab api projects/13/issues/592/notes` — the re-measured denominators (89/58/3/55, 33/33/4/29, 122/91/7/84), the ranked-cause table, the 29/22/4 output-file table, `exception_info` null in all 89, `jack.txt` zero events on 28 of 29, and the explicit "steps/turns not determinable" clause. |
| **S3** | Issue **#611**, `glab api projects/13/issues/611` — *"Relates to #609: Stage 2 — adaptive planner split (branch-triggered) + anti-stagnation"*, §6 anti-stagnation text and the acceptance criterion *"a ≥3-repeat-with-no-new-observation loop triggers a forced re-plan"*, plus the §9 measurement clause ("loop / stagnation rate"). State `closed`, closed by !1615. |
| **S4** | Merge request **!1615**, `glab api projects/13/merge_requests/1615` — *"Completes #611: arm the branch-triggered planner split in the CLI"*, merge commit `11d598d1a130d0d8d01a9bbd7d34d2024e8739fe`, merged 2026-11-18T21:57:50Z. Files changed: `crates/jack-cli/src/turn.rs`, `crates/jack-cli/src/interactive.rs`, `crates/jack-cli/src/generated/self-map.json`, `crates/jack-cli/tests/planner_split_611.rs`, `crates/jack-graph/src/lib.rs`. |
| **S5** | Issue **#592** note **32637** *(2026-11-18T04:22Z)* — Flash head-to-head, the 6 Terminus-pass/Jack-fail tasks with their budgets and wall times, steps recoverable on 44 of 89 valid trials, the 10–154 step range, `mteb-leaderboard` passing at 154. |
| **S6** | Issue **#609** (RFC), `glab api projects/13/issues/609` — §6 anti-stagnation predicate *"the same normalised subtask summary repeats ≥3× with no new observation/artifact in between"*; §3 frontier-collapse rule. |
| **S7** | Issue **#605** (closed 2026-11-18T13:33Z) + MR **!1568** (merged) — stream-json frames flushed as they happen; `docs/spec/tui/stream-json.md:226-232` for the 13-timed-out / 2,317-byte / 17-completed measurement. |
| **S8** | Issue **#592** note **32826** *(2026-11-18T13:25Z)* — the `ab-base` / `ab-thinking-off` / `ab-donecheck-on` arms (25 valid each; 14 / 8 / 10 passes), the `12 → 5` timeout fall, and `train-fasttext` timing out at 3600 s in both arms. |
| **repo** | All `path:line` citations re-read at `11d598d1a` in this worktree; every one resolves (see §9). |

---

## 9. How this page was verified

- **Citations resolve.** Every `crates/**` `path:line` above was re-read after the page was written,
  at `11d598d1a`, and the quoted behaviour confirmed on that line. Tests named in §4.1/§4.2 were
  located by `#[test]` line number in `crates/jack-core/src/planner.rs` and
  `crates/jack-cli/tests/planner_split_611.rs`.
- **Gates.** `ops/docs-gate.sh` exits **0** on this tree. `ops/provenance-build.sh` regenerates the
  `core` rollup from the new fragment and does not drift.
- **Numbers.** Each figure carries a §8 tag; no figure is quoted from memory. Two figures are
  deliberately **absent** because they are not recoverable (§2.3): the repeated-action rate and any
  percentile of repeat-run length. Their absence is stated, not filled.

---

## 10. #645 amendment — the done-check fixes must not trade wrong-done for timeouts

This page's §2 census is the reason this section exists. **55 of 84 failed-valid trials (65.5%) were
the ceiling, not a wrong answer**, so a fix that makes Jack refuse to declare done must be read
against that population or it can move losses rather than remove them. The design lives in
`docs/spec/core/task-acceptance-surface.md` §#645 (A.1–A.5); this section fixes only the
**measurement** the design has to satisfy.

### 10.1 The trade, stated as a predicate

For a paired run (same tasks, fix off vs fix on):

- **the fix works** when declared-done-but-failing falls **and** ceiling endings do not rise by more
  than that fall;
- **the fix is a wash** when declared-done falls and ceiling endings rise by the same amount — the
  wrong-done moved into the timeout column, and the pass rate cannot tell them apart;
- **the fix is a regression** when ceiling endings rise with no fall in declared-done.

Neither column exists today as a number a paired run can read, which is why both changes below are
required. This is a measurement defect, not a behaviour defect.

### 10.2 Jack side — the cause is already known and is being thrown away

`TurnOutcome::failure_detail` (`crates/jack-core/src/stop.rs:60`) already produces a distinct
plain-English sentence per non-`EndTurn` outcome — turn limit (`:63`), gate prevention (`:67`),
verification budget (`:71`), child bound (`:79`, tagged `child-bound:`), degenerate reply. That
sentence is emitted on the UI/transcript path.

The `--print` / stream-json terminal frame does **not** carry it. `emit_result`
(`crates/jack-cli/src/turn.rs:3175`) maps four different outcomes into one token: `MaxTurns`,
`StopCondition`, `StopGatePrevented`, `BudgetExhausted` and `ChildBound` all become
`StopReason::Error` (`turn.rs:3189`–`:3196`). So a trial record cannot distinguish "ran out of turns"
from "the gate gave up" from "the verification run spent its budget" — exactly the collapse that
made the `ab-donecheck-on` arm's loss unreadable in `conformance/ab/harness-ledger.md`.

**Fix, and it needs no new outcome:** carry the existing `failure_detail` on the terminal frame,
under its existing plain-English tagging convention (the `child-bound:` precedent, `stop.rs:79`). The
stop-reason vocabulary stays as it is — the #145 rule forbids wire spellings in displayed text, and
this is a *cause* field beside the reason, not a replacement for it. Then a paired run counts ceiling
endings by cause without a schema change, and the existing arms become re-readable retroactively.

**Test.** Four runs ending for four different causes (turn limit, gate prevention, verification
budget, child bound) each emit a terminal frame whose cause is distinct and whose stop reason is
unchanged; and a run that ends `EndTurn` emits none. The negative arm: revert the carry and four
causes collapse to one, which is the current defect, asserted as the failing shape.

### 10.3 Harness side — one record is genuinely new

`AgentTimeoutError` is raised by the benchmark harness when the trial's own wall clock expires. It
is **outside Jack**: no field Jack emits can carry it, and a run killed mid-turn may emit no terminal
frame at all (the pre-#621 shape, `turn.rs:3245`–`:3252`). So the trial record must carry it, and the
harness ledger must distinguish, per trial:

| value | meaning | who can report it |
|---|---|---|
| `declared_done` | Jack ended `EndTurn` and the graded check failed | the harness (it grades) |
| `judge_unreachable` | the done-check refused because no judge answered (acceptance page A.2) | Jack's cause field, 10.2 |
| `ceiling` | the trial's wall clock expired | the harness only |
| `stopped_early` | Jack ended `EndTurn` with no proving artifact while budget remained (acceptance page A.4) | Jack's cause field, 10.2 |

`judge_unreachable` and `stopped_early` are Jack's; `declared_done` and `ceiling` are the harness's.
Stating which side owns each value is the point: a run cannot be scored on a fact only the other side
observed, and the earlier arms tried to.

### 10.4 What this page does not change

No detector, no threshold, no turn limit (§1's scope survives). §2's census is not re-derived here.
The one claim §3.2's "steps/turns not determinable" clause affects is unchanged: this section
measures **endings**, not step counts.
