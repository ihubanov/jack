# Agentic harness — implementation plan and task register

**Scope.** Builds `docs/AGENTIC_HARNESS_SPEC.md` into Jack. Companion document: `docs/harness-gap-analysis.md`, which measures what exists today and names what has no spec yet. Gap IDs (`A1`, `B4`, `C2`, …) in this plan refer to that file.

**Why this file exists.** The operator's instruction: *"The plan needs to have task tracking, so we don't lose track and have it completely implemented."* So this is a register, not an essay. Every work item has a stable ID that never changes or gets reused, an owner, an explicit exit test, and a status that only moves forward through the table below.

---

## 1. Task-tracking protocol

**SAGE is the single task store. A task is never deleted; it moves by status** (operator ruling `143cabe`). This file is the *register* — the stable ID, the dependency, and the exit test. SAGE holds the live card. The two are reconciled, never substituted for one another.

| Field | Rule |
|---|---|
| **ID** | `H-nn`, assigned once, never reused even if the item is dropped. A dropped item stays in the table with status `WONT` and a reason. |
| **SAGE card** | One card per `H-nn`, created with an `idempotency_key` of the ID so a retry cannot double-open it. The card title begins with the ID. |
| **Status** | `TODO` → `SPEC` (waiting on the operator's spec) → `READY` → `DOING` → `GATED` (code landed, gate not yet green on main) → `DONE` → or `WONT`/`BLOCKED`. |
| **DONE requires** | the gate named in *Exit test* is green **on main**, and the behaviour was demonstrated by running the shipped binary. A green MR pipeline is not DONE — `GATED` is. |
| **Accounting** | A status may only change with the evidence that justifies it cited in the SAGE card. "Looks done" is not a transition. |
| **Lost-work guard** | The register is reconciled against the SAGE board at the start of every supervision shift; a card with no ID or an ID with no card is itself a defect to report, not to quietly fix. |

**Progress is reported as four numbers only:** `DONE / GATED / in-flight / not-started`. Percentages are banned — they hide which half is the hard half.

---

## 2. Sequencing rationale (read before reordering)

Three facts drive the order, and all three are measurements, not preferences:

1. **The judge (A1) has fifteen dependents.** Build it first or build fifteen heuristics the spec already says are worse. Nothing in Phase 2+ that needs a meaning-decision may start before `H-01` is DONE.
2. **Context management (A2) decides whether Jack survives a long session.** Every other feature can look perfect in a short demo and still leave the harness unusable on the first real task. It is Phase 1, not "later".
3. **The task framework (A3) is the substrate for workers and all three safety guards.** Guards do per-worker bookkeeping on a registry that does not exist, so they cannot precede it.

Everything the operator can *feel* (the TUI, C1) is deliberately **not** gated behind any of this — it runs as a parallel track, because the usability bar is his and it is already partly built.

---

## 3. The register

### Phase 0 — specs the operator owes (blocking, cheap to unblock)

| ID | Item | Gap | Owner | Status | Exit test |
|---|---|---|---|---|---|
| H-00 | Track the spec in git | — | supervisor | **DONE** | `docs/AGENTIC_HARNESS_SPEC.md` on main — verified present at `3d5ba138` (MR !317 merged `001e2c20`, 2026-10-14) |
| H-01S | Spec: judge client contract against this gateway | A1 | operator | SPEC | a written §8 addendum naming the API that constrains output to one token |
| H-02S | Spec: provider plurality (OpenAI + Anthropic) | C2 | operator | SPEC | #206 has a spec page, not just my ruling |
| H-03S | Spec: brain-ownership rule | C3 | operator | SPEC | "provably Jack's own node" defined gate-ably |
| H-04S | Spec: the TUI contract | C1 | operator | SPEC | resolves §20-out-of-scope vs the usability bar |
| H-05S | Spec: CLI surface per-flag disposition | C4 | operator | SPEC | every one of 52 flags + 8 subcommands classified |
| H-06S | Spec: config file, precedence, persistence | C5 | operator | SPEC | the wrapper becomes deletable |
| H-07S | Spec: transcript/session on-disk format | C6 | operator | SPEC | resume + rewind defined |
| H-08S | Spec: workspace trust | C7 | operator | SPEC | record format + what untrusted may do |
| H-09S | Spec: conformance/evidence strategy | C8 | operator | SPEC | what counts as proof per behaviour |
| H-10S | Spec: error taxonomy + voice | C9 | operator | SPEC | exit codes + vocabulary |
| H-11S | Spec: release/install/update | C10 | operator | SPEC | install.sh may not clobber the wrapper |
| H-12S | Spec: local observability | C11 | operator | SPEC | log destinations + redaction |
| H-13S | Spec: constant ownership (§18) | C12 | operator | SPEC | which of ~200 are invariants |
| H-14S | Decisions on the eleven §19 unknowns | C13 | operator | SPEC | one line each |

*Nothing below is blocked on all of Phase 0 — only on the specific spec named in its row.*

### Phase 1 — keystones

| ID | Item | Gap | Dep | Owner | Status | Exit test |
|---|---|---|---|---|---|---|
| H-01 | Calibrated judge service — **port the hunch client** | A1 | H-43 **(confirmed)**, H-60 | core | **DOING** — client half landed (#221/#224) | live-gateway probe with a budget large enough to reach the answer (measured: `max_tokens: 2048`): `choice` / `json_schema` / `grammar` each return exactly the constrained literal; the short-answer case (1–2 tokens) is a known-negative control that must NOT be scored as failure; a null-on-timeout case; both answer orders |
| H-02 | Token estimation fallback — **the port names this as Jack's to supply** | B23 | — | tools | **DOING** | gate asserting the per-block sums and the 2,000-flat image constant |
| H-03 | Thresholds + **hard ceiling** (§5.1) — the floor under virtualization | A2 | H-02 | tools | **DOING** | gate on each threshold boundary, incl. the negative-clamp |
| H-04 | Full compaction + nine-section summary | A2 | H-03 | core | **WONT** — superseded by operator ruling 2026-10-17 (`docs/operator-decisions.md:994-1004`): dynamic memories replaces conversation compaction (M13). The deviation's written reason is this cell, as `docs/operator-decisions.md:1005` requires. Reversible only on the operator reversing that ruling. | a session driven past the threshold compacts and continues; transcript on disk byte-identical |
| H-05 | Micro-compaction | A2 | H-03 | core | TODO — overlaps the jack-dynmem byte release (R1), which stubs tool-result payload string values. Do not implement it independently until that overlap is resolved: the release is **not** H-05 — H-05 also carries three strategies, a per-turn pre-request cadence, and cache-break notification (§5.2, `docs/AGENTIC_HARNESS_SPEC.md:169/:173`). | bulky-tool results cleared, reasoning never touched |
| H-65 | Reactive compaction (§5.2) | A2 | H-03 | core | TODO | a lossy summary-model call that keeps/peels a verbatim tail; fires on a server prompt-too-long error and on an oversized-media rejection (image-strip retry) (§5.2, `docs/AGENTIC_HARNESS_SPEC.md:171`) |
| H-66 | Snip (§5.2) | A2 | H-03 | core | TODO | interior messages removed, protected tail kept, no summary-model call, every turn pre-request when enabled; reports the tokens it freed to the auto-compaction trigger whose estimator reads the protected tail (§5.2, `docs/AGENTIC_HARNESS_SPEC.md:172/:178`); snip is **not** a subtype of reactive |
| H-06 | Post-stream recovery paths (§4.4) | B2 | H-30, H-65 | core | TODO — the §4.4 rungs split: prompt-too-long drains a staged context collapse (H-30) and else falls back to one reactive compaction (H-65); oversized-media is a reactive compaction with image-stripping, single-shot (H-65); output-limit escalation is standalone; the **degenerate** rung was "force one compaction", which resolved to H-04, now `WONT` under the M13 ruling. **Operator ruling 2026-11-12 (#380 note 28459) replaces it:** a degenerate reply is detected, discarded from the conversation and never written to memory, then retried once; a second degeneration stops the turn with a visible error, and discarded replies are logged. That rung alone is independent — step 7 of its spec is "no compaction", which is what makes it need neither H-30 nor H-65 — but the other two rungs still route through them, so the case is not startable until those two exist. Spec: `docs/spec/core/post-stream-recovery-degenerate.md`. | each of prompt-too-long / oversized-media / degenerate / output-limit exercised |
| H-07 | Loop reason vocabulary (§4.8) | B1 | — | core | TODO | every terminal and continue reason reachable and asserted |
| H-08 | Task registry + eviction invariant | A3 | — | core | TODO | a task that is terminal-but-unnotified must NOT be evicted; proven by test |
| H-09 | Task kinds 1–2 (anonymous worker, named teammate) | A3 | H-08 | core | TODO | unread-message naming on result; two abort handles |
| H-10 | Task output files + notification shape | A3 | H-08 | core | TODO | terminal close distinguishable from a progress ping |

### Phase 2 — discipline and safety (needs H-01, H-08)

| ID | Item | Gap | Dep | Owner | Status | Exit test |
|---|---|---|---|---|---|---|
| H-11 | Hook events: the missing 17 | B4 | — | core | TODO | each event fires once, in order, with its documented payload |
| H-12 | Hook kinds: agent + http + internal | B5 | H-01 | core | TODO | an agent-hook verdict gates a turn |
| H-13 | Turn-end gate audited against §10.2 | B8 | H-01, H-12 | tui/core | **GATED** — gate green on main (`main` `351f7667`, pipeline 9284, `test` job 197445, 2026-11-11): `stop_gate::a_repeated_stated_but_not_done_does_not_re_block` plus the block→confirmed→ok and prevented arms of `agentic_pipeline_e2e::one_scripted_task_dispatches_commits_and_gates`; DONE's shipped-binary leg is owed per §1 | the already-blocked-once invariant proven not to re-block |
| H-14 | Edit-review gate | B7 | H-06S | core | TODO | ask-decision on file-modifying tools in interactive mode only |
| H-15 | Runaway guard | B13 | H-08, H-01 | core | TODO | hard caps fire with the judge DOWN; the write-up turn happens |
| H-16 | Remote nudge | B14 | H-15 | core | TODO | streak/cap/escalation ladder, judged verdicts only |
| H-17 | Fanout detection | B15 | H-01 | core | TODO | silent when auto-dispatch is on |
| H-18 | Auto-dispatch | B12 | H-01, H-09 | core | **GATED** — gate green on main (`351f7667`, pipeline 9284, `test` job 197445): `agentic_pipeline_e2e::one_scripted_task_dispatches_commits_and_gates` asserts a machine-delivered turn is skipped before any judge call, and the `WITNESS #303-S1` line in the same job shows the refusal-then-hand-off arms; DONE's shipped-binary leg is owed per §1 | machine-delivered turns never dispatched (loop safety) |
| H-19 | Concurrency-safety invariants | B27 | — | core | TODO | fail-closed default asserted; context mutations on both paths |
| H-20 | Progressive tool disclosure | B3 | H-01 | tools | TODO | stubs not callable; idle eviction at 3 turns; per-**agent** loaded set |

### Phase 3 — memory orchestration (needs H-01)

| ID | Item | Gap | Dep | Owner | Status | Exit test |
|---|---|---|---|---|---|---|
| H-21 | Brain-ownership enforcement (#207) | C3 | H-03S | core | **DOING** | gate asserts on the SOCKET: a foreign `SAGE_API_URL` is never connected to |
| H-22 | Fact staging + commit-at-verified-end | B16 | H-01, H-07 | core | **GATED** — gate green on main (`351f7667`, pipeline 9284, `test` job 197445): `agentic_pipeline_e2e::a_false_done_against_red_ci_blocks_and_commits_nothing` (prevented ⇒ `commits=0`, no records) and the verified-end commit in `one_scripted_task_dispatches_commits_and_gates` (`commits=0,1`); DONE's shipped-binary leg is owed per §1 | an aborted turn drops everything staged |
| H-23 | Grounding ladder | B16 | H-22 | core | TODO | corroboration only for file/observed; a contradicted specific is refused |
| H-24 | Fitness ledger | B16 | H-22 | core | TODO | boost/demote thresholds; infra-flagged failures excluded |
| H-25 | Ontology + read-path reasoner | B16 | H-01 | core | TODO | supersede only at P≥0.9; one-way challenge; demote-not-delete |
| H-26 | Turn grading (§13.11) | B16 | H-01 | core | TODO | "not done" is NOT "failed" — asserted |
| H-27 | Boot sequence / brain map | B17 | — | core | TODO | budget cap honoured; warm/cold signal derived |
| H-28 | Recall pipeline + precision filter | B16 | H-01, H-20 | core | TODO | two sequential recalls, never parallel |

### Phase 3b — the claude-local port (handover received 2026-10-14; see §7)

| ID | Item | Gap | Dep | Owner | Status | Exit test |
|---|---|---|---|---|---|---|
| H-56 | Wire a 1536-dim embedding endpoint | A2/B16 | — | core | TODO | the transcript tier can embed; absence degrades to token-overlap, never to a failed turn |
| H-57 | Signed SAGE memory-**WRITE** route | B16 | — | core | TODO | a signed `remember` lands and reads back; today's client is read-only |
| H-58 | Port the **transcript tier** (`vectorStore` + `hybridRecall` + `requestVirtualize`) **default-OFF** | A2 | H-02, H-03, H-56 | core | TODO | **byte-identical with the flag off**, asserted; fail-open on embed/store error; never drops history without a replacement |
| H-59 | Port the **decisions tier** | A2/B16 | H-57, H-58 | core | TODO | a promoted decision recalls from `decisions.<task>` at confidence 0.9 |
| H-60 | Port the **judge client** against hunch `/v1/judge` | A1 | H-43 | core | TODO | `{question, yes_if, no_if}` → `p_yes`; pinned to a known hunch revision; **null is distinguishable from "no"** |
| H-61 | Jack's own voice at the hard ceiling | C9 | H-03 | tui | TODO | the ceiling message names what the user can do — not a bare provider error, never a silent truncation |
| H-62 | **Phase B**: measure parity, then flip virtualization default-on | A2 | H-58, H-54b | operator | SPEC | a real ≈-parity measurement over a distribution of runs — a project, not a flip |
| H-63 | Port the existing unit tests with the modules | A2 | H-58 | core | TODO | `requestVirtualize`: budget gate, clamped tail, decisions-first/dedupe/cap combine, **fail-open ⇒ [] so the caller keeps full history**; `vectorStore`: persist/reload, dedupe-by-id, cosine ∪ BM25, BM25-surfaces-weak-vector, corrupt-line skipped |
| H-64 | **NET-NEW: golden diff of the assembled request bytes**, flag-off vs flag-on-but-below-budget | A2 | H-58 | core | TODO | the two requests are **byte-identical**; this test exists nowhere today and claude-local owes it too |

### Phase 4 — context, continued, and peering

| ID | Item | Gap | Dep | Owner | Status | Exit test |
|---|---|---|---|---|---|---|
| H-29 | Externalized-memory compaction | A2 | H-04 | core | **WONT** — a *mode* of full compaction (§5.2, `docs/AGENTIC_HARNESS_SPEC.md:168`); superseded by operator ruling 2026-10-17 (`docs/operator-decisions.md:994-1004`): dynamic memories replaces conversation compaction (M13). The deviation's written reason is this cell, as `docs/operator-decisions.md:1005` requires. No claim is made here that dynamic memories delivers this mode. Reversible only on the operator reversing that ruling. | reuses the maintained document; never splits a tool pair |
| H-30 | Context collapse (gated) | A2 | H-03 | core | TODO | byte-identical when the flag is off |
| H-31 | Request virtualization (gated) | A2 | H-28 | core | TODO | empty recall degrades to FULL history, never a crippled request |
| H-32 | Working-memory snapshotting | A2 | H-08 | core | TODO | restored only when the turn starts with no live items |
| H-33 | Peer transports: dual-backed + bus | B18 | — | peer | TODO | the file copy is the floor; backing reported honestly |
| H-34 | Privilege floor on peer-started turns | B19 | — | perm | TODO | non-read-only requires approval even under bypass |
| H-35 | Export ledger + scrub | B20 | H-01 | peer | TODO | the transport logs every export; judge fails CLOSED |
| H-36 | Teams/coordinator/remote/takeover audit | B21 | H-08 | core | TODO | per-item: present, absent, or honest failure |

### Phase 5 — surfaces the operator touches (parallel track, not blocked)

| ID | Item | Gap | Dep | Owner | Status | Exit test |
|---|---|---|---|---|---|---|
| H-37 | Mouse selection acceptance | C1 | — | tui | **GATED** | operator drags three lines, pastes, gets clean text |
| H-38 | Folder-trust modal (#202) | C1, C7 | H-08S | tui | **DOING** | a keyboard-driven modal naming the path and each consequence |
| H-39 | Slash-command dispatch (#134/#171) | C1 | — | tui | TODO | `/help` and `/effort` dispatch; filters as you type |
| H-40 | Dense/hacky look (#190) | C1 | H-04S | tui | TODO | one opinionated default, no theme switch |
| H-41 | Bounded tool output + Read gutter (#199) | C1 | — | tui | **DONE** | !308 merged `157e9eb1` (2026-10-15) — the bounded-output + Read-gutter change is on main |
| H-42 | Restored-session rendering (#149) | C1, C6 | H-07S | tui | TODO | `--continue`/`--resume` renders the transcript |
| H-43 | Provider plurality (#206) | C2 | H-02S | core | **DOING** | both adapters reachable from the shipped binary, adapter name and auth header asserted |
| H-44 | CLI surface to zero declared gaps | C4 | H-05S | architect | **DOING** | three counts print; every non-goal demonstrates its absence |

### Phase 6 — the rest

| ID | Item | Gap | Dep | Owner | Status | Exit test |
|---|---|---|---|---|---|---|
| H-45 | Tool catalog: the missing ~15 families | B26 | H-20 | tools | TODO | one gate per family, naming it |
| H-46 | Deep-exploration tool | B11 | H-08 | tools | TODO | the model never issues the individual calls |
| H-47 | Delegation tool to spec | B10 | H-09 | core | TODO | refuses an undeclared model id; peer-privilege floor |
| H-48 | Verification engine + hardened sandbox | B9 | — | core | TODO | cannot-sandbox ⇒ unverifiable; untrusted code NEVER run unsandboxed |
| H-49 | Retry/fallback/error classification | B22 | H-07 | core | TODO | capacity retried for foreground only |
| H-50 | Housekeeping audit (§16) | B24 | H-08 | core | TODO | reap only when owned AND session provably dead; no clocks |
| H-51 | Long-running server mode | B25 | H-06S | core | TODO | bearer token mandatory off-localhost |
| H-52 | Conversation-engine terminal subtypes | B28 | H-07 | core | TODO | max-budget and structured-output-retry caps reachable |
| H-53 | Rename the two colliding crates or the spec | Part D | — | architect | TODO | no reader can confuse board-reader with task-registry, or egress-sandbox with checker-sandbox |
| H-54a | Adopt the exact A/B harness (handover **received**) | — | — | supervisor | **DONE** | files, baseline numbers, determinism caveat and provenance in hand — see §6 |
| H-54b | **Algorithm-parity run**: swap the three policy modules for Jack's recall | — | H-54a | core | TODO | Jack's recall scored by the **unchanged** arms + green metric against the Phase-1 baseline, **over several runs of the same seeds** — runner only |
| H-55 | **Harness-level end-to-end A/B — does not exist yet** | — | H-54a | operator + claude-local-dev | SPEC | a test that actually exercises harness against harness, which H-54b by construction cannot |

### Spec-departure register

The operator ruling "*the three operator specs are followed closely*" (`docs/operator-decisions.md:1000`, RULED) requires that *any departure needs a written reason in the matching register row … an unexplained deviation is a defect.* This table is that register surface for `AGENTIC_HARNESS_SPEC.md`. A row here records a departure and states who owes the resolution; it does not authorise one, and it is not a substitute for the provenance row that carries the evidence.

| Spec | Departure | Shipped | Reason | Status |
|---|---|---|---|---|
| **§4.7** (line 142) — mid-turn peek | Spec: a while-busy prompt was surfaced "truncated to 2,000 chars, once per turn". | `peek_queued_prompts` folds `prompt.text` whole — no truncation — and dedupes through a run-long `surfaced` set (`crates/jack-core/src/agent.rs:1377-1387`), so the peek surfaces **once per run**, not once per turn. | The once-per-run shape is the deliberate #252 fix: the shipped per-turn `uuid`-only dedupe silently dropped no-uuid briefs. Implementing §4.7 literally would re-break that acceptance — `a_queued_no_uuid_prompt_surfaces_once_and_is_not_lost` (`agent.rs:2633`) requires **exactly once across the run** — so B is not a neutral choice. The truncation has neither implementation nor test. | **RULED (#258).** Resolution A adopted on the operator's word, 2026-10-21 (*"no cut but full sounds better to me… why cutting it?"*, recorded in `docs/operator-decisions.md` via !547): §4.7 is amended to the shipped shape — no truncation, once per run. Resolution B was **not** taken (it would re-break #252's exactly-once acceptance). Code unchanged. Provenance row: `docs/provenance/core/258-peek-spec-divergence.md`. |

---

## 4. Count at creation (2026-10-14)

`DONE 1 / GATED 4 / in-flight 5 / not-started 69 (H-54a DONE; the port added H-56..H-64)` — of which **14 are specs the operator owes**, and 45 are implementation items (including the closing A/B parity test, H-54). The four GATED are H-00, H-37, H-41 and the parts of H-44 already on branches.

2026-10-29: 2 rows moved to `WONT` by the 2026-10-17 M13 ruling; not-started 69→67.

2026-10-30: H-65/H-66 added to row the two missing §5.2 compaction modes (reactive, snip); not-started 67→69.

2026-12-12: H-06's dep re-pointed off the `WONT` H-04 to H-30/H-65 — the two live items §4.4 actually names for the prompt-too-long and oversized-media rungs; only the degenerate rung is independent of both. Counts unchanged (both deps were already `TODO`).

**What the honest reading of that is:** of 44 implementation items, 29 are blocked behind either the judge (H-01) or the task registry (H-08) or a spec that does not exist yet. The two keystones plus the fourteen specs are therefore the whole critical path; everything else is downstream of them.

---

## 5. Standing rules for whoever executes this

- **No builds, test suites, compiles or model servers on the operator's laptop.** Push to a branch; the runner is not his machine. Local execution of a prebuilt binary goes through `/tmp/jack-fleet/probe-run` (one at a time, fleet-wide).
- **RED first, always.** A gate that has never failed has never been tested. Show it failing, then fix.
- **Assert the mechanism, not the output.** The recurring lesson from this repository: assert the socket a read came from, the DEC mode set emitted, the exact auth header per adapter. An output-shaped assertion cannot tell a correct answer from a correct-looking one.
- **A declared capability that does not exist is a defect**, not a stub. Two doc comments advertising `openai-compat` cost a day; the spec's own §19 is the honest way to record an absence.
- **Status moves on evidence.** `GATED` is not `DONE`. A green MR pipeline is not a green main.

---

## 6. The acceptance test (H-54) — how "completely implemented" gets proven

**The operator's requirement, in his words:** *"we did some A/B tests today with claude-local-dev session to prove that dynamic memories is sound and working solution, so at the end after we build all planned would be nice if we do the same A/B test with claude-local beast-sage/jack to prove it's all implemented as it was in claude-local"*.

So the plan does not end at "every row DONE". It ends at a **measured parity claim**: the same A/B test that established dynamic memories as sound, re-run with Jack substituted for claude-local, showing Jack behaves as claude-local did.

**Why this is the right closing gate.** Every other exit test in this register proves one behaviour in isolation. None of them proves the *system* works — and this repository's own history is a list of things that each passed their own gate and were still wrong together (two independently green branches making a red main; a board read that answered perfectly from the wrong store). An end-to-end A/B against the implementation we are porting from is the only exit test that can catch an integration-level divergence, and it is the only one whose result the operator can read directly.

**Hard constraint, from a measured incident.** The dynamic-memory A/B harness (`run_session_virtual` / the `run_*.py` family) **executes test code locally and froze this laptop by swap-thrash on 2026-10-14**. It is not merely CPU-heavy; it took the machine out. Therefore:

- H-54b runs **on the runner or another host. Never on the operator's laptop.** No exception for "just one arm" or "just a short run".
- If the harness cannot be made to run on the runner, that is itself a work item to solve before H-54, not a reason to run it locally.
- The fleet-wide interlock (`/tmp/jack-fleet/probe-run`) does **not** make this safe — it bounds concurrency and load, not memory, and swap-thrash is a memory failure.


**The operator's correction on shape, and why it is not pedantic:** *"You need to get exact A/B test from claude-local-dev and adopt it for jack."* This is a **handover, not a description**. A reimplementation would be a different test, and a parity claim measured by a different test is worth nothing — so H-54a is "we hold the exact harness and today's baseline numbers", and only then does H-54b run it.

Two consequences worth writing down because they are easy to erode:

- **Today's actual results from claude-local's run are part of the handover**, not something to re-derive later. Jack's arm must be comparable against the baseline that was actually cleared; a bar we reconstruct afterwards is a bar we chose.
- **We adopt it unchanged except at the seams claude-local-dev names.** If anyone finds themselves editing the task set, the metric, or the scoring, comparability is broken — stop and go back to claude-local-dev rather than quietly producing a prettier number. That rule is the whole value of using their harness instead of ours.

**What has to be settled before H-54 can be scheduled** (ask claude-local-dev, who owns the harness):

1. What the A/B actually measures — the task set, the arms, the metric, and what counted as "sound" today.
2. Where the harness lives and what it needs (model endpoint, store, embedding endpoint, fixtures).
3. Whether the arms can be parameterised by harness-under-test, so Jack can be dropped in where claude-local sits rather than the test being rewritten.
4. Its resource profile — the memory figure that caused the freeze — so the runner is sized for it.
5. Whether the result is reproducible from a seed, because a parity claim resting on one noisy run is not a parity claim.

**The claim H-54 is allowed to make.** Exactly what it measured, scoped to the task set and the arms it ran — never "Jack matches claude-local" in general. If it runs against a `.dirty` local build of claude-local, the claim says so in words, because a dirty tree can move between two captures an hour apart.

### 6.1 What the handover actually said (received 2026-10-14, from claude-local-dev)

**The premise needed correcting, and this is the important part.** The harness **never invokes claude-local**. There is no binary call, no TypeScript call — it is a *policy simulation* run against the `DYNMEM_*` endpoints and the Hunch service. So there are **no claude-local-specific seams to swap**, and adopting it unchanged would re-run the same policy simulation and **tell us nothing about Jack**.

Which means: *"the same A/B test with claude-local beast-sage/jack to prove it's all implemented as it was in claude-local"* cannot be delivered by this script alone. It is not a harness-vs-harness test and was never built as one.

**What it CAN prove, and this is worth having:** algorithm parity for recall. The seams that make it meaningful are the three **policy** modules — the retrieval policy, `hunch_select.py` (the selector), and the tier-combine in `run_session_virtual.py:run_cell` — repointed at Jack's own Rust recall/virtualization, while `tasks_exec.py`, the arms and the **green metric stay untouched**. Jack's recall then gets scored against the very bar claude-local cleared.

**The baseline to measure against** (today's real numbers, Phase-1, seeds 1/2/3): M20 full 1.00 / virtual 1.00 (218 tok vs 568); M100 1.00 / 0.92 (218 vs 2,617); Phase-1b salience @400: full 1.00 / virtual 0.75 / **salient 0.92 at ~228 tok**, needle recall 100%. The artifacts of record are `SESSION_VIRTUAL_FINDINGS.md` plus the Phase-1 trace. **Not** the two-tier trace — that run was killed and only completed M20 (9/9 green), so it is a partial and must not be quoted as the bar.

**The determinism caveat, volunteered rather than hidden.** `--seeds` makes the *fixtures* deterministic; the **model calls are not**, even at temperature 0 (gateway/reasoning nondeterminism), and per-cell green can flip run to run. The "sound" verdict rests on **one run of three seeds**, not a multi-run average. So H-54b re-runs the same seeds **several times and claims parity over the distribution**, not over a single number — and the original verdict inherits the same caveat.

**Provenance: all operator-authored, portable freely.** Only stdlib imports, no vendor-fork code anywhere in it, so the clean-room discipline is not engaged. But `run_session_virtual.py` is a **dirty, uncommitted working-tree copy** and the rest is untracked scratchpad — so **H-54 pins to a content hash of the staged files, never to "the repo"**.

**Memory: not measured, and the cause is not what I assumed.** No trustworthy peak-RSS figure exists (the run was killed first). The freeze came from `run_loop_verified.py` **executing candidate code in a local sandbox per cell** (×5 arms × up to 36 cells) plus pooled embeddings, with overlapping processes on an already memory-tight laptop — roughly 12 GiB into swap. A single serial run's steady state is believed modest, but that is an estimate. **The danger is the sandbox code-execution, not the model calls** — which is why the fleet interlock cannot help: it bounds concurrency and load, not memory. Size the runner by running one instance under `/usr/bin/time -v` or a cgroup memory cap, one seed and session-length at a time.

### 6.2 Why H-55 exists

claude-local-dev's own recommendation, and I agree: adopt the above as an algorithm-parity check, and scope a **real harness-level end-to-end A/B as a separate work item**, because that second test — not this script — is what catches the "two independently green branches make a red main" class of failure that this repository keeps producing. It does not exist yet in any form, so it is a spec item the operator owns, with claude-local-dev offering to help write it.

**Do not let H-54b be reported as proof of the port.** It proves one subsystem's algorithm against one bar. The sentence "it's all implemented as it was in claude-local" is H-55's to earn.

---

## 7. The claude-local port (handover 2026-10-14)

The operator directed that this be a **port of his own code**, not a rebuild: *"try to replicate as much as possible code from that session, because much if not all of it is written by me"*. claude-local-dev staged the reference source at the port-staging directory (`<tools root>/jack-port-staging/beast-sage-ts/`) — verified on arrival: 6 dynmem modules, 2 judge files, 88 memory-orchestration files, 63 assets, 7 ab-harness files, and a `MANIFEST.md` that maps every vendor interface and both seams. Provenance: **operator-authored throughout, nothing vendor-forked**, so Jack's clean-room discipline is not engaged.

### 7.1 The two seams in Jack

- **WRITE** (`recordTurnsToStore`) → end of each loop iteration in `crates/jack-core/src/agent.rs`, after the appends at `:536` (assistant) and `:556` (tool results), against a watermark index so each turn records once.
- **READ** (`maybeVirtualize`) → a single hook inside `stream_turn` at the `Request` build, before `provider.stream(request)` at **`:586`**. One hook covers both the `:520` call and the `:532` recovery re-call, so **the retry cannot send a different request than the first attempt** — which inserting at the call sites would have allowed.

### 7.2 Invariants that must survive the port

1. **Byte-identical with the flag off** — no store writes, no request rewrite.
2. **Fail-open** — embed down, store unreadable, SAGE absent ⇒ request returned unchanged.
3. **Never drop older history unless recall returned a replacement** — an empty recall keeps full history.
4. Params: budget 15,000 tok, tail 16, transcript k=6, decisions k=4, combined cap 8, min chunk 16 chars, RRF k0=60, BM25 k1=1.5/b=0.75, decisions write-confidence 0.9, recall floor 0.3. Combine = **decisions first, then transcript, dedupe by id, cap**.

### 7.3 Why the §5 floor is a prerequisite and not an alternative

Invariant 3 is correct and deliberate — but it means a recall miss hands the gateway the **full** growing transcript. With no ceiling check and no compaction beneath it, that turn **fails at the prompt limit**: not data loss, but a hard stop at exactly the session length the feature exists to serve. So H-02/H-03 (estimator + hard ceiling) come **first**, virtualization ships **default-off behind a flag**, and H-62 flips it only on a measurement. claude-local-dev independently reached the same ordering and is backing it.

### 7.4 The bar, stated so Phase A cannot be read as Phase B

Confirmed by claude-local-dev against its own numbers, and by the operator's own `SESSION_VIRTUAL_FINDINGS.md`:

- **Cost property: PROVEN.** ~210 tokens flat at 400 turns against full history's 10,374 — roughly 45× cheaper, never reaches the ceiling.
- **Quality parity at scale: NOT CLEARED.** Best measured arm at 400 turns is the decisions tier at **0.92 against full's 1.00**; the shipped combine was **never measured at 400** (that run froze at M20); the **live end-to-end never ran**. The findings' own verdict: *"Phase-2 live wiring is GATED on virtual ≈ full at scale — not met yet."*

Two different facts, and keeping them apart is the point: "dynamic memories works" is true of the cost half only.

### 7.5 Dependencies the port adds to Jack

| Need | State in Jack | Consequence |
|---|---|---|
| Embedding endpoint, 1536-dim | **none wired** | transcript tier blocked (H-56) |
| Signed SAGE memory **write** | client is **read-only** | decisions tier blocked (H-57); transcript tier unaffected |
| hunch judge service | **absent** — no service in this repo; external and per-machine (default `127.0.0.1:8791`) | judge client **exists** (`crates/jack-dynmem/src/judge.rs`, #221/#224) with a fail-open path (every failure ⇒ `None` ⇒ don't act); hunch reads logprobs off an **OpenAI-compatible** endpoint, which is why **H-01 depends on H-43/#206 — confirmed, not conditional** |
| Token estimator | **absent** | named in the manifest as Jack's to supply (H-02) |

### 7.6 Still staged or awaited

More operator-authored modules accepted and awaiting staging: `verifyEngine/`, `peering/` (with scrub + export ledger), `coordinator/`, `teamMemorySync/`, `hooks/housekeeping/`, `localOnlyGuard`, `upstreamproxy`, `server/beast/`. Each maps to a measured gap, and two of them — the verification engine (B9) and the export ledger (B20) — were rows I expected to design from the spec's prose.

hunch is **read from its own repo** (the operator's `hunch-public` repository, `<tools root>/hunch-public`), deliberately **not copied**: a copy rots against the live service and we would be porting against a stale contract while believing it current. The port pins a known revision instead, so a later server change surfaces as a deliberate bump rather than silent drift.

### 7.7 The hunch pin — and the drift that runs the *wrong* way

Asked for the revision the client was written against rather than reading the repo, which turned out to matter more than expected:

- The client pins **`DEFAULT_HUNCH_REF = 'v1.6.2'`** (`hunchProvision.ts:28`) = commit **`f12457c`**. **The port pins that.**
- The repo **HEAD has already advanced to `v1.7.0` (`18a5821`)**. So reading HEAD — the obvious move, and the one I would have made — would have ported against a contract **newer** than the client targets. The drift runs forward, not stale, which is the less intuitive direction and the easier one to walk into.
- `v1.7.0` is therefore a **deliberate bump** to be taken by diffing its changelog against v1.6.2, never a default. v1.6.2 is a tag, so it is a fixed point, not a moving target.

**And one load-bearing constant that must not be lost in the port: keep `mode=deliberate`.** The change that earned v1.6.2 is that deliberate mode is *pinned*, because a reasoning model scored **~68% constrained to one token versus ~98% deliberating first and constraining only the final verdict token**. v1.6.1+ self-detects and re-runs in deliberate. So the port pins deliberate and **must not let an auto-probe select one-token mode** — a thirty-point accuracy collapse that would read as "the judge is unreliable" rather than as a misconfiguration.

### 7.8 Byte-identical-off is by construction, not proven — and that is a gap on both sides

Asked whether a test proves the off-path is byte-identical. Honest answer from claude-local-dev: **by construction, not by test.** Both entry points early-return *the same input reference* when the gate is off (`maybeVirtualize`: `if (!sharpshooterEnabled()) return messages`; `recordTurnsToStore`: same guard, fire-and-forget so it is a no-op), so identity holds because it is the same object rather than a copy.

What the existing unit tests do cover is worth porting as-is (H-63). What does **not** exist anywhere is an end-to-end test diffing the **assembled provider request** flag-off against flag-on-but-inactive — precisely the "almost byte-identical is a silent prompt-cache break we would not notice for weeks" case. That is **net-new work both projects owe** (H-64); claude-local-dev is adding the same test on its side.

Worth recording as a method note: that gap surfaced because the question was asked as *"is there a measurement, or is it an invariant by construction?"* rather than *"does it work?"*. The second question would have been answered yes, truthfully, and the missing test would have stayed missing.

### 7.9 Full staged inventory (274 files, all operator-authored)

`dynmem/` 6 · `judge/` 2 · `memory-orchestration/` 88 · `assets/` 63 · `ab-harness/` 7 · `verifyEngine/` 10 · `peering/` 18 + `peering-extra/` 26 (scrub, scrubJudge, exportLedger, uds*, peer*, connectomePipe) + `SendMessageTool/` · `coordinator/` 1 · `teamMemorySync/` 5 · `upstreamproxy/` 2 · `server/beast/` 30 · `infra/` (localOnlyGuard, corruptCommandGuard) · `hooks-housekeeping/` 7.

Note on the last one: it lives at the **repo root** as `hooks/housekeeping/`, not under `src/hooks/`, and `spawn-monitor.sh` + `reap.sh` are the load-bearing files — which matters because §16's reap policy is exactly the "kill only what we own, and only when its session is provably dead" discipline Jack's own housekeeping audit (B24) has to satisfy.

### 7.10 The v1.7.0 question, answered from the diff — and where we would want it

My concern was that HEAD's *"judge_framed flips question framing to flag leading checks"* might move the look-alike contract, which would make pinning v1.6.2 a quiet accuracy cost. **It does not.** Answered from the `v1.6.2..v1.7.0` diff rather than from memory: the diff of `hunch/prompts.py` and `hunch/mcp.py` between the two tags is **empty** — `yesno` / `yes_if` / `no_if` and how a check is phrased are **byte-identical across the bump**. Every other commit in the range is README-only.

What v1.7.0 adds is an **opt-in** wrapper, `judge_framed` / `ajudge_framed`, in a new `hunch/framing.py`: it re-judges a check under alternate framings (a reword, or a polarity flip), folds them onto one P(true) axis, and returns a consensus `p_yes` plus a `swing` and a `framing_flag` (default `swing_gate=0.25`). A check **without** a `framings` key passes through as plain `judge()`, exactly as v1.6.2.

So the two are complementary axes rather than competing versions of one thing:
- **`no_if`** — *we* author the look-alike: the case that reads like yes and is not. Semantic disambiguation. Unchanged in both tags.
- **`judge_framed`** — detects *framing/leading bias*: the answer following the question's wording rather than the facts, caught by re-judging under rewordings and flagging the swing.

**Consequence: v1.6.2 is a safe pin and v1.7.0 is a safe, additive bump** — a capability-add affecting only checks that opt in, not a wire or accuracy change to anything we port.

**Where Jack would want it first, when we take it.** Not everywhere — it costs extra judge calls per check. The places where a wrong verdict is expensive and asymmetric are exactly the ones the spec guards hardest: the **durable fact write gate** and **supersede minting** (both at P ≥ 0.9, where a wrong yes edits persistent memory), and the **Stop-gate block confirmation** (where a wrong block wedges a turn). Those are high-stakes, low-frequency, and already pay for a max-effort re-ask — so a framing swing is exactly the signal worth buying there, and nowhere near the cheap per-candidate recall filters.

### 7.11 Two `beast` directories — do not conflate them

- `assets/beast/` — the overlays, `settings.json`, hooks bundle.
- top-level `beast/` (30 files, `beastServer.ts`) — the **HTTP server**, which is `src/server/beast/` upstream; the basename collided on copy.

One is prompt/configuration material, the other is §1.6's long-running server mode (B25). Porting one while believing it the other would be a long confusion.

### 7.12 Read the modules — the port is smaller than the plan implied, and part of it needs no endpoint

Read the staged source rather than planning around its description. Two things change the sequencing:

**Size.** The whole dynamic-memory layer is **637 lines of TypeScript across six modules** — `requestVirtualize` 90, `decisionsTier` 72, `hybridRecall` 103, `vectorStore` 105, `recallPrecisionJudge` 109, `virtualizeWiring` 158. That is a port, not a subsystem rewrite, and the rows H-58/H-59 should be read at that scale. The functions are small and mostly pure (`shouldVirtualize`, `splitTail`, `combineRecall` are total functions over their inputs), which is also why the existing unit tests port cleanly (H-63).

**`vectorStore` is embedding-agnostic — so it is portable and testable NOW, with no endpoint.** Its own header says it: *"callers pass vectors in, and the query vector to search, so it has no network"*. It is JSONL on disk, cosine ∪ BM25 fused by RRF. **The 1536-dim embedding endpoint (H-56) therefore blocks `virtualizeWiring`, not the store** — the store, `hybridRecall`'s fusion, and `requestVirtualize`'s pure functions can all be ported and tested against **fixture vectors** before any endpoint exists. That removes H-56 from the critical path of three of the six modules.

**And the fail-open invariant is more explicit in the code than in the manifest**, which is good news for porting it faithfully: `maybeVirtualize` returns the input `messages` at **five** separate guards — flag off, history below budget, no older messages, no cues, and recall empty (that last one carrying the comment *"INVARIANT 3: nothing to replace older history with → keep it all"*) — plus a catch-all `return messages` on any thrown error. A Rust port must reproduce **all five**, not a single early return, and each deserves its own test: five guards collapsed into one is how a fail-open path quietly becomes a fail-closed one.
