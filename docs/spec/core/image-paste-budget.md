# Spec: the image and paste budget — what is bounded, in what unit, and what the model is shown (#546)

**Area:** `area::core` · **Issue:** #546 · **Contract:** `docs/spec/core/context-window-contract.md`
§2.3 · **Status:** **absent** — nothing bounds either path before send (measured below) ·
**Register:** none (Jack's own request assembly)
**Anchor:** every `file:line` re-read at `dd302a3e` for this page. **One cite in the issue brief did
not match the tree and is corrected here** (§1 note).

> **Clean-room:** Jack behaviour only. No reference source was read and no reference CLI was launched.

**This page does not restate the contract.** §2.3 pins the requirement (proactive image and paste
budget **before send**) and records it as absent. This page pins the **mechanism**: the entry paths,
the unit of enforcement, what is shown, and what cannot be done today.

---

## 1. The entry paths, exhaustively — traced, not assumed

The brief noted it had not traced the live paste path. I did. There are **three** routes by which
payload weight reaches a request, plus one notable **absence**:

### Path 1 — a tool-read image

`Read` on an image file calls `jack_bridge::read_image(&path)` (`crates/jack-tools/src/read.rs:143`),
which returns a base64 `image` block carried as `Outcome::data` (`:151`). The model-visible text is a
short summary — `format!("image file read: {display} ({size} bytes)")` (`:150`) — while the block
rides beside it.

`read_image` itself (`crates/jack-bridge/src/lib.rs:132-145`) does: resolve the media type, read the
file, **reject empty**, and return `image_block(&base64_encode(&bytes), media_type)`. **There is no
size check whatsoever.** Any readable image is base64-encoded whole, at the usual **4/3 expansion**.

### Path 2 — a tool-read document (PDF)

`Read` on a document takes the branch at `crates/jack-tools/src/read.rs:124-134`: the model sees
`jack_bridge::document_read_result(...)` (a short string) and the binary is base64-encoded into the
**transcript-only** `tool_use_result` (`:130-133`), which the wire adapter projects off the request
(the `tool_use_result` doc at `crates/jack-provider/src/event.rs:98-102` says exactly that). So this
path's payload **does not reach the wire** — it is transcript weight, not request weight.

**Correction to the brief:** `read.rs:132` is `&jack_bridge::base64_encode(&bytes)` inside the **PDF**
branch, not the image block. The image block is constructed in `jack_bridge::read_image`
(`lib.rs:144`) and called at `read.rs:143`. Both are real base64 sites; they differ in whether the
bytes reach the model.

### Path 3 — an operator paste (text) — the path nobody has bounded

This is the one the brief asked me to trace, and it is the significant finding.

The composer has a **display** gate: `PASTE_INLINE_MAX_CHARS = 200`
(`crates/jack-cli/src/interactive.rs:66`), documented as keeping a paste "out of band behind a
placeholder" so "the prompt stays readable" (`:62-66`). On `Event::Paste`, any multi-line or
over-200-char paste is stored in a `HashMap` and replaced in the composer by
`"[pasted #{id}, {lines} lines]"` (`:4103-4112`).

**Then, on submit, the full text is put back:**

```
:3847   // T-15: THIS is where the request is built — expand every
:3848   // placeholder back to its stored blob so the model receives the
:3849   // real content; a dangling id is left verbatim (never panics).
:3850   let text = expand_pastes(&text, &paste_store);
```

So the 200-char gate bounds **what the operator sees in the composer**, never **what the model
receives**. A 5 MB paste is stored out of band, expanded in full, and sent. The doc comment is
honest about its purpose — readability — and no code bounds the expansion. **This is an unbounded
path with no marker and no budget**, and it is the clearest instance of the contract §2.3 gap.

### The absence — there is no image paste path

I looked for one and did not find it. The clipboard surface is **copy-out only** (OSC 52 plus a
clipboard tool, `crates/jack-tui/src/tui.rs:2077-2091`); nothing reads an image from the clipboard
into a request. So "paste budget" today means **text paste** (path 3); images arrive through the
`Read` tool (path 1) or not at all.

Path 3 must not be forgotten because this issue is titled "image and paste": the operative risk it
names covers **any large payload**, and the unbounded route is a text paste, not an image.

### Fixture shapes, and what they do and do not pin

The request-shape fixtures sit at `crates/jack-cli/src/turn.rs:3648` (`image`) and `:3653` (`pdf`);
note both carry **4 bytes** (`"AAAA"`). They pin the **envelope**, so an implementation must keep
that shape — but they cannot pin a budget, because a 4-byte payload is not a budget event. **Do not
mistake these for budget coverage.**

---

## 2. Where the budget is enforced, in what unit, and who owns the number

**Before the request is assembled, on the payload itself — never after a rejection.** Same reasoning
as the fixed-overhead preflight (`docs/spec/core/fixed-overhead-preflight.md` §2): an after-the-fact
bound is a recovery path wearing a budget's name, and it has already spent a round trip.

### The unit is BYTES, not tokens — and this is the central measurement of this page

The obvious design is "cap images by their token estimate". **The tree forbids it**, and it is
important to see why rather than rediscover it:

- `estimate_value` prices an embedded image as a **flat `IMAGE_DOC_TOKENS`**, and the code says so
  in as many words: *"An embedded image or document is a flat cost, NOT priced by payload length"*
  (`crates/jack-context/src/estimate.rs:80-81`).
- `IMAGE_DOC_TOKENS = 2_000` (`crates/jack-context/src/estimate.rs:28`, doc `:9`).

**A 4 KB PNG and a 40 MB PNG both cost 2 000 tokens.** Enforcing the budget on the token estimate
would therefore let any image through at a fixed price — the budget would be decorative for exactly
the payloads it exists to catch. The flat constant is *correct for accounting* (a provider bills an
image at roughly a fixed token cost, not proportional to file size) and *useless for bounding*, and
the two purposes must use different units.

> **So: the token estimate answers "what does this cost the model"; the payload budget answers "how
> much are we willing to send". The first is flat by design; the second must be in bytes.**

Note this is not a contradiction to reconcile — it is why both exist. Nothing here changes
`IMAGE_DOC_TOKENS`; the budget simply does not consult it.

### The byte arithmetic

- Measure the **decoded** payload length (the file bytes actually read) — this is the stable,
  auditable number.
- The wire cost is the base64 form: `ceil(bytes / 3) * 4`, i.e. **4/3 the payload**, which is what
  `base64_encode` produces. A budget may be stated on either, but **the form must be named**,
  because a 4 MB budget means different things measured before or after encoding — and the gap is
  exactly where an off-by-a-third bug lives.
- **Pin the decoded form** as the budget's unit, since it is the number the operator can check with
  `ls -l` and the number that survives a change of encoding.

### Who owns the number

A **named constant in `jack-context`**, beside `IMAGE_DOC_TOKENS` and the byte ratios — that crate
already owns "the numbers that govern request size", so a new budget number must not live as a
literal at a call site. It must be **overridable from the environment** following the existing
precedent for the one other size knob, `JACK_CONTEXT_WINDOW`
(`crates/jack-core/src/agent.rs:145-147`), because the right budget depends on the deployed model.

**The value is not set by this page.** No calibration exists in the tree for "how many bytes of
image a deployed provider will accept", so this page pins the **mechanism and unit** and states that
the number is to be chosen and made configurable — inventing a figure here would be a guess dressed
as a requirement.

### Scope: the budget applies to paths 1 and 3, and to path 2's transcript weight

Path 2's bytes never reach the wire, but they **do** reach the session file and every subsequent
`--resume` replay, so it is bounded for memory rather than for request size. A budget that ignored it
would leave the transcript-side weight unbounded while congratulating itself on protecting the
request.

---

## 3. What the model and the operator are shown — and the redemption gap, stated plainly

### The bounded form is a visible marker plus a dropped payload

When a payload exceeds the budget, the request carries a **marker block in the payload's place**; the
payload itself is **not sent**. It is not truncated-and-sent, not sampled, not re-encoded smaller —
those would be summarisation under a different name (see §6).

**The marker carries:**

1. **What it was** — media type or "pasted text", so the model knows the kind of thing it lost.
2. **How big it was** — the decoded byte size, and the line count for a paste.
3. **Where it came from** — the file path for a `Read` image (the path is stable for the session if
   the file survives the turn, the same condition `recall-by-id-handle.md` §1 sets for a path to be a
   handle), or "operator paste" for path 3.
4. **Why it was cut** — that the payload budget was exceeded, naming the budget.

**Dimensions are NOT available and this page will not promise them.** `read_image` does not parse the
image: it resolves a media type from the extension and base64-encodes the bytes
(`crates/jack-bridge/src/lib.rs:132-145`). Emitting width×height would require an image decoder
(a new dependency and a new failure mode) — so the marker carries **bytes and media type only**
unless a decoder is deliberately added. Say so rather than writing a field that cannot be filled.

### The redemption gap — there is no way back, today

`docs/spec/core/recall-by-id-handle.md` §2 records the measured fact that **none of the 27 shipped
tools is a resolver**: nothing takes an identifier and returns stored content, and `sage_recall` is
not one (it requires a semantic `query`, no id). 

**Therefore an image or paste cut by this budget cannot be redeemed by the model.** The honest
description is:

> The bounded form is **a marker plus a dropped payload**. The model learns that content existed,
> what it was, and how big it was — and cannot obtain it.

This is deliberately still worth doing: a model that knows it lost 6 MB of image reasons correctly
about its own ignorance, while a model that silently received nothing does not. **A marker is not a
substitute for the content; it is a substitute for silence.**

Two things this page will **not** claim:

- **Not** that the file path is a redemption mechanism. A later `Read` of the same path would hit
  the same budget, so the path is provenance for the operator, not a handle the model can redeem.
- **Not** that dropping is lossless. It is lossy by design, made acceptable only by being **visible**.

When a resolver lands under #545, the marker's path/id can be promoted to a real handle. Until then
the marker must not *promise* retrieval it cannot deliver — a marker that says "available on request"
with no resolver is worse than one that says "not sent".

### The operator side

The operator sees the bounding **at the moment it happens**, not only in a later transcript: the
payload size, the budget, and which payload was cut. For a **paste**, the operator also learns at
submit time that their paste was bounded — before the turn runs on content the model never saw. A
paste that silently proceeded would leave the operator believing the model read what they pasted.

---

## 4. The observation — what a test can assert

### After an over-budget image

- The request contains a **marker block** where the payload would be, carrying §3's four fields and
  **no base64 payload**.
- **Must be ABSENT: full base64 in the request past the budget with no marker.** This is the
  load-bearing assertion — it is the exact current behaviour of path 1, so it fails today for the
  right reason.
- **Must be ABSENT: a payload silently dropped with nothing said.** A missing block with no marker is
  the silent shed the contract forbids, and it is the failure mode a naive "just skip big images"
  fix produces.

### After an over-budget paste

- The request contains the marker, not the blob — **and the pre-existing `[pasted #id, N lines]`
  expansion at `interactive.rs:3850` means the current code sends the blob**. The test that pins the
  fix asserts the blob is absent from the request message.
- The operator sees a message naming the size and the budget at submit time.

### Driving it with no live provider call

Everything above is assertable on the **request bytes**, so no model call is needed: build a payload
just over the budget and assert the request's serialized messages contain a marker and no payload
substring; then one just under, and assert the payload is present. Both are pure local assertions.

**The one thing needing a live call** is whether a real provider would have accepted the payload —
i.e. whether the chosen budget is right. This page does not claim that (§7).

---

## 5. No conformance fixture — and why that is deliberate

**No fixture pins this behaviour.** There is nothing to pin: **no bounding behaviour exists at the
anchor** on either path (§1), so a fixture recorded now would freeze today's *absence* — full base64
on the wire, full paste expansion — and encode it as **expected output**. A future fix would then
have to fight a golden file that asserts the defect.

The §4 assertions are written as **test clauses** in this page instead. When a budget exists, its
observation becomes fixture-worthy; until then the only honest thing to record is the marker's
required shape, which is pinned as spec text rather than as captured bytes.

---

## 6. Excluded by ruling

Compaction, collapse and snip are not recovery or budgeting paths (H-04 `WONT`
`docs/harness-implementation-plan.md:69`; H-29 WONT `:125`; H-65/H-66 register `TODO` `:71`,`:72`).
For this page specifically, a bounded payload may be **replaced by a marker** (§3) — it may **never**
be downscaled, re-encoded at lower quality, summarised into prose, or sampled down to a few lines.
Each of those is the excluded path wearing a budget's name, and each produces content the model
cannot tell apart from the real thing.

---

## 7. What cannot be measured without a live provider call

- **Whether a given payload would have been accepted.** Bounding is a policy chosen in advance, not a
  measurement of the provider's limit.
- **The right budget value.** Uncalibrated here; §2 says so instead of inventing a figure.
- **Whether the model used the marker.** This page proves the marker was **shown**, never that the
  model **used** it — the contract's §5 limit, cited rather than restated.
- **The provider's true per-image token cost.** `IMAGE_DOC_TOKENS = 2_000` is a shipped assumption,
  not a measurement, and this page does not re-derive it.

---

## 8. Status ledger at the anchor

| Element | Status | Proof |
|---|---|---|
| Image base64 block built | **exists, unbounded** | `jack-bridge/src/lib.rs:132-145`, call `read.rs:143` |
| PDF base64 to transcript only | **exists** (off the wire) | `read.rs:124-134`; `event.rs:98-102` |
| Paste composer display gate | **exists** (display only) | `interactive.rs:62-66`, `:4103-4112` |
| Paste expansion into request | **exists, unbounded** | `interactive.rs:3847-3850` |
| Image paste path | **absent** (clipboard is copy-out) | `tui.rs:2077-2091` |
| Image priced by size in tokens | **no — flat by design** | `estimate.rs:28`, `:80-81` |
| Payload budget (any unit) | **absent** | no bound in `read_image`; none on expansion |
| Marker for a bounded payload | **absent** | nothing to attach it to |
| Resolver for a bounded payload | **absent** | recall-by-id-handle.md §2 (27 tools, none a resolver) |

**One-line status: both paths are unbounded, the token estimate is deliberately flat so it cannot be
the ruler, and a bounded payload today cannot be redeemed.** This page pins the unit, the marker and
the observations; the wiring is the implementation.
