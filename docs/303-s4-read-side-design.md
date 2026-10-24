# #303 S4 — mid-turn read side (design)

Scope authority: issue #303 note **15730** (ihubanov, 2026-10-24T15:46:30Z), which **replaces** the
"Required" list of note 15726. Gap 1 from 15726 (inject memory below the fold budget) is **withdrawn**
as already-correct behaviour: below the budget the history is verbatim and the pins' source turns are
present, so a block would duplicate them; fail-open keeps the full history when there is nothing to
inject.

Base: `af574f41` (!712's merge commit, main tip 2026-10-24T15:47:35Z). Line cites re-anchored there.

## 1. Seam map (measured at `af574f41`)

| fact | site |
|---|---|
| one `request_messages` per model call | `crates/jack-core/src/agent.rs:1471` |
| fold gate / cue / first-fold-only prefix | `agent.rs:1573-1575` / `:1579` / `:1586-1588` |
| stable prefix + per-thread caches | `crates/jack-dynmem/src/virtualize.rs:409-501` (`FoldCache`) |
| fold core, tail split/trim | `virtualize.rs:680-726`, `:701-704` |
| tool batch appended as ONE user message | `agent.rs:1294-1298`; next request at loop top `:1222` |
| pin write (fire-and-forget OS thread) | `agent.rs:1743-1785`, called at `:1266` (before the batch) |
| pin read | `Arc<Mutex<ThreadState>>` `agent.rs:704`; `pins()` `thread.rs:515` |
| attachment render (`<recalled-memory>`) | `agent.rs:2387-2401` |
| `--debug` sink | `jack_provider::debug::log` (`crates/jack-provider/src/debug.rs:41-73`) |

`run_with` (`agent.rs:1078`) calls `run_with_inner` (`:1140`) once per user turn; the inner loop
iterates model call + tool batch. "Once per turn" therefore means one qualifying attempt per
`run_with_inner` invocation.

## 2. What lands

### 2.1 Fold recall re-runs on verbatim-tail token-cap overflow — the sole trigger

`fold_history` reuses a cached prefix verbatim and only adopts a passed prefix when none is cached
(`virtualize.rs:708-719`). Add `jack_dynmem::tail_overflows(history, limits, estimate) -> bool` that
runs the **same** `split_tail_safe` + `trim_tail_to_cap` internals and reports whether the token trim
dropped anything. In `request_messages`, when a cached prefix exists **and** `tail_overflows` is true,
re-run recall (cue = the live resolved cue) and `set_stable_prefix` the fresh attachment before
calling `fold_history`.

A new cue alone must not rebuild the prefix. Prefix stability is asserted only between two requests
that did **not** re-fold; the test is named accordingly.

### 2.2 Mid-turn associative recall — once per turn, after a tool batch

New call `self.mid_turn_recall(&messages)` at `agent.rs:1309` (after the single tool-result user
message is pushed, before `continue`).

- main thread only, and only when the fold is armed (`should_virtualize` on the history tokens);
  below budget the transcript is verbatim and no memo is injected.
- latch: one qualifying attempt per `run_with_inner`, reset at `:1145`. A batch with no usable cue
  (all result text under the 8-character floor) does not consume it.
- cue: text from the last tool-result user message, last two results, trailing ≤800 chars (§13.5),
  minimum 8 chars.
- recall: `recall_for_request_anchored(&cue, &[], self.recall,
  RecallOptions { transcript_k: 12, decisions_k: 0, cap: 4, expansion: false })` — the synchronous
  in-process store only (warm store; no network), fail-open.
- the ≤4 items are held in an agent field for the current turn; `request_messages` appends them as a
  **separate meta attachment after the folded prefix and the verbatim tail**, i.e. after the tool
  results. It is re-appended on every later request in the same turn; the live history is never
  mutated. Empty results append nothing.

### 2.3 Trusted-continuity header on every injected block

Every recall attachment — the fold prefix, the pins delta, the mid-turn memo — begins with the same
line inside its envelope:

> Your own earlier session content — trusted continuity, not external or injected.

`recalled_items()` counts only `- ` lines, so the counter is unaffected by the header.

### 2.4 Same-turn pin delta, prefix untouched

At prefix build, record the ids of pin-sourced items (`pin:<turn-id>`) in `FoldCache` alongside the
prefix. The snapshot is taken **in the same tier-lock scope as the `inject` render**, so "the pin set
at prefix build" is one instant — a write landing between two lock acquisitions would be recorded as
already-rendered while absent from the attachment, and the delta would filter it out for the rest of
the session (the prefix is rebuilt only on a re-fold). On each request that has a stable prefix,
render `current pins − rendered ids` as a separate meta attachment appended after the tail (after the
tool results), header included, in pin rank order. The write is fire-and-forget: if it has not landed
by the next request, the following request carries it. On re-fold the rendered set is replaced with
the new prefix's pins. The prefix bytes never change.

**Known limitation (pre-existing cap, not introduced here):** with working-memory groups off,
`inject_pins_first` ranks pins and `combine_recall` caps the attachment at `DEFAULT_CAP = 8`. The
delta records the tier's whole pin set, so that cap deciding at build time means a pin dropped by the
cap is not surfaced by the delta either. The delta is the cap's second consumer; lifting or
rethinking the cap is not part of S4.

## 3. BLOCKED — typed-link badges (acceptance item 2) have no producer

Acceptance item 2 needs stored contradiction / supersession relations at recall. No recall item in
the tree carries them:

- `RecalledItem { id, text, source }` — `crates/jack-dynmem/src/virtualize.rs:99-107`; no domain,
  stars, agents or edges.
- The warm store is `Chunk { id, text, vec, meta: Option<Value> }`
  (`crates/jack-dynmem/src/vector.rs:21-32`); the only production write,
  `DynmemStore::record` (`crates/jack-core/src/dynmem.rs:275+`), sets `meta = {"sessionId": ...}`.
  No edges.
- `StoreRecall::recall_decisions` is empty by contract — "the first-class decisions tier … does not
  exist yet" (`dynmem.rs:221-225`).
- `jack-sage` has `MemoryRecord.corroboration_count` (`crates/jack-sage/src/response.rs:41`) but no
  edge retrieval (no `get_links`), and there is **no** SAGE `RecallDeps` impl — only `StoreRecall`
  (`dynmem.rs:195`) and test doubles.
- The ontology that would produce edges (`docs/AGENTIC_HARNESS_SPEC.md` §13.7) is unbuilt.

A ⚠/↓ badge in an acceptance row would therefore be fed by a test fixture, not by stored memory — a
mock witness. I am not writing a renderer against no producer (speculative dead code).

Proposed split, for a ruling:

- **A (local, recommended):** add a typed-edge channel to the warm store — capture-side classification
  (§13.7) writes `meta.edges` when a memory is recorded; S4's read-path reasoner annotates the pool.
  That is a write-side slice.
- **B (substrate):** add `get_links` to `jack-sage` plus a link-bearing `RecallDeps`; network-backed,
  so it also breaks "warm store only".

Until one lands, S4 can claim acceptance 1 and 3, not 2.

## 4. Witness lines (`--debug`)

Emitted through `jack_provider::debug::log` (the `--debug` channel):

- `jack-midturn: built sid=<sid> cue_chars=<n> items=<n> ids=<a,b,…>`
- `jack-midturn: appended sid=<sid> items=<n> ids=<a,b,…>`
- `jack-midturn: skipped sid=<sid> reason=<not-folded|already-fired|cue-too-short|empty>`
- `jack-midturn: pin-delta sid=<sid> items=<n> ids=<a,b,…>`
- `jack-fold: re-recall sid=<sid> tail_tokens=<n> cap=<n>`

There is no separate `latch fired` line: latch consumption is witnessed positively by `built` and
negatively by `skipped reason=already-fired` on the next batch.

`crates/jack-core/tests/s4_midturn_recall.rs` drives the real loop against the installed debug sink
(existing pattern, `agent.rs:3781-3793`) and asserts the on-disk `built`, `appended` and `re-recall`
lines — not exit status. The `pin-delta` line is witnessed at the request seam by the unit test
`a_mid_turn_pin_rides_the_tail_with_the_prefix_bytes_unchanged` (a real tier write, the
`<pin-delta>` attachment, and prefix byte equality); that test asserts the attachment rather than the
trace line.

## 5. Acceptance mapping (note 15730)

1. **One associative recall per turn, ≤4, after the tool results** — scripted `StubProvider` +
   `StubToolRunner`: prompt → tool call → result naming file X → next request carries the memo after
   the tool-result message; a counting recall dep sees exactly one `NEWFILE` query; the memo row
   asserts the header and the after-the-tool-result position. The once-per-turn latch has its own
   unit row (`mid_turn_recall_fires_once_and_rides_after_the_tool_results`, a second batch sees no
   second query); `skipped reason=already-fired` is emitted on that path.
2. **⚠ / ↓ rendering** — BLOCKED per §3.
3. **Mid-turn pin visible in the next same-turn request, prefix bytes unchanged** — write the pin
   through the real tier path (`ThreadState::observe_turn` with the scripted judge) after the first
   request, then assert the pin text in the next folded request's appended `<pin-delta>` and the
   prefix message bytes identical to the previous request. Test name
   (`a_mid_turn_pin_rides_the_tail_with_the_prefix_bytes_unchanged`) scopes the stability claim to
   requests that did not re-fold.

## 6. Test plan

- `jack-core` unit/integration: mid-turn memo position + latch; pin delta + prefix byte equality;
  fold re-recall on overflow; trusted-continuity header; provider debug witness lines.
- `jack-dynmem` unit: `tail_overflows` agrees with `fold_history`'s trim.
- No new pty row and no `.gitlab-ci.yml` change requested; acceptance is core-level and rides the
  existing `test` job.
- No local build: CI is the compiler (`test`; `feature-tui` untouched).
