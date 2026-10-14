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
| H-00 | Track the spec in git | — | supervisor | **GATED** | `docs/AGENTIC_HARNESS_SPEC.md` on main (MR !317) |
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
| H-01 | Calibrated judge service | A1 | H-01S | core | TODO | self-test proving the single-token constraint binds; a null-on-timeout case; both answer orders |
| H-02 | Token estimation fallback | B23 | — | core | TODO | gate asserting the per-block sums and the 2,000-flat image constant |
| H-03 | Token accounting + thresholds (§5.1) | A2 | H-02 | core | TODO | gate on each threshold boundary, incl. the negative-clamp |
| H-04 | Full compaction + nine-section summary | A2 | H-03 | core | TODO | a session driven past the threshold compacts and continues; transcript on disk byte-identical |
| H-05 | Micro-compaction | A2 | H-03 | core | TODO | bulky-tool results cleared, reasoning never touched |
| H-06 | Post-stream recovery paths (§4.4) | B2 | H-04 | core | TODO | each of prompt-too-long / oversized-media / degenerate / output-limit exercised |
| H-07 | Loop reason vocabulary (§4.8) | B1 | — | core | TODO | every terminal and continue reason reachable and asserted |
| H-08 | Task registry + eviction invariant | A3 | — | core | TODO | a task that is terminal-but-unnotified must NOT be evicted; proven by test |
| H-09 | Task kinds 1–2 (anonymous worker, named teammate) | A3 | H-08 | core | TODO | unread-message naming on result; two abort handles |
| H-10 | Task output files + notification shape | A3 | H-08 | core | TODO | terminal close distinguishable from a progress ping |

### Phase 2 — discipline and safety (needs H-01, H-08)

| ID | Item | Gap | Dep | Owner | Status | Exit test |
|---|---|---|---|---|---|---|
| H-11 | Hook events: the missing 17 | B4 | — | core | TODO | each event fires once, in order, with its documented payload |
| H-12 | Hook kinds: agent + http + internal | B5 | H-01 | core | TODO | an agent-hook verdict gates a turn |
| H-13 | Turn-end gate audited against §10.2 | B8 | H-01, H-12 | tui/core | TODO | the already-blocked-once invariant proven not to re-block |
| H-14 | Edit-review gate | B7 | H-06S | core | TODO | ask-decision on file-modifying tools in interactive mode only |
| H-15 | Runaway guard | B13 | H-08, H-01 | core | TODO | hard caps fire with the judge DOWN; the write-up turn happens |
| H-16 | Remote nudge | B14 | H-15 | core | TODO | streak/cap/escalation ladder, judged verdicts only |
| H-17 | Fanout detection | B15 | H-01 | core | TODO | silent when auto-dispatch is on |
| H-18 | Auto-dispatch | B12 | H-01, H-09 | core | TODO | machine-delivered turns never dispatched (loop safety) |
| H-19 | Concurrency-safety invariants | B27 | — | core | TODO | fail-closed default asserted; context mutations on both paths |
| H-20 | Progressive tool disclosure | B3 | H-01 | tools | TODO | stubs not callable; idle eviction at 3 turns; per-**agent** loaded set |

### Phase 3 — memory orchestration (needs H-01)

