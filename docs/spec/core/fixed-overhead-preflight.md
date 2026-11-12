# Spec: the fixed-overhead preflight — what is summed, and what the model is shown (#547)

**Area:** `area::core` · **Issue:** #547 · **Contract:** `docs/spec/core/context-window-contract.md`
§2.4 · **Status:** **absent** — no term is summed today (measured below); the estimators needed
exist and have no caller outside their own crate ·
**Register:** none (Jack's own request assembly)
**Anchor:** every `file:line` re-read at `dd302a3e` for this page. **Two cites in the issue brief did
not match the tree and are corrected here** (§2 note).

> **Clean-room:** Jack behaviour only. No reference source was read and no reference CLI was launched.

**This page does not restate the contract.** §2.4 pins the requirement (a total fixed-overhead
preflight of system + tools + skills + memories, with inline truncation markers). This page pins
**how the overhead is measured** and **what the model and operator are shown**.

---

## 1. What counts as fixed overhead — exhaustively, in the order it is summed

"Fixed" means: present on **every** request, before the conversation, and not something the turn
added. Four terms, each its own sum, and the order below is the order the request is actually built
so the preflight must follow the wire and not a tidier order of its own.

### Term 1 — the system prompt

Assembled by `Agent::system_for_request` (`crates/jack-core/src/agent.rs:3362-3400`) as a
`Vec<String>` joined with `"\n\n"`. Six components, in assembly order:

| # | Component | Line | When present |
|---|---|---|---|
| 1 | `base` system text | `:3366-3368` | when `config.system` is set |
| 2 | `MEMORY_NUDGE` | `:3369-3371` | when memory capture is armed |
| 3 | deferred-tools **stubs** block | `:3374-3378` | when a selection carries stubs |
| 4 | **teammates** block | `:3381-3383` | while any teammate is live |
| 5 | dispatch **directive** | `:3384-3387` | while a directive is set |
| 6 | **language anchor** (last, #515) | `:3392-3394` | when configured |

The **skills** section is not added here. It is appended on the CLI side where the system prompt is
composed: `crate::session_facts::compose(...)` at `crates/jack-cli/src/turn.rs:1477` (comment block
`:1462-1467`; `compose` defined at `crates/jack-cli/src/session_facts.rs:297`). It belongs to term 1
because it is system bytes on every call, but it enters through a different function — a preflight
that only counts `system_for_request` will **miss skills entirely**. That is the single most likely
implementation error, so it is called out here rather than left to be discovered.

### Term 2 — the tool definitions actually sent

**Not the whole registry — the serialized schemas on this request.** The registry is larger than the
wire: deferred tools exist precisely so the request carries *stubs* (term 1, component 3) instead of
full schemas, and only loaded names carry a schema ("the model sees what exists by name, and only
the loaded names carry a full schema", `agent.rs:3372-3373`). Counting the registry would
**over-state** the overhead and make the preflight fire early and pointlessly.

Term 2 must therefore be measured from the same `ToolSelection` the request uses, not from a static
list.

### Term 3 — the skills listing

Counted as part of the composed system bytes (see term 1) **and** named separately here so that a
regression in the skills section is attributable. Summing it twice would double-count it; the
requirement is that it is summed **once**, under a term that names it.

### Term 4 — the memory block

Rendered by `append_memory_blocks` (`crates/jack-core/src/agent.rs:4665`), injected as a synthetic
attachment rather than system text. It is fixed overhead in the operative sense — it precedes the
turn and the turn cannot shrink it.

### What is measured today: nothing

Measured, not assumed:

- The only `estimate_tokens` call sites in the request path are `agent.rs:4329` and `:5982`, and
  **both count message content only** (`estimate_tokens(&m.content...)`).
- `estimate_tokens` takes `&[ContentBlock]` (`crates/jack-context/src/estimate.rs:36`) — it cannot
  price a system `String` even if called on one.
- **No code sums fixed overhead.** `git grep` for a system/tool/skills/memory overhead total returns
  nothing in the request path.

**So the preflight is absent, and the honest statement is: no term is summed.**

### The estimators it needs do exist — the work is wiring, not invention

This is the fact that makes #547 tractable rather than speculative, and it is worth stating because
the pessimistic reading ("there is no way to price a string") is wrong:

- `estimate_text(&str) -> u64` — `crates/jack-context/src/estimate.rs:59`
- `estimate_dense(&str) -> u64` — `:65`
- `estimate_value(&Value) -> u64` — `:73`, which is the correct ruler for **serialized tool
  schemas**
- `estimate_tokens(&[ContentBlock])` — `:36`, which already recurses through tool calls via
  `estimate_text` + `estimate_dense` (`:47`) and tool results via `estimate_value` (`:49`)

**But none of them has a caller outside `crates/jack-context`** — I checked all four against the
whole tree. They are proven primitives with no consumer. The preflight consumes them; it does not
need a new tokenizer, and it must not invent one (a second ruler would disagree with the first at
exactly the moments both are used).

Caveat stated rather than glossed: these are **estimates** (a ruler over bytes/heuristics), not a
provider's tokenizer. The preflight is therefore an estimate against the window, which is why §3
fails *before* the first request rather than trusting the number as exact.

---

## 2. Where the comparison happens, and what it does on failure

**Before the first request of the turn is built — not after a rejection.** A preflight that runs
after the provider rejects is a recovery path, not a preflight; it has already spent a round trip
and, worse, the operator learns nothing until something fails.

**Ordering requirement:** the sum must be complete *before* the request is sent, using the same
`system_for_request` output and the same `ToolSelection` that will go on the wire. A preflight
computed from different inputs than the request is worse than none, because it reports a number the
request does not honour.

**When the overhead alone exceeds the window — surface it and fail. Never proceed.**

The reasoning, stated so the direction is not merely asserted: if fixed overhead alone is over the
window, then **no** amount of history trimming can help — the conversation is empty and it already
does not fit. Proceeding cannot succeed on a retry, cannot narrow, and cannot recover: every request
this turn sends will fail identically. So the only honest options are (a) reduce the overhead by the
§4 truncation marker, or (b) fail loudly now. Retrying or proceeding is pure loss that also buries
the cause.

**A note on the issue's cites, corrected against the tree** (the brief asked me to verify rather than
inherit):

- `crates/jack-core/src/agent.rs:3362-3387` — **correct** for the assembly; the function actually
  ends at `:3400` (anchor through `:3394`, join at `:3398`). Cited as `:3362-3400` above.
- `crates/jack-cli/src/turn.rs:1477` — **is the `compose(...)` call that sets `agent_config.system`,
  not a skills append**. The code contains no `skills` push at that line; the *comment* above it
  (`:1462-1467`) is what names the discovered-skills section as part of the composed prompt. Cited
  accordingly — the claim ("skills are in the system prompt") holds, the line attribution in the
  brief was off by a function.
- `crates/jack-context/src/thresholds.rs` own tests "around `:152-160`" — the `blocking_refusal`
  test is actually at `:265-267`; `:152` is where the method is defined. Corrected in §5.

---

## 3. The memory truncation marker

**This invariant owns the marker**, so its shape is pinned here so a test can assert it.

### The rule

> A memory cut by the overhead budget carries an **inline marker at the cut**, saying it was
> shortened. A shortened memory must never read as a complete one.

### The marker shape

Pinned as requirements a test can match on, rather than as a literal string this page cannot
guarantee survives implementation:

1. **Inline at the cut point**, not a footnote at the end of the block. The model reading the memory
   must meet the marker exactly where content stops; a trailing note is read as commentary on a
   complete memory.
2. **It states three things**: that the item was **shortened**, **how much was elided**, and **where
   the remainder can be obtained** — by id/path, following the recall-by-id-handle mechanism
   (`docs/spec/core/recall-by-id-handle.md`), not by a vague "in the transcript".
3. **Machine-matchable**, following the precedent already in the tree: the resident-eviction stub
   carries a constant tag `RESIDENT_EVICTED_TAG = "[jack: elided from resident memory"`
   (`crates/jack-dynmem/src/resident.rs:89`), matched by a test. The memory marker must have the
   same property — **a named constant, not a formatted string a test has to parse loosely.**
4. **It must not be confusable with an empty memory.** An empty block and a shortened block must
   differ on the wire.
5. **No marker may claim completeness.** That is the must-absent case in §4.

### Why the marker is required rather than merely nice

Without it, a shortened memory is **indistinguishable from a complete one**, and the model reasons
from a partial standing rule or a partial fact as though it were whole. That is precisely the
silent-shed the contract §1 forbids — and because memories are injected as trusted standing context
rather than conversation, a short memory is *more* likely to be believed than a short conversation.

**Note the atom of truncation:** memories arrive as discrete `RecalledItem`s
(`crates/jack-dynmem/src/virtualize.rs:166`), so the natural cut is **by item**, not mid-item. Cutting
by item keeps each surviving memory whole and makes the marker a per-item fact ("this one was
shortened") rather than a claim about a half-sentence. Where a single item is itself over budget, the
marker attaches to that item alone.

---

## 4. The observation — what a test may assert

### On an over-window preflight

- The operator sees a **visible, attributable** message naming: the computed overhead, the window,
  and that the overhead **alone** exceeds it.
- **Must be ABSENT: a request sent after a failed preflight.** This is the load-bearing assertion —
  it is what distinguishes a preflight from a post-hoc error report.

### When memories are truncated

- The model sees the surviving memories **whole**, each cut item carrying the §3 marker inline.
- **Must be ABSENT: a truncated memory with no marker.** A test should assert that for every memory
  on the wire, it is either complete or marked — never silently shortened.

### How to drive it without a live provider call

Both halves are assertable on the **request bytes**, needing no model:

- Set a window small enough that overhead alone exceeds it → assert no request is produced and the
  failure message names the overhead.
- Set a memory budget that truncates → assert the marker constant appears, and that every memory is
  complete-or-marked.

**The one thing that does need a live call:** confirming the *estimate* agrees with a real
provider's count. This page explicitly does **not** claim that, and §6 says so.

---

## 5. The `Thresholds` question — answered, not left ambiguous

**This preflight is not where the `BlockingRefusal` path gets consumed, and that path stays unused by
this invariant.**

Measured:

- `Thresholds` has **zero consumers outside `crates/jack-context`** (`git grep` across all crates
  returns nothing) — it is exercised only by its own tests.
- `blocking_refusal` is defined at `crates/jack-context/src/thresholds.rs:152` and its only caller is
  its own test at `:265-267`.
- The type is **compaction machinery**: its module doc is built entirely from
  `SUMMARY_RESERVE` — "withheld for the summary the compactor will produce"
  (`crates/jack-context/src/thresholds.rs:5`), `AUTO_COMPACT_BUFFER` ("at which auto-compaction is
  triggered", `:24`), and the blocking limit "at which requests are refused **until compaction**"
  (`:34`).

**That is the excluded path.** H-04 (compaction) is `WONT` (`docs/harness-implementation-plan.md:69`),
so a threshold whose stated purpose is "refused until compaction" cannot be the gate for a
no-compaction preflight without importing the excluded design through the back door.

**So, unambiguously:** this preflight defines **its own** comparison against the configured
`context_window` — it does not adopt `Thresholds`, and `blocking_refusal` remains unused. That is
reported as dead code rather than quietly revived; whether to delete `jack-context`'s compaction
thresholds is an operator ruling and is **not** this page's business.

*(Third corrected cite: the brief placed `blocking_refusal` and its tests "around `:152-160`". `:152`
is the definition; the test is `:265-267`.)*

---

## 6. What cannot be measured without a live provider call

- **Estimate-versus-actual agreement.** The preflight sums *estimates*. Whether
  `estimate_text`/`estimate_value` track a specific provider's tokenizer within its margin is
  **unmeasurable in-process** and is not asserted here. A preflight that assumed exactness would
  produce confident wrong numbers.
- **The true window of the deployed model.** The window is configured
  (`Agent::context_window`, documented at `crates/jack-core/src/agent.rs:145` as "a **shipped
  assumption** — nothing measures a model's window"). The preflight compares against that
  assumption, so its verdict is only as right as the configured value — which the contract already
  requires be settable via `JACK_CONTEXT_WINDOW`.
- **What the model does with a truncated memory.** This page proves the marker was **shown**, never
  that the model **used** it. The contract §5 states that limit and is cited rather than restated.

---

## 7. Excluded by ruling

Compaction, collapse and snip are not recovery or budgeting paths (H-04 `WONT`
`docs/harness-implementation-plan.md:69`; H-29 WONT `:125`; H-65/H-66 register `TODO` `:71`,`:72`).
For this page: the overhead budget may **truncate with a marker** (§3) or **fail** (§2). It may never
summarise, and it may never adopt `Thresholds`' compaction semantics (§5).

---

## 8. Status ledger at the anchor

| Element | Status | Proof |
|---|---|---|
| System-prompt assembly (6 components) | **exists** | `agent.rs:3362-3400` |
| Skills in the system prompt | **exists** (via `compose`) | `turn.rs:1462-1477`, `session_facts.rs:297` |
| Estimator primitives | **exist, unused externally** | `estimate.rs:36`, `:59`, `:65`, `:73` |
| Overhead summed (any term) | **absent** | only content counting at `agent.rs:4329`, `:5982` |
| Preflight before first request | **absent** | no caller of any overhead sum |
| Memory truncation marker | **absent** | no memory truncation exists (`memory.rs` truncation hits are digest/whitespace helpers, `:260`, `:581`) |
| `Thresholds` adopted here | **no — stays unused** | zero consumers outside `jack-context`; compaction machinery (§5) |

**One-line status: the requirement is real, the rulers are already written, and nothing sums them.**
This page pins what to sum, in what order, and what to show; the wiring is the implementation.
