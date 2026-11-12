# Spec: the recall-by-id handle — a stub the model can redeem (#545)

**Area:** `area::core` · **Issue:** #545 · **Contract:** `docs/spec/core/context-window-contract.md`
§2.2 · **Status:** mechanism pinned; **absent at the anchor** (no handle exists, and no resolver
exists) · **Register:** none (Jack's own request assembly, not a reference-parity gap)
**Anchor:** every `file:line` below was re-read at `dd302a3e` for this page. The two call sites the
contract cited were **verified again here rather than inherited** — both hold.

> **Clean-room:** Jack behaviour only. No reference source was read and no reference CLI was
> launched to write this page.

**This page does not restate the contract.** The rule ("every automated shed leaves a token the
model can see, or the turn fails loudly") and the fail-open invariant live in the contract page
§1 and §2.2. This page pins the **mechanism** §2.2 marked *partial*: what a handle is, what must
redeem it, and what a test may assert about it.

---

## 1. What the handle IS

> A **handle** is a stable, model-citable identifier attached to every item that has been stubbed
> or shed out of the request, such that citing it returns the item's original, unsummarised
> content.

**Stability is the whole property.** A handle that points somewhere at the moment of the stub but
not at the moment of the cite is worse than no handle, because the model is told a recovery exists
and then refused. It must be stable in three specific senses, each of which the tree gives a reason
for:

1. **Stable across a retry.** A provider retry re-sends the same request. If the handle were
   generated per-send (a sequence number minted at serialisation), the retried request would carry
   a handle the earlier answer referenced — and could differ. The handle must be a property of the
   *item*, minted once, not of the send.
2. **Stable across a fold re-cut.** The fold keeps a cached stable prefix and a tail that regrows
   (`FoldOutcome::Continued`, `crates/jack-dynmem/src/virtualize.rs:1067-1075`). The tail boundary
   moves between requests. A handle must not change because the boundary moved past it.
3. **Stable for as long as it is redeemable** — not one moment longer, and the stub must not imply
   longer. A handle whose backing is released at turn end must be understood by the model to have
   turn scope.

### What it must NOT be

- **Not an index into a mutable array.** This is the decisive one, and the tree demonstrates why:
  `trim_tail_to_cap` evicts with `tail.remove(0)` (`crates/jack-dynmem/src/virtualize.rs:1010`).
  Every removal shifts every later index by one, so an index-as-handle silently re-points at a
  *different* item after the next trim — the worst failure mode available, because it resolves
  successfully to the wrong content.
- **Not a byte offset** into a request whose shape is rebuilt per call.
- **Not a path unless the file provably survives the turn.** A path is a legitimate handle only
  where the writer leaves the file in place for the session's life. A temporary file unlinked at
  turn end is an index into a mutable filesystem, with the same failure as above.
- **Not a content hash**, unless something actually indexes by it. A hash is *stable* but is a
  lookup key, not a citational handle: the model can cite it and nothing resolves it. That is
  decoration with extra steps.

### The one id-shaped precedent already in the tree

`RecalledItem` carries `pub id: String`, documented as a **"Stable id — the dedupe key that stops a
decision re-appearing as its own transcript chunk"** (`crates/jack-dynmem/src/virtualize.rs:167-168`).
This is the right *shape* — a stable string id on the item, not a position — and it is the pattern
to copy. But it is not a handle for shed history: it keys **recalled memory** (decisions, facts,
prompts), which were never in the request to be shed. The mechanism is precedented; the coverage of
*shed history* is what does not exist.

---

## 2. What resolves it

**The honest answer, measured: nothing does today.** 27 tools ship
(`crates/jack-cli/src/generated/self-map.json`, `static.tools.entries`): `Agent`, `AskUserQuestion`,
`Bash`, `Edit`, `EnterPlanMode`, `ExitPlanMode`, `Glob`, `Grep`, `ListPeers`, `Monitor`, `Read`,
`SendMessage`, `StopWorker`, `TaskOutput`, `TaskStop`, `TeamCreate`, `TeamDelete`, `TodoWrite`,
`WebFetch`, `WebSearch`, `Write`, `remember_fact`, `sage_backlog`, `sage_recall`, `sage_reflect`,
`sage_task`, `sage_turn`. **None takes an identifier and returns stored content.**

`sage_recall` is the one name that looks like a resolver and is **not** one, so it is called out
rather than left to be discovered: its schema takes `query` (semantic) plus `top_k`,
`min_confidence`, `domain`, `scope`, `federated`, `federate_chains`, with **`required: ["query"]`**
and no id field (`crates/jack-cli/src/sage.rs:383-404`). It searches memory by meaning; it cannot
redeem a handle, and a handle is not a query. Do not satisfy this page by pointing a stub at
`sage_recall`.

**Without a resolver the handle is decoration, and #545 fails its own Done-when.** That is stated
here plainly rather than designed around, because a spec that assumes a resolver would hand core an
unimplementable page.

### What a resolver must do

Specified from requirement, since none exists:

1. **Return the original bytes verbatim.** Not a summary of them. A resolver that summarises is
   compaction in a new coat, which is excluded ([§4](#4-what-is-excluded-by-ruling)).
2. **Be re-citable.** Redeeming the same handle twice returns the same bytes. The model may cite a
   handle, be interrupted, and cite it again.
3. **Fail loudly on an unknown or expired handle** — a visible, actionable error. It must never
   return empty content for a handle it cannot resolve: an empty answer is indistinguishable from
   "the original was empty", which is the silent-lie pattern the contract exists to forbid.
4. **Be available mid-turn.** A stub in the request being built must be redeemable within the same
   turn. A resolver that only works after the turn boundary cannot serve a fold that happens before
   the request is sent.
5. **Account for its own cost.** Redemption re-inflates the request. If the redeemed bytes push the
   history back over `limits.budget` (`crates/jack-dynmem/src/virtualize.rs:35`), the next
   `should_virtualize` re-folds and re-stubs the item the model just redeemed — a redemption loop.
   **This is the real cost of the mechanism, not a hypothetical**: the resolver and the re-budget
   loop (contract §2.2) must agree that a redeemed item is protected from immediate re-eviction, the
   same way `live_step_start` already protects the step in flight from the trim
   (`virtualize.rs:975-977`).

### The two candidate mechanisms, and what is actually available

- **(a) A path the existing `Read`/`Bash` can open.** Requires the stub to carry a **real, surviving
  path**. Cheapest of the two: `Read` already exists, and #544's spill path is the model for it
  (background output is already written to `{id}.log` and announced,
  `crates/jack-tools/src/bash.rs:795`). No new tool needed — only that the stub carry the path.
- **(b) A new tool taking an id.** Requires adding a tool to the surface. This is the fallback where
  no file survives.

**Recommendation:** (a) wherever a file exists or can cheaply be written; (b) only for content that
has no on-disk home. Neither exists as a *handle-carrying* mechanism today.

### Why the current stub is not a handle — measured

The resident-eviction stub is the closest thing in the tree, and it demonstrates the defect the
handle removes. It reads:

```
{head}\n[jack: elided from resident memory: {elided} bytes — the full result is in the session transcript]
```

(`crates/jack-dynmem/src/resident.rs:260`; tag at `:89`; image/document variant at `:379`). It
carries **a size and a claim — no id and no path**. Three problems follow, each independently
fatal to a handle:

1. **It names an unaddressable location.** "the session transcript" is not something the model can
   cite. The transcript path exists in the codebase (`SessionStore::transcript_path`,
   `crates/jack-core/src/session.rs:132`) but the stub does not carry it, and no tool takes a stub
   to it.
2. **The named location may not hold the content yet.** By the module's own account, "the caller
   writes the full turn to the session file **before the next turn starts**, and the release only
   ever mutates the in-memory copy" (`resident.rs:52-54`). The release runs *during* the turn
   (`crates/jack-core/src/agent.rs:2283`, `:2874`). So at the moment the model reads the stub, the
   content it is pointed at is not guaranteed to be on disk — the claim is at best true after the
   turn boundary, and the stub does not say so. *(Limit of this measurement: I read the module's
   documented ordering and the release call sites; I did not trace the exact write call to prove
   per-case ordering.)*
3. **It cannot distinguish expiring from permanent.** A model that believes the transcript is a
   lasting location will cite it after it has been rotated or resumed past.

This is exactly the "stub carrying a claim that resolves to nothing" case the contract §2.2 forbids.
The handle replaces the claim with an address, and the resolver makes the address work.

---

## 3. The observation — what a test may assert

Written so a test can be authored from this page alone. Each clause names what is *seen* or what
must be *absent*; none requires reading the handle's internals.

**At the moment of the stub, the model sees:**

- the item's head, up to the configured head budget, so it still knows what the result began with;
- the shed size, so it can judge whether redemption is worth a call;
- a **handle** it can cite, in a form the resolver accepts.

**After redeeming, the model sees:**

- the original content **verbatim** — byte-for-byte the payload, not a paraphrase;
- a marker that this is a **redeemed original**, not live content, so the model can tell the two
  apart (the same discipline as contract §1's "announced ≠ accurate": the model must be told which
  it is holding).

**Must be ABSENT (each is a separate assertion):**

1. **A stub carrying a handle that resolves to nothing** — cite it, get an error, never silence.
2. **A stub whose handle resolves to a summary.** A shortened answer here is compaction, excluded.
3. **A request whose message count dropped with no marker at all.** This is the silent-drop case,
   and it is the one assertion that holds **today, before any handle exists**: it is written against
   the wired fail-open half ([§5](#5-the-already-wired-half-do-not-rebuild)), not against the handle.
4. **A handle that changes when the tail is re-cut** — cite the same item before and after a fold
   whose tail boundary moved; the handle must be identical, because `tail.remove(0)`
   (`virtualize.rs:1010`) is exactly what would make a positional handle drift.
5. **A redemption that re-triggers the fold with no second marker** — the loop in §2.5.

**Driving the observation without a live model.** Every clause above is a property of what Jack
*sends*, so a test can assert it on the request bytes: build a history over budget, fold, inspect
the emitted attachment for a handle (present: 3's positive half; absent: 3's negative half), then
call the resolver and compare bytes. No model call is needed for any of it. The only clause needing
a resolver to exist is the round trip in clause 3 — and that is the honest gap
([§7](#7-what-this-page-cannot-make-observable)).

---

## 4. What is excluded by ruling

Compaction, collapse and snip are **not** recovery mechanisms under this contract and may not appear
here as a path. H-04 (full compaction) is `WONT` (`docs/harness-implementation-plan.md:69`);
H-29 is WONT (`:125`); H-65 (reactive compaction) and H-66 (snip) are register `TODO` (`:71`, `:72`)
— registered is not available. Concretely for this page: a resolver that returns a **summary** is
compaction by another name and violates §3's must-absent clause 2.

---

## 5. The already-wired half — do not rebuild it

The fail-open replacement policy is already in place and is **not** what is missing. In
`shape_request` (`crates/jack-core/src/agent.rs:4304-4325`): with no recall configured, an empty cue,
or below budget, the full message list is returned unchanged (`:4310-4313`, `:4322-4325`), so a fold
only ever replaces history when recall produced a replacement. Budget constants at
`crates/jack-dynmem/src/virtualize.rs:35` and `:60`; production arms recall via
`with_dynmem_store` (`crates/jack-cli/src/turn.rs:1619`, `crates/jack-cli/src/interactive.rs:1318`)
and `with_dynmem_recall` (`crates/jack-cli/src/subagents.rs:609`).

**The relation, stated so it is not conflated:** the wired half guarantees *no drop without a
replacement*; the handle guarantees *the replacement is redeemable*. A release that stubs and cannot
be redeemed satisfies the first and fails the second. **The handle is the missing half, not a
replacement for this half.**

---

## 6. The two call sites that must become retrievable

Both **re-verified at `dd302a3e` for this page**, not inherited from the contract:

### 6.1 `release_resident_with` — `crates/jack-core/src/dynmem.rs:481`

Signature at `:481-484`; it delegates to `jack_dynmem::evict_resident_payloads(messages, limits)` at
`:485`, and is called on the live path at `crates/jack-core/src/agent.rs:2283` and `:2874`.
Its eviction **rewrites the body in place and preserves message structure**: no message is removed,
and the last `DEFAULT_RESIDENT_KEEP_RECENT = 16` messages are never touched
(`crates/jack-dynmem/src/resident.rs:75`, structure guarantee at `:37-41`).

**What must change:** the rewritten body gains the handle. The insertion point is easy here because
the message survives — the stub *is* the carrier.

### 6.2 `trim_tail_to_cap` — `crates/jack-dynmem/src/virtualize.rs:962`

Signature at `:962-966`; it removes items with `tail.remove(0)` at `:1010`, and is called from
`fold_history` and its predicates (`:1041`, `:1057`, and test arms at `:1224`, `:1845`, `:1892`).

**What must change:** the handle is emitted into the **replacement**, because the item itself is
gone. This is the asymmetry that shapes the design:

| | `release_resident_with` | `trim_tail_to_cap` |
|---|---|---|
| What happens to the item | body rewritten, message kept | item removed from the tail |
| Where the handle goes | **in the stub** (the body) | **in the replacement** (prefix/attachment) |
| Why a positional id fails | less exposed | `tail.remove(0)` shifts every later index |

Same handle contract, two different insertion points — which is why §1's "not an index into a
mutable array" is a requirement and not a preference.

---

## 7. What this page cannot make observable

- **Presence and round-trip are separable, and only one is testable today.** A test can assert that
  a stub carries a handle and that the unmarked-drop case never occurs — both hold as assertions
  against the wired half. The positive round trip (shed → cite → original bytes) **cannot** be
  tested until both the handle and a resolver exist; before then the test can only assert absence.
- **The model's use of the handle is never observable here.** This page can prove what the model was
  *shown* and what redeeming *returned*. It cannot prove the model *used* it. That limit is the
  contract's, and is cited rather than restated: `docs/spec/core/context-window-contract.md` §5.