| ID | Item | Gap | Dep | Owner | Status | Exit test |
|---|---|---|---|---|---|---|
| H-21 | Brain-ownership enforcement (#207) | C3 | H-03S | core | **DOING** | gate asserts on the SOCKET: a foreign `SAGE_API_URL` is never connected to |
| H-22 | Fact staging + commit-at-verified-end | B16 | H-01, H-07 | core | TODO | an aborted turn drops everything staged |
| H-23 | Grounding ladder | B16 | H-22 | core | TODO | corroboration only for file/observed; a contradicted specific is refused |
| H-24 | Fitness ledger | B16 | H-22 | core | TODO | boost/demote thresholds; infra-flagged failures excluded |
| H-25 | Ontology + read-path reasoner | B16 | H-01 | core | TODO | supersede only at P≥0.9; one-way challenge; demote-not-delete |
| H-26 | Turn grading (§13.11) | B16 | H-01 | core | TODO | "not done" is NOT "failed" — asserted |
| H-27 | Boot sequence / brain map | B17 | — | core | TODO | budget cap honoured; warm/cold signal derived |
| H-28 | Recall pipeline + precision filter | B16 | H-01, H-20 | core | TODO | two sequential recalls, never parallel |

### Phase 4 — context, continued, and peering

| ID | Item | Gap | Dep | Owner | Status | Exit test |
|---|---|---|---|---|---|---|
| H-29 | Externalized-memory compaction | A2 | H-04 | core | TODO | reuses the maintained document; never splits a tool pair |
| H-30 | Context collapse (gated) | A2 | H-04 | core | TODO | byte-identical when the flag is off |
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
| H-41 | Bounded tool output + Read gutter (#199) | C1 | — | tui | **GATED** | !308 green |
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
|
 
H
-
5
4
a
 
|
 
A
d
o
p
t
 
t
h
e
 
e
x
a
c
t
 
A
/
B
 
h
a
r
n
e
s
s
 
(
h
a
n
d
o
v
e
r
 
*
*
r
e
c
e
i
v
e
d
*
*
)
 
|
 
—
 
|
 
—
 
|
 
s
u
p
e
r
v
i
s
o
r
 
|
 
*
*
D
O
N
E
*
*
 
|
 
f
i
l
e
s
,
 
b
a
s
e
l
i
n
e
 
n
u
m
b
e
r
s
,
 
d
e
t
e
r
m
i
n
i
s
m
 
c
a
v
e
a
t
 
a
n
d
 
p
r
o
v
e
n
a
n
c
e
 
i
n
 
h
a
n
d
 
—
 
s
e
e
 
§
6
 
|


|
 
H
-
5
4
b
 
|
 
*
*
A
l
g
o
r
i
t
h
m
-
p
a
r
i
t
y
 
r
u
n
*
*
:
 
s
w
a
p
 
t
h
e
 
t
h
r
e
e
 
p
o
l
i
c
y
 
m
o
d
u
l
e
s
 
f
o
r
 
J
a
c
k
'
s
 
r
e
c
a
l
l
 
|
 
—
 
|
 
H
-
5
4
a
 
|
 
c
o
r
e
 
|
 
T
O
D
O
 
|
 
J
a
c
k
'
s
 
r
e
c
a
l
l
 
s
c
o
r
e
d
 
b
y
 
t
h
e
 
*
*
u
n
c
h
a
n
g
e
d
*
*
 
a
r
m
s
 
+
 
g
r
e
e
n
 
m
e
t
r
i
c
 
a
g
a
i
n
s
t
 
t
h
e
 
P
h
a
s
e
-
1
 
b
a
s
e
l
i
n
e
,
 
*
*
o
v
e
r
 
s
e
v
e
r
a
l
 
r
u
n
s
 
o
f
 
t
h
e
 
s
a
m
e
 
s
e
e
d
s
*
*
 
—
 
r
u
n
n
e
r
 
o
n
l
y
 
|


|
 
H
-
5
5
 
|
 
*
*
H
a
r
n
e
s
s
-
l
e
v
e
l
 
e
n
d
-
t
o
-
e
n
d
 
A
/
B
 
—
 
d
o
e
s
 
n
o
t
 
e
x
i
s
t
 
y
e
t
*
*
 
|
 
—
 
|
 
H
-
5
4
a
 
|
 
o
p
e
r
a
t
o
r
 
+
 
c
l
a
u
d
e
-
l
o
c
a
l
-
d
e
v
 
|
 
S
P
E
C
 
|
 
a
 
t
e
s
t
 
t
h
a
t
 
a
c
t
u
a
l
l
y
 
e
x
e
r
c
i
s
e
s
 
h
a
r
n
e
s
s
 
a
g
a
i
n
s
t
 
h
a
r
n
e
s
s
,
 
w
h
i
c
h
 
H
-
5
4
b
 
b
y
 
c
o
n
s
t
r
u
c
t
i
o
n
 
c
a
n
n
o
t
 
|

---

## 4. Count at creation (2026-10-14)

`DONE 1 / GATED 4 / in-flight 5 / not-started 60 (H-54a now DONE)` — of which **14 are specs the operator owes**, and 45 are implementation items (including the closing A/B parity test, H-54). The four GATED are H-00, H-37, H-41 and the parts of H-44 already on branches.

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
