# Spec: prompt-too-long recovery — classify, size the gap, narrow, retry once, fail loud (#548)

**Area:** `area::core` · **Issue:** #548 · **Contract:**
`docs/spec/core/context-window-contract.md` §2.5 · **Status:** **absent** — nothing classifies a
context-limit error; it is returned as a generic error (measured below) ·
**Register:** none (Jack's own recovery path)
**Anchor:** every `file:line` re-read at `dd302a3e` for this page.

> **Clean-room:** Jack behaviour only. No reference source was read and no reference CLI was
> launched. **No conformance fixture pins current silence** — see §6.

**This page does not restate the contract.** §2.5 pins the requirement (parse the gap, narrow with
the mechanisms, retry once, fail loud). This page pins the **classification, the gap arithmetic, the
ladder order, the loop guard, and the fail-loud message** — and states plainly how much of the ladder
actually ships.

**This page consumes the other five.** It implements **none** of them:

| Rung | Mechanism | Owned by |
|---|---|---|
| 1. Spill big tool results | `docs/spec/core/tool-output-spill.md` | #544 |
| 2. Stub older in-turn results | `docs/spec/core/recall-by-id-handle.md` | #545 |
| 3. Strip or budget images/pastes | `docs/spec/core/image-paste-budget.md` | #546 |
| 4. Shed memories by overhead preflight | `docs/spec/core/fixed-overhead-preflight.md` | #547 |

---

## 1. The classification — what counts as prompt-too-long, and what must not

### Overload is not too-long, and Jack currently conflates nothing only because it detects neither

`is_overload_error` (`crates/jack-core/src/agent.rs:5860-5873`) matches **only**:

- `ProviderError::Transport(msg)` whose trimmed message **starts with** `"HTTP 529"` or `"HTTP 503"`
  (`:5862-5867`)
- `ProviderError::RetriesExhausted(msg)` whose message **contains** `"HTTP 503"` (`:5870`)

Everything else falls to `_ => false` (`:5871`). **A context-limit rejection — a 400 carrying a
"prompt too long"-class message — matches nothing.** It reaches the generic arm
`Err(err) => return Err(err)` (`agent.rs:2507`) and leaves the turn as a raw provider error.

### The two must be kept apart because the correct responses are opposite

| | **Overload** (529/503) | **Too-long** (context limit) |
|---|---|---|
| Meaning | the provider is busy; the request was fine | the request is too big; the provider is idle |
| Correct response | **retry the same request in place**, after a delay | **narrow the request**, then retry |
| Retrying unchanged | works | **can never work** — the same bytes are rejected again |
| Narrowing | pointless — wastes the gap | required |

**Pinning this is the point of rung ordering:** if a context-limit error were ever routed into the
overload path, Jack would retry an identical oversized request a bounded number of times and then
fail — having learned nothing. Conversely, narrowing on a 529 would shed context to solve a problem
that was never about size.

### The classification requirement

Jack must have a **distinct classification for a context-limit rejection**, tested **before** the
generic error arm at `:2507`, and it must be a **new predicate beside `is_overload_error`
(`:5860`)** — not an extension of it, because the two require opposite actions.

**What it must match:** a rejection whose cause is the **request's size**, surfaced as a client error
(4xx) — not a 5xx, not a transport failure, not a rate limit, not an auth failure, not a malformed
request.

**What it must not match:**

- **529 / 503** — overload, handled in place (§1).
- **401 / 403** — auth. Narrowing cannot fix credentials, and shedding context would disguise the
  real cause.
- **429** — rate limit. Correct response is wait-and-retry, not narrower.
- **A 400 for a malformed request.** *This is the dangerous confusion.* A generic 400 (bad JSON, an
  invalid parameter, an unsupported field) shares the status code with a context-limit 400. If Jack
  classifies by status alone it will **narrow context to fix a syntax error** — silently shedding the
  operator's history and then failing anyway. **The classification must require positive evidence
  that size is the cause** (the provider's stated limit, §2), not merely a 4xx.

**Not claimed:** which exact provider wording constitutes that positive evidence. Jack's providers
are configurable and their error strings are not pinned anywhere in this repo, so this page requires
the *property* — size is named as the cause — and leaves the strings to the implementation, which is
testable against captured response bodies (§5).

---

## 2. The gap parse — derive it, never retry blind

A blind retry after narrowing is a guess: shed too little and the retry fails identically (wasting
the single retry, §4); shed far too much and the turn loses context it did not need to. **The
provider states a limit; that number is the whole point of this page.**

### What to derive

1. **The stated limit** — the provider's maximum prompt size, in tokens.
2. **Jack's current size** — the estimate already computed for the request being sent
   (`crates/jack-context/src/estimate.rs`; `estimate_tokens`, `:36-38`).
3. **The gap** — `current − limit`, if positive.
4. **The target** — how much must be shed; the gap, with a stated safety margin, since the estimate
   is an estimate and re-sending exactly at the limit invites a second rejection with no retry left.

### The unit hazard — the same trap `image-paste-budget.md` §2 documents

The provider's number may be in **bytes or characters**, not tokens, and the two differ by the
bytes-per-token ratio (`DEFAULT_BYTES_PER_TOKEN = 4`, `DENSE_BYTES_PER_TOKEN = 2`,
`estimate.rs:21`, `:24`). **A limit read as tokens when it is bytes under-sizes the narrowing by
4×** — which is worse than no parse at all, because it consumes the one retry on a cut that was
arithmetically doomed.

So the parse must **state its unit explicitly** and convert with the named constant, never a literal.
Where a response's unit is genuinely ambiguous, the narrowing must assume the **more conservative**
reading (the smaller gap-from-limit / the larger required shed) rather than the optimistic one.

**Honest limit:** a byte-denominated limit cannot be converted to a token gap *exactly* without a
tokenizer, which Jack does not run on the request (`estimate.rs` is a length heuristic by design).
The conversion is therefore approximate, and §4's safety margin exists because of that — not because
the arithmetic is expected to be exact.

### When the response carries no usable numbers

**Do not pretend to a precision that is absent.** If the rejection names no limit, or names one that
cannot be read:

- **Do not retry blind.** A blind narrow-and-retry is exactly the "retrying blindly" the contract
  forbids, and it will usually spend the single retry for nothing.
- **Do not fabricate a limit** from the configured window as though the provider had stated it — that
  is a guess wearing a parse's clothes, and it will be wrong precisely when the provider's real limit
  differs from Jack's assumption (the case worth recovering from).
- **Take the largest available rung deterministically** (the ladder, §3, top-down), recording in the
  failure message that the gap was **unparsed**. A withdrawal that is larger than necessary is
  recoverable; a fabricated number is not.

The failure message must therefore distinguish **"could not narrow because the gap was
unparseable"** from **"narrowed and still too large"** — two different operator problems, and a
single message for both hides the one Jack can actually fix (its own parse).

---

## 3. The narrowing ladder — in order, each rung owned elsewhere

**Order is not negotiable, and the ordering principle is: shed the least informative first.** The
ladder runs top-down and **stops as soon as the gap is closed** — it does not apply every rung.

1. **Spill big tool results** — `tool-output-spill.md` (#544). A huge tool result becomes a path plus
   a marked preview. **Highest yield** (the incident in that page was a *single* 348,552-token
   result), and **lowest information loss** in the sense that the full content stays on disk and the
   marker says where.
2. **Stub older in-turn results** — `recall-by-id-handle.md` (#545). Older results become a
   model-citable handle, **but only where the handle is resolvable**. A stub whose handle resolves to
   nothing is decoration, and that page is emphatic that the resolver is the missing half.
3. **Strip or budget images and pastes** — `image-paste-budget.md` (#546). A payload over its budget
   is replaced by a marker carrying type, size, origin and reason. Lossy and **irredeemable today**
   (no resolver), which is why it outranks neither of the above but is still preferable to a failed
   turn — it is *visible* loss.
4. **Shed memories by the overhead preflight** — `fixed-overhead-preflight.md` (#547). The last rung
   because memories are the operator's standing context: shedding them changes **who the model is**
   for the rest of the session, not just what it can see of this turn. A memory cut here must carry
   the inline "shortened" marker that page pins.

**This page supplies the *order* and the *stop condition*; the rungs live in `jack-core`.** §9 was
written when none of the four shipped. Two of them do now — the ladder in `crates/jack-core/src/
too_long.rs` calls #544's spill and #545's path-carrying stub rather than reimplementing truncation
inline, which is what keeps it from becoming a fifth, unmerged copy of the same logic bypassing the
markers the other four pages require. Rungs 3–4 are still absent and the shed record names them so.

**Ordering rationale, stated once:** rungs 1–2 preserve redeemability, rung 3 is visible but lossy,
rung 4 is the most consequential and least recoverable. **Least-information-loss first** is what keeps
a recovery from destroying the operator's session to save a turn.

---

## 4. Exactly one retry, the loop guard, then fail loud

### One retry, and the guard must be explicit

The tree's established idiom for exactly this is a **per-run `bool` latch**, set on first use and
never cleared within the run — visible for four different retries at
`crates/jack-core/src/agent.rs:2355-2366` (`cap_retried`, `blank_retried`, `markup_retried`,
`narrated_retried`), each documented as *"bounded per run, so a model that always … ends the run
instead of looping"* (`:2353-2354`).

**The too-long retry must use the same shape**: one latch, one retry, and **no path that can grant a
second**. Two retries are strictly worse than one: the second narrows a request that the first
narrowing already sized against the stated limit, so if the first failed the estimate was wrong, and
repeating a wrong estimate compounds the loss of context without improving the odds.

**The guard must be reset only at a genuine new operator turn**, not at every loop iteration — the
loop at `:2378` is the run's own loop, and a latch reset inside it would be a silent second retry.

### Then fail loud — visible, in Jack's own voice, carrying the parsed gap

The failure must be a **message the operator reads**, not a turn that ends on a raw provider string.
The tree already has the voice this must use, and it is worth pointing at rather than inventing:
`blocking_refusal` (`crates/jack-context/src/thresholds.rs:152-162`) says *"Context window is full: …
reached the blocking limit (~{usage} of {effective} tokens used; the limit is {limit}). Jack will not
send another request … Start a new conversation to keep working — this session's history is kept."*
and its test pins the rules: **name the situation, name the number, name an action**, never a panic,
never a bare `error:` prefix, and **never the provider's own wording** (`thresholds.rs:269-293`).

**Note honestly:** `blocking_refusal` is **pre-send** — it refuses to send at all — and it has
**zero consumers outside `jack-context`** today (a grep for `blocking_refusal`/`blocking_limit`
across `crates/` returns only its own file). It is the right **voice** and the wrong **timing**; this
page borrows the voice and does not claim the type is wired. Whether #547 finally consumes it is that
page's question, not this one.

### The failure message must carry

1. **That the request was too large**, named as such — not "provider error".
2. **The parsed gap** — the stated limit, Jack's size, and the shortfall — or, if §2's parse failed,
   that it **could not be parsed** (the distinction §2 requires).
3. **What was shed** — which rungs ran and how much each removed, so the operator knows what the model
   lost.
4. **An action** — the operator's next step.

### What must be ABSENT

1. **A silent second retry.** One latch, one retry (§4). A loop that narrows repeatedly until the
   request fits is the excluded behaviour with extra steps — and it would quietly consume an entire
   session's context to answer one oversized turn.
2. **A turn that ends on a raw provider error string.** The `Err(err) => return Err(err)` arm at
   `agent.rs:2507` is today's behaviour for every context-limit rejection; leaving the operator with
   the provider's text is the specific thing this page exists to end.
3. **A narrowing that leaves no record.** Every rung's shed leaves its marker (each owned page
   requires one). A recovery where the model cannot tell what it lost is the silent cut the contract
   forbids — **recovery is not an exemption from the marking rule; it is the moment the rule matters
   most.**
4. **Compaction, collapse or snip as any rung.** §7.

---

## 5. The observation — what a test can assert

Every clause below is assertable against **captured response bodies and assembled requests**, so the
full path is testable **without a live model call**:

- **The classification.** Feed a captured context-limit 400 body: assert the distinct predicate fires
  and the overload predicate does not. Feed captured 529/503/401/403/429 and a generic malformed 400:
  assert **none** of them triggers narrowing — the generic-400 case is the discriminating test (§1).
- **The gap arithmetic.** A body stating a limit, with a known request size, must produce the
  expected shed; assert the **unit** used explicitly (a byte-denominated limit must not be treated as
  tokens). A body with no usable numbers must take the conservative rung and be reported as
  **unparsed**.
- **One retry.** A sequence of two consecutive context-limit rejections must yield **exactly one**
  narrowing retry and then a failure — assert the request count, which is the loop guard made
  observable.
- **The failure message** must contain the stated limit and the shed record, and must **not** equal
  the provider's raw string (mirroring the `thresholds.rs:283-293` assertions: not a bare `error:`,
  not the vendor's wording).
- **Must be ABSENT:** a second narrowing retry; a failure whose text is the raw provider error; a
  narrowed request with no rung marker.

**What needs a live provider call:** whether a real endpoint returns that body for an oversized
request. This page tests the **handling** of a rejection, never the **production** of one.

---

## 6. No conformance fixture — and why that is deliberate

**No fixture pins this behaviour.** There is no recovery behaviour at the anchor to pin: §1 shows a
context-limit rejection is returned as a generic error. A fixture recorded now would encode
**today's silence** — the raw provider string at `:2507` — as expected output, and a later fix would
have to defeat a golden file asserting the defect.

A #199-style capture of the reference CLI's behaviour is **also not available to this page** and
would not be admissible here anyway: this is a clean-room mechanism page, and the required behaviour
is Jack's, derived from Jack's own contract and code, not from an observation of another product.

---

## 7. Excluded by ruling

Compaction, collapse and snip are **not** recovery mechanisms (H-04 `WONT`
`docs/harness-implementation-plan.md:69`; H-29 WONT `:125`; H-65/H-66 register `TODO` `:71`,`:72`).
They may not appear as a rung, a fallback, or an "if all else fails".

The distinction that matters here: this page's ladder **moves** information to a path or a handle and
**marks** every move; the excluded paths **destroy** information and leave prose in its place. A
recovery ladder whose last rung is summarisation would be H-04 reintroduced under #548.

---

## 8. The dependency note that matters for core — and the honest count

**At the anchor only rungs 3 and 4 existed to reach for; rungs 1 and 2 landed after it.**

The measurements below are what §1–§4 were written against, and they are kept because they are
why the ladder is ordered as it is. What each one implies for the shipped tree has changed:

- **Rung 1 (#544)** — `tool-output-spill.md` §1 measured that **no tool marked its cut** at the
  anchor: foreground `Bash` unbounded, `Read` bounded silently, `Grep`'s `head_limit` schema-only,
  `Glob` hardcoded `"truncated": false`. **#544 has since landed**, so there is a spill to invoke.
- **Rung 2 (#545)** — `recall-by-id-handle.md` §2 records the measured fact that **none of the 27
  shipped tools is a resolver**: nothing takes an identifier and returns stored content
  (`sage_recall` requires a semantic `query`, not an id). **That measurement still holds, and it is
  not what makes rung 2 buildable.** §2 of that page *recommends mechanism (a)* — a path the
  existing `Read` opens, "no new tool needed — only that the stub carry the path" — because a path
  is not an identifier needing a new tool. Rung 2 is therefore implementable as a stub that names a
  real, surviving file, and that is what ships: `too_long.rs`'s second rung elides older results to
  a bounded head plus a marker naming the spill file, and its test redeems that path and compares
  bytes, so a stub that resolves to nothing is red. **What remains unbuilt is a *citable handle*
  distinct from a path** (`recall-by-id-handle.md`'s (b)); that is not a prerequisite for the rung.

**The honest statement for core, at this head:**

> Prompt-too-long recovery can spill an oversized tool result (rung 1) and stub older results
> behind a path `Read` returns verbatim (rung 2). It **cannot** shed images or pastes (rung 3) or
> memories (rung 4), because neither mechanism exists. So the ladder is honest at **two working
> rungs**, and the shed record names rungs 3–4 as skipped **with their reason** rather than letting
> the operator assume they ran.

**Sequence:** rungs 1–2 shipped first, as recommended here, precisely because they are the
highest-yield and the redeemable ones — and because the alternative, implementing #548 against the
full ladder, would have reached only rungs 3–4: shedding images and memories to compensate for a
tool result it could not bound. **That is the wrong thing to lose.**

---

## 9. Status ledger

The `At the anchor` column is what §1–§4 were written against and is kept as written. The
`After #548` column is what this branch ships; a row that changed says so.

| Element | At the anchor | After #548 | Proof |
|---|---|---|---|
| Overload classification (529/503) | **exists** | exists, unchanged | `agent.rs:5860-5873` |
| Context-limit classification | **absent** — falls to `_ => false` | **exists**, and disjoint from overload by status | `too_long::is_prompt_too_long`; test `a_context_limit_rejection_is_classified_as_too_long` |
| Context-limit → generic error | **exists** — the defect | **fixed**: recovered once, then Jack's own voice | `agent.rs` narrow arm; `too_long::refusal` |
| Gap parse | **absent** | **exists** (unit-aware, conservative when ambiguous) | `too_long::parse_stated_limit` + `gap` |
| One-retry latch pattern | **exists, for other retries** | used by #548 too, one bool per run | `:2355-2366` idiom; `agent.rs` `too_long_retried` |
| Fail-loud voice | **exists, unused** | **used**, with `blocking_refusal`'s rules | `thresholds.rs:152-162`, rules `:269-293` |
| Ladder rung 1 (#544) | **absent** | **exists** — spill oversized results | `too_long::narrow` rung 1; `narrow_replaces_an_oversized_result_and_marks_it` |
| Ladder rung 2 (#545) | **absent** — no resolver among 27 tools | **exists** — stub older results behind a path `Read` opens (that page's mechanism (a)) | `too_long::narrow` rung 2; `rung_two_stubs_older_results_behind_a_readable_path_and_spares_the_tail` redeems the path and compares bytes |
| Ladder rung 3 (#546) | **absent** | **absent** — no mechanism; the refusal names it as skipped | image-paste-budget.md §1 |
| Ladder rung 4 (#547) | **absent** | **absent** — no mechanism; the refusal names it as skipped | fixed-overhead-preflight.md §1 |

**One-line status: the rejection is classified, the gap is derived, the ladder runs two of its four
rungs, the retry is spent once, and a turn that cannot be fitted fails in Jack's own voice naming
what was removed and which rungs were not available.**
