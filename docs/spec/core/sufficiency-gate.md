# Spec: the sufficiency gate — the direction for every verdict (#549)

**Area:** `area::core` · **Issue:** #549 · **Contract:** `docs/spec/core/context-window-contract.md`
§2.6 · **Status:** **implemented; revised by #838** (measured below) ·
**Register:** none (Jack's own request assembly)
**Anchor:** every `file:line` re-read at `dd302a3e` for this page. §1–§1.2 **revised at #838**.

> **Clean-room:** Jack behaviour only. No reference source was read and no reference CLI was launched.

**This page does not restate the contract.** §2.6 pins the *requirement* (an insufficient verdict
keeps the context the turn is working on) and deliberately leaves the `None` direction implicit.
**This page is that decision.** It settles the direction for all three verdicts so core does not
invent one at implementation time.

> **#838 superseded §1's original direction.** #549 read both `Insufficient` and `Unmeasured` as
> *"keep the full history"*. That is not a context policy, it is the absence of one, and it failed
> when measured: a 212-message lane ran to 1,660 messages and 760k tokens, and one session reached
> **1,048,577 tokens against a 1,048,576-token window** and was refused by the provider outright —
> after the turn had already been spent. §1.2 records the revision and the replacement rule.

---

## 1. The direction for each verdict

The judge returns a probability, not a boolean, and "no answer" is a value it can return. The three
outcomes are therefore:

| Verdict | Meaning | What the gate does |
|---|---|---|
| **sufficient** — `p >= bar` | the recalled context answers the cue | folds at the session's own limits |
| **insufficient** — `p < bar` | the recalled context does not answer the cue | folds too, at the **widened** limits (§1.2) |
| **`None`** — not measured | judge unreachable, timed out, or malformed | folds at the session's own limits |

**All three fold.** The verdict no longer decides *whether* the context is shed; it decides **how
much of it rides verbatim**. `verdict_permits_fold` is therefore a constant `true`, and it stays a
function so the call sites and their logs keep asking the question in one place.

### 1.1 Why `None` folds

The tempting reading of `None` is "keep everything, it is the safe side" — and the first half of that
is right for a reason that is not about probabilities at all: `None` means **the check did not
happen**, and a check that did not happen is never consent. The module's own design says so:
`did_recall_suffice` documents `None` as *"fail-open"* and refuses to fabricate a number — *"`p=null`
is the honest form of 'not measured', never a fabricated `0.0`"*
(`crates/jack-dynmem/src/thread_judge.rs:194-196`).

What #838 corrected is the **consequence**. Under #549 an honest null meant *no fold at all*, so a
judge that was merely unloaded — a local process, not a network path — silently disabled folding for
the whole session and left nothing but the window to stop it. That is the same class of defect the
gate exists to prevent, one level up: an unverified judge deciding the shape of every request.

The distinction is not lost by folding, it **moves**. It now decides how wide the kept window is.

### 1.2 What `Insufficient` changes — one bounded step, not "keep everything"

An insufficient verdict still says something real: the recalled context cannot answer this cue, so
more of the conversation has to ride verbatim. It buys that with **one bounded step** —
`widen_limits` doubles the engage budget and the tail cap (`WIDEN_FACTOR = 2`) and then caps the
result **well below the model window**:

- the output reserve is withheld first (`min(model_max_output, window / 4)`), because the reply has
  to fit after the prompt — a request sized to the raw window is one the provider refuses on the
  *response* side instead;
- a quarter of what is left stays unspent, because the tail is not the whole request: the recalled
  attachment, the read ledger, the memory blocks and the language directive all ride after the fold;
- the trigger is floored at the widened tail cap, because a trigger below the cap cannot free
  anything and would re-fire every request releasing nothing.

A factor is what buys bounded growth; "keep everything" does not. The verdict is now an input to a
sizing decision rather than an on/off switch.

### 1.3 The independent net: the request never leaves over the window

Neither the widen nor any other branch is trusted to have bounded correctly. The **assembled**
request is measured at the last seam before it is sent and cut oldest-first until it fits — the
figure that failed was measured on the assembled request, so the check is too (`fit_request_to_window`,
`crates/jack-core/src/agent.rs`).

The cut is the cue-less bound, which keeps the live ask and the step in flight whole (#333/#339): a
net that dropped the question being asked would trade one failure for a worse one. A request already
inside the bound is returned **byte-identical**, so the net is inert on an ordinary step, and a
request that still does not fit — one whose ask alone is over — is logged `over=true` rather than
promised to fit.

This is a **net under the branches, never a substitute for them**: a request cut only by the net has
lost its recall, and the cut is the loudest possible signal that a branch above failed.

### The bar, and its honesty

The gate needs a threshold to turn `p` into a verdict, and **no threshold is applied to sufficiency
today** (§2 below: nothing compares the value to a bar). Two requirements, one of them explicitly
unmeasured:

1. **The bar must be a named, single constant** (`SUFFICIENCY_BAR` or equivalent), not a literal at
   the comparison site. **Do not reuse `JUDGE_BAR`** (`crates/jack-core/src/dispatch.rs:43`,
   `0.7`): that constant is the report-back gate's bar for *"did the model report its outcome"*, a
   different question, and borrowing a number tuned for one question to answer another is how the
   two silently drift.
2. **The value is UNMEASURED.** No calibration exists in the tree for "how likely is it that this
   recalled context answers this cue". This page therefore pins the **direction** (high enough that
   a false *sufficient* is rare, since false sufficient is the silent failure and false insufficient
   is the loud one) and pins that the number is a named constant to be calibrated — it does **not**
   invent a figure and present it as measured. A future calibration replaces one constant.

---

## 2. What "gating" means mechanically — measured against what the tree has

**Today the judge is instrumentation, not a gate.** Three measurements make that precise.

### 2.1 The verdict arrives after the fold is already built, and is discarded

`judge_sufficiency` is called at `crates/jack-core/src/agent.rs:4564` — **after** the fold has been
computed, logged (`:4541-4561`) and is about to be returned at `:4566`:

```
:4563   if thread.is_main() {
:4564       self.judge_sufficiency(thread, cue, &prefix);
:4565   }
:4566   (self.assemble_folded(messages, prefix, tail), true)
```

The fold is returned on the next line **regardless of what the judge says**. Its return type is
`()` (`:4786`) — the function cannot influence the caller, by construction. So the verdict is
recorded and thrown away.

**Required:** the verdict must be **available before the fold commits**. Concretely, `:4564` must
move above the fold's construction and its result must decide whether `assemble_folded` runs at all
or the full-history path (`FoldOutcome::Unchanged`, `:4566`'s sibling at `:4580`) is taken instead.

### 2.2 Arming is conditioned on a debug sink

`crates/jack-core/src/agent.rs:1872-1874`:

```
:1872   if sink_path.is_some() {
:1873       agent.dynmem_judge = Some(judges.transport());
:1874   }
```

The judge is armed **only when there is somewhere to write its line**. So today the gate exists only
under `--debug`. That is the instrumentation contract, and it is correct *as instrumentation* — but
a gate whose behaviour depends on a debug flag is not a gate: **the shipped default path has no
judge at all**, and a test of the gate would silently pass while gating nothing.

**Required:** arming must be **independent of `--debug`**. The sink governs where the verdict is
*reported*; it must not govern whether it is *consulted*. The two are separable and must be
separated.

### 2.3 `None` on unreachable or timeout, and what it must NOT mean

`did_recall_suffice` is `Option<f64>` (`crates/jack-dynmem/src/thread_judge.rs:198-213`); the `?` at
`:211` on the transport call means **unreachable, timed out, or malformed all collapse to `None`**.
The timeout is `SUFFICIENCY_TIMEOUT_MS = 30_000` (`crates/jack-dynmem/src/thread_judge.rs:170`).

Per §1: **an unavailable judge must not silently mean "sufficient".** Today it does not mean anything
— the value is formatted into a line (`sufficiency_line`, `crates/jack-dynmem/src/debug.rs:194`) and
read by no code. Once the gate is real, `None` must take the **keep-full-context** branch, which is
also the branch that must be *tested*, because it is the branch a live deployment will actually hit
whenever the judge child is down.

### 2.4 The latency this imposes, named

A synchronous pre-fold judge adds up to `SUFFICIENCY_TIMEOUT_MS` (30 s) to a fold when the judge is
slow. This is acceptable for one reason already established in the tree: folds are rare by design —
the continuing-fold arm exists precisely so that folds stay *"far rarer than steps"*
(`crates/jack-core/src/agent.rs:4568-4571`). A gate on a rare event may cost real latency; the same
cost on every step would not be acceptable. **A gate that fires per-step is out of scope and must
not be built on this page.**

---

## 3. The observation — what a test can assert, and how it drives a verdict

### 3.1 The three verdicts, as observable

| Verdict | The model sees | Must be ABSENT |
|---|---|---|
| **sufficient** | the folded request: prefix attachment + verbatim tail, the fold marker present | — (a fold is expected here) |
| **insufficient** | the **full** history, unmarked | **a fold boundary / fold marker after an insufficient verdict** |
| **`None`** | the **full** history, unmarked — identical to insufficient | **a fold boundary after `None`**; and a judge that only ever runs with `--debug` |

The "must be absent" column is the load-bearing half: **a fold boundary appearing after an
insufficient or `None` verdict is the single failure this page prohibits.** Asserting its absence is
what makes the gate testable, because the wire bytes are otherwise identical to a legitimately
folded request.

### 3.2 Driving a verdict with no live model call — the doubles already exist

A fake judge transport **already exists in the tree**, so no new test double is required:

- `FixedJudge(f64)` — `crates/jack-core/src/agent.rs:12009-12021`; answers every check id with a
  fixed probability, explicitly *"so a test can pin `fire` … vs `no fire`"*.
- `UnreachableJudge` — `crates/jack-core/src/agent.rs:12024-12036`; returns `None`, documented as
  *"the fail-open path"*.

So all three verdicts are drivable with **no network and no model**: `FixedJudge(0.9)` for
sufficient, `FixedJudge(0.1)` for insufficient, `UnreachableJudge` for `None`. A test asserts on the
assembled request — marker present or absent — which needs no model call for any of the three.

*(Detail worth knowing, not worth guessing at: both doubles live inside the crate's `#[cfg(test)]`
module, so a new test either lives in that module or copies the same shape. This page does not claim
they are importable from outside it.)*

### 3.3 The `--debug`-independence test, stated as its own assertion

Because §2.2 is the defect that makes the gate untestable in production form, it gets a test that
does not depend on any verdict at all: **arm the session without a debug sink and assert the judge
still ran.** Without this, every other test in this page can pass while the shipped path has no judge.

---

## 4. What this page must not overreach

This page can prove **what the model was shown** and **what the gate did with a verdict**. It cannot
prove the model *used* the recalled context well, nor that a "sufficient" verdict was *correct* —
only that the gate honoured it. That limit is the contract's and is **cited rather than restated**:
`docs/spec/core/context-window-contract.md` §5.

Two further limits, specific to this page:

- **The bar is unmeasured.** §1 states that plainly. A test can prove the gate honours whatever bar
  is configured; it cannot prove the bar is right, because no calibration data exists.
- **Verdict correctness is the judge's problem, not the gate's.** A wrong verdict faithfully applied
  is a gate working correctly on a bad input. This page pins the *plumbing*; the judge's own
  accuracy is #225's surface and is not re-specified here.

---

## 5. Excluded by ruling

Compaction, collapse and snip are not recovery paths (H-04 `WONT`,
`docs/harness-implementation-plan.md:69`; H-29 WONT `:125`; H-65/H-66 register `TODO` `:71`,`:72`).
For this page specifically: an insufficient verdict must **keep the full context**, and the gate must
never be reinterpreted as a licence to summarise it instead — "we could not fit so we shortened" is
the excluded path wearing the gate's name.

---

## 6. Status ledger at the anchor

| Element | Status | Proof |
|---|---|---|
| `did_recall_suffice` (the measurement) | **exists** | `thread_judge.rs:198-213` |
| `sufficiency_from_verdict` | **exists** | `thread_judge.rs:190-192` |
| The verdict **gates** a fold | **absent** | return type `()` at `agent.rs:4786`; called after the fold at `:4564`, folded request returned at `:4566` regardless |
| Armed independently of `--debug` | **absent** | `agent.rs:1872` requires `sink_path.is_some()` |
| A bar applied to `p` | **absent** | only consumer is `sufficiency_line` (`debug.rs:194`); nothing compares to `JUDGE_BAR` or any constant |
| `None` direction | **absent** (undecided) | `?` at `thread_judge.rs:211` yields `None`; no code branches on it |
| Fake transports for tests | **exist** | `agent.rs:12009-12021`, `:12024-12036` |

**So #549's Done-when is not met today, and the honest one-line status is: the measurement exists,
the gate does not.** This page supplies the missing decision; the wiring is the implementation.
