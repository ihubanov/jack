# Contract: no turn is ever answered from silently cut context (#544–#549)

**Area:** `area::core` · **Issues:** #544, #545, #546, #547, #548, #549 · **Status:** contract
pinned; **no invariant below is fully implemented at the anchor** (each carries its own measured
status — do not read this page as a description of shipped behaviour) · **Register:** none (this is
Jack's own request assembly, not a reference-parity gap)
**Anchor:** every `file:line` below is declared at `dd302a3e` (`origin/main` at the time of
writing). Line numbers in `crates/` move; where a cite is load-bearing, the quoted identifier is
the durable handle and the number is a convenience.

> **Clean-room:** this page describes Jack's own required behaviour. No reference implementation
> or its source was read, and no reference CLI was launched, to write it. Where the page cites
> Jack's own code it says so; where it states a requirement it says that too. Nothing here is
> attributed to another product.

**Why this page exists.** #544–#549 are six issues, and left to themselves each would describe its
own corner of one rule. This page is the authority they cite instead. It states the rule once, the
six invariants that discharge it, what is ruled *out*, and — per invariant — the observation that
proves it, phrased so a test can be written from this page alone.

---

## 1. The rule

> **Every automated shed leaves a token the model can see, or the turn fails loudly. No path may
> silently drop, truncate, summarise or omit information the model will then reason from.**

The rule is Ivo's, recorded in #544, and it has three parts that are each independently testable:

1. **Shedding is permitted.** Jack runs against a finite window, so context *will* be reduced. The
   rule does not forbid reduction and must not be cited to forbid it.
2. **Every reduction is announced.** If any byte the model would otherwise have seen is removed —
   by a byte cap, a line cap, a token cap, a fold, an image downscale, a paste trim, or a memory
   truncation — the text the model receives carries a marker saying **that** something was cut and
   **how to recover** it (a path, an id, or a stated count).
3. **An unannounced reduction is a turn failure, not a lesser evil.** When Jack cannot reduce and
   cannot proceed (the request will not fit, or a second narrowing also fails), it fails with a
   visible, actionable message. It may not send a request whose context was quietly altered, and
   it may not surface a bare provider error in place of a diagnosis it already holds.

**The failure this rule exists to prevent,** measured on this repo's own long lanes (#544): a
single tool result carried **348,552 tokens into a declared 200,000-token window**, in a tail of 11
messages where nothing told the model the result had been cut. The model answered confidently from
a prefix it believed was whole. That is the defect — not the size, the silence.

**Two properties that make the rule checkable:**

- **Announced ≠ accurate.** The rule requires the model to be *told*; it does not require the
  number in the marker to be computed a particular way. A marker that says "truncated" with no
  recoverable handle does **not** satisfy invariant 1's second half.
- **No false marker in the opposite direction.** A request that kept everything must not tell the
  model something was shed (this is #545's own invariant 4, generalised — a false claim of loss is
  also a lie about what the model is reasoning from, and it makes the markers untrustworthy
  wholesale).

---

## 2. The six invariants

Each subsection states: the required behaviour, the issue that owns it, the **observation** that
proves it, and its **measured status at the anchor**. Status words are used strictly: *implemented*
means a path exists in the tree that a reader can follow; *absent* means the mechanism the
invariant names does not exist; *partial* names exactly which half is missing.

### 2.1 Huge tool output spills, and the cut is marked — #544

**Required.** A tool result too large to return inline is written to a file, and the model receives
a **bounded preview plus the path**, not the payload. Every tool that can return more than it
returns — output, file lines, search hits, path lists — marks its own cut with the counts.

**Observation (write the test from this).**

- *Model sees:* the first N lines of the result, then a marker naming the spill path and/or the
  budgeted counts ("showing lines 1–2000 of 33,417"; "N more results omitted"), such that the
  model can issue a follow-up read and get the remainder.
- *Model must not see:* a results body that reaches the size bound and stops with no marker.
- *Absent:* any code path where a length bound silently ends a returned string.

**Measured status at the anchor — absent, and the four named tools each fail it differently:**

| Tool | What it does at `dd302a3e` | Cite |
|---|---|---|
| Foreground `Bash` | No output bound at all: `run()` accumulates every byte into a buffer and returns it whole — the two drain threads extend without limit, and nothing between the buffer and `content` caps it | `crates/jack-tools/src/bash.rs:850`, buffers `:915`/`:933`, returned at `:1024-1073` |
| `Read` | Caps **lines** (2000) and marks nothing; `totalLines` is computed and put in `data`, which the text path discards | `crates/jack-tools/src/read.rs:29`, `:204` |
| `Grep` | `head_limit` is **schema-only** — declared, never read by `call()` | `crates/jack-tools/src/grep.rs:106-107` |
| `Glob` | Hardcodes `"truncated": false` and never truncates | `crates/jack-tools/src/glob.rs:122` |

Background work is the one path that already spills correctly and is the **model to copy** for
invariant 2.1: it writes to `{id}.log` and hands the model `Output is being written to: <path>`
(`bash.rs:795`), tailing with a stated bound (`BACKGROUND_TAIL_LINES = 120`,
`BACKGROUND_TAIL_BYTES = 8 * 1024`, `bash.rs:670-672`, applied by `read_tail` `:836`).

### 2.2 Re-budget before every model call; stub, never silently drop — #545

**Required.** The budget is recomputed **before every model call within a turn**, not only between
turns. An older in-turn result that is shed leaves a **recall-by-id handle the model can resolve**,
and something must actually resolve it. History is replaced **only** when a recall returned a
replacement.

**Observation.**

- *Model sees:* before a shed, whatever the recall produced; and for anything shed, a handle it can
  redeem for the original.
- *Model must not see:* history that vanished with no replacement and no marker — i.e. a request
  whose message count dropped while the model was told nothing.
- *Absent:* any branch where `older` is discarded on an empty recall result.

**Measured status at the anchor — partial, and the honest split matters:**

- The **"never drop without a replacement"** half is **implemented as policy and wired**:
  `shape_request` computes history tokens, skips virtualizing below budget, and any miss (no
  recall configured, empty cue, empty attachment) returns the full message list unchanged —
  fail-open, invariant 3 (`crates/jack-core/src/agent.rs:4304-4325`, note `:4322`). The policy
  constants are `DEFAULT_BUDGET = DEFAULT_CONTEXT_WINDOW / 2` and
  `DEFAULT_TOKEN_CAP = DEFAULT_CONTEXT_WINDOW / 4`
  (`crates/jack-dynmem/src/virtualize.rs:35`, `:60`), with the shipped window itself an
  **assumption, not a measurement** — `DEFAULT_CONTEXT_WINDOW = 200_000` (`virtualize.rs:30`),
  overridable via `JACK_CONTEXT_WINDOW` (`agent.rs:145-149`).
- The **recall-by-id handle** half is **absent**: there is no such name in the tree
  (`recall_by_id` matches nothing across `crates/*/src`). The two functions #545 names as needing
  retrievability tests exist — `release_resident_with` (`crates/jack-core/src/dynmem.rs:481`) and
  `trim_tail_to_cap` (`crates/jack-dynmem/src/virtualize.rs:962`) — so the work is to make what
  they drop redeemable, not to invent the shedding.

### 2.3 Images and pastes are bounded before send — #546

**Required.** Images gain a **proactive** byte/dimension budget applied *before* the request is
built, not after the provider rejects it, priced at their real cost rather than a flat per-image
number. Pastes gain the same rule as tool output: oversize spills to a path with a preview, and the
cut is marked in model-visible text.

**Observation.**

- *Model sees:* a marker stating that an image or paste was bounded, with the path when it spilled.
- *Model must not see:* a provider rejection standing in for a budget that should have applied
  pre-send; or an image silently downscaled.
- *Absent:* any request built with an over-budget image or paste attached.

**Measured status at the anchor — absent.** No image or paste budget exists
(`image_budget`, `paste_budget`, `paste.*budget` all match nothing under `crates/*/src`). This is
the cleanest invariant in the set to test and the least tractable to explain away: the observable is
a request that either was or was not built.

### 2.4 Fixed-overhead preflight, with inline memory truncation markers — #547

**Required.** Before a request, Jack sums **system prompt + tool definitions + skills listing +
memories** and compares that total against the window. The result is **surfaced** — logged, or
model-visible, or operator-visible — never silently discarded. An overflow that is already fatal is
reported **as such**, not as a provider error. Memory entries carry **inline truncation markers**
when cut.

**Observation.**

- *Model or operator sees:* the fixed-overhead total and its comparison against the window, before
  the request goes out; and, for a memory that was shortened, an inline marker at the cut.
- *Model must not see:* a memory presented as complete when it was truncated.
- *Absent:* a request that fails with a raw provider "too long" error when Jack already knew the
  fixed overhead was fatal.

**Measured status at the anchor — absent.** No preflight and no fixed-overhead sum exist
(`preflight`, `fixed_overhead` match nothing). Note the asymmetry that makes this invariant
valuable: every other invariant sheds *payload*, while this one measures the part of the request
the model never wrote and the user never pasted — the part that cannot be spilled because it is not
content, only cost.

### 2.5 Prompt-too-long recovery: classify, parse, narrow, retry once, fail loud — #548

**Required.** A context-limit response is **classified** as prompt-too-long, not as a generic
error. The **token gap is parsed** from the provider's error and used to decide how much must go.
Narrowing is applied through **the mechanisms above** — and *no compaction, collapse or snip is
invoked* (see §3). **Exactly one** retry, guarded so it cannot loop. On success the model sees a
**visible boundary marker** stating what was removed and how to get it back (2.2's handle or 2.1's
path). On a second failure Jack **fails loud** with the parsed gap, not a raw provider error.

**Observation.**

- *Model sees, on a successful recovery:* a boundary marker naming what went and how to recover it.
- *Model or operator sees, on a second failure:* an actionable message carrying the parsed gap.
- *Absent:* a second retry; any invocation of compaction/collapse/snip; a raw provider error where
  the gap was known.

**Measured status at the anchor — absent.** Nothing classifies a context-limit response
(`prompt_too_long`, `prompt-too-long` match nothing). This is the invariant with the most
satisfying failure mode: it is a *diagnosis* invariant, and the test for "fails loud" is simply
that the message names the gap rather than relaying the provider's.

### 2.6 The sufficiency judge gates — #549

**Required.** When the judge reports the recall **insufficient**, the fold is **not applied** and
full context is kept. The gate runs **before** the fold commits, not after. It is armed
**independently of the debug sink** — correctness must not depend on `--debug`. `None` (not
measured) is handled explicitly and the chosen direction is stated and tested, not left implicit.

**Observation.**

- *Model sees, on an insufficient verdict:* the full context — and therefore **no** fold marker.
- *Model must not see:* a fold boundary when the judge said the replacement was inadequate.
- *Absent:* a fold applied after an insufficient verdict; a judge that only runs when a debug file
  is configured.

**Measured status at the anchor — absent, and this is the subtlest gap in the set.** A
sufficiency judge **already exists** (`crates/jack-core/src/agent.rs:4786`, armed from
`:1843`/`:1870`) — but it is **instrumentation only**. It spawns a detached thread, calls
`did_recall_suffice`, and writes a debug line if a sink exists; it returns `()`. The verdict gates
nothing, and arming is conditioned on the sink existing (`:1384`, "an instrument that is logged
nowhere is not worth a model call"). So the tree has the measurement and lacks the gate, and
2.6 is exactly the instruction to convert one into the other.

---

## 3. What is out of scope, by ruling

**Compaction, collapse and snip are not recovery mechanisms under this contract.** They must not
be described as available, offered as a fallback, or invoked by 2.5.

- **Full compaction + nine-section summary is WONT.** H-04 carries a `WONT` ruling
  (`docs/harness-implementation-plan.md:69`), superseded by the operator ruling of 2026-10-17 that
  **dynamic memories replaces conversation compaction** (`docs/operator-decisions.md:994-1004`).
  Downstream `H-29` (externalized-memory compaction) is WONT for the same reason (`:125`).
- **Reactive compaction (H-65) and snip (H-66) are `TODO`, not shipped**
  (`docs/harness-implementation-plan.md:71`, `:72`). They are registered, unimplemented modes of
  the spec's §5.2. Their being *documented* in a register is not their being *available* to call.

**Why this is a contract clause and not a footnote.** 2.5 recovers by narrowing with mechanisms
that leave the model able to get the information back. Compaction and snip **destroy** the interior
content — a lossy summary call, or messages removed outright. A recovery path built on either would
satisfy "the request fits" while violating §1 silently, which is the whole defect. #548's own
done-when makes this a test obligation: assert **none of those paths is reached**.

---

## 4. Status ledger at the anchor

Recorded so a reader can tell a contract from a description. Nothing in this table is greened by
guesswork; each row's cites are in §2.

| # | Invariant | Status at `dd302a3e` | The gap, in one clause |
|---|---|---|---|
| 2.1 | #544 spill + marked cut | **absent** | No foreground output bound; four tools cap or claim to and mark nothing |
| 2.2 | #545 re-budget + recall-by-id | **partial** | Fail-open replacement policy is implemented and wired; the redeemable handle does not exist |
| 2.3 | #546 image/paste budget | **absent** | Nothing bounds either before send |
| 2.4 | #547 fixed-overhead preflight | **absent** | No sum, no surface, no memory inline markers |
| 2.5 | #548 prompt-too-long recovery | **absent** | No classification, no gap parse, no one-retry path |
| 2.6 | #549 judge gates | **absent** | The judge exists and measures; its verdict gates nothing and needs `--debug` |

**The rule is therefore currently unenforced.** Every invariant is open, which is consistent with
#544–#549 all sitting `opened` at `state::ready`. This page is the contract they build to; it is not
evidence that any of them has landed. When one lands, its row here moves from *absent* to
*implemented* with the cite that proves it, and the provenance row records the job that proved it.

---

## 5. What this contract cannot make observable — stated plainly

Two things resist a test written from this page alone, and papering over them would be the same
failure the page forbids:

1. **"The model reasoned from the marked content" is not observable.** Every observation above
   proves what the model *was shown*; none proves the model *used* the marker. A test may assert
   the marker is present and the payload is not, and that is the strongest available claim. Any
   assertion that a model answered correctly *because* it saw a marker is inference, not
   measurement, and must not be written as if it were.
2. **2.2's shed-and-recover round trip is observable in principle but not yet in practice.** Today
   the dropping functions (`dynmem.rs:481`, `virtualize.rs:962`) drop without a handle, so a test
   can currently only assert the *absence* of loss on the fail-open side. The positive half —
   dropped, then redeemed, then the model sees the original — is writable the moment the handle
   exists and not before.

Every other invariant in §2 has an observation that is a pure function of what Jack sends: the
request either carried a marker or it did not, the retry either happened once or it did not, the
fold either committed after an insufficient verdict or it did not.

---

## 6. Fixtures and evidence

No conformance fixture is added by this page, and that is deliberate: a fixture pins *observed*
behaviour, and there is no observed behaviour to pin for a mechanism that does not exist. Adding
one would encode today's silence as the expected result — precisely backwards for a contract.

When each invariant lands, its fixture belongs beside it and should assert the two halves named in
§2: **the marker present**, and **the unmarked cut absent**. The existing background-spill text
(`bash.rs:795`) and the report fold's marker (`agent.rs:484`, `FOLD_MARKER`) are the two shapes
already in the tree to model a marker on; the fold's bounds (`max_lines: 1_500`,
`max_chars: 24_000`, `agent.rs:495-496`) show a sizes-changed-but-marker-stable pattern that keeps
a test green when a limit moves.
