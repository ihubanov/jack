# Spec: the per-request token ledger — what one model request sent, priced by source (#675)

**Area:** `area::core` · **Issue:** #675 · **Contract:** `docs/spec/core/context-window-contract.md`
§2.4 (the fixed-overhead terms this page reuses) · **Status:** **absent** — no token count reaches
any durable record today (measured: 0 of 143,625 assistant messages carry `usage`) ·
**Register:** none (Jack's own request accounting)
**Anchor:** every `file:line` re-read at `d82f1f063` for this page.

> **Clean-room:** Jack behaviour only. No reference source was read and no reference CLI was launched.

**This page exists to make the dynamic-memory claim falsifiable.** The claim is that Jack keeps the
request small and roughly flat as a session grows while full history keeps growing. Today nothing
records either number, so the claim is untested. One JSON line per model request is the measurement.

---

## 1. What is measured, and at which seam

A **request** is one model call: one `Request` handed to the provider. A **round-trip** may be two
requests (the #598 streaming recovery re-asks), so the ledger is one line per *call*, not per round.

The measurements split into two halves by when they exist:

| half | known | why there |
|---|---|---|
| **sent** — what the request carried | at assembly, before dispatch | the values only exist while the request is being built |
| **reported** — what the provider billed | after the response | the wire carries them on the reply |

Both halves must be captured in `Agent::stream_turn` (`crates/jack-core/src/agent.rs:5768`), because
that is the one place where the request is assembled (`agent.rs:5786-5790`) and the reply is read
(`agent.rs:5871`). A ledger written anywhere else would price a request the wire did not carry.

**The sent-half snapshot must be taken before `Request` is constructed** (`agent.rs:5822`), because
building the request moves `system_for_request` and `request_messages` into it. Reading them
afterwards is a compile error, not just a stale read — which is a useful property: the ledger cannot
drift into pricing a different request without failing to build.

## 2. The record

One JSON object per line, in this order. Counts only — **no prompt or reply text, ever** (§4).

| field | type | source |
|---|---|---|
| `ts` | RFC 3339 string | wall clock at write |
| `session_id` | string | `ThreadKey::session_id` (`virtualize.rs:556`) |
| `lane` | string \| null | the session's human name, when the caller supplies one (§3) |
| `turn` | integer | the conversation turn (§5) |
| `round` | integer | `turns` — provider round-trips in this `run` (`agent.rs:4210`) |
| `prompt_tokens` | integer \| null | `Usage::input_tokens` (`turn.rs:19`) |
| `completion_tokens` | integer \| null | `Usage::output_tokens` (`turn.rs:21`) |
| `cached_tokens` | integer \| null | `Usage::cache_read_input_tokens` (`turn.rs:33`) |
| `recall` | integer | tokens of the transcript-tier memory block |
| `decisions` | integer | tokens of the decisions/standing/pin tiers in the memory block |
| `tail` | integer | tokens of the verbatim conversation messages |
| `system` | integer | `FixedOverhead::system` (`preflight.rs:66`) |
| `skills` | integer | `FixedOverhead::skills` (`preflight.rs:68`) |
| `tools` | integer | `FixedOverhead::tools` (`preflight.rs:70`) |
| `other` | integer | sent tokens no term above claims (§2.1) |
| `split_method` | string | constant `"estimate_tokens/v1"` |
| `full_history_tokens` | integer | the counterfactual (§2.2) |
| `recall_path` | string | `hybrid` \| `keyword_only` \| `failed` \| `none` (§2.3) |
| `folded` | bool | whether this request was fold-shaped |
| `fold_dropped_messages` | integer | messages the fold kept off the wire (`agent.rs:7359`) |
| `model` | string | the model id this call was sent to |
| `context_window` | integer \| null | `config.context_window` (`agent.rs:163`) |
| `agent` | string \| null | the sub-agent id, `null` for the lead (`virtualize.rs:562`) |
| `parent_session` | string \| null | for a child, the session it shares (`agent.rs:111`) |

### 2.1 `other`, and the tolerance

`recall + decisions + tail + system + skills + tools + other` must equal the estimate of the request
as sent, **within 2 %** of that total or 64 tokens, whichever is larger.

`other` is not a fudge factor: it is the sum of the terms no column owns — the turn ledgers
(`append_turn_ledgers`), the read-budget block, the response-language anchor, and the mid-turn
recall delta — each of which rides the request but is not one of the four fixed-overhead terms.

The tolerance has two structural causes and both must be named in the test, not tuned away:

1. `estimate_tokens` sums **per block and rounds up each time** (`estimate.rs:36-40`), so the
   per-block ceilings accumulate and the whole-request figure drifts up with block count. The split
   and the whole must use the *same* function so they drift the same way; a second router would
   compare two rulers.
2. Images and documents are a flat `IMAGE_DOC_TOKENS = 2_000` (`estimate.rs:28`), and transcript-only
   `Event` blocks are priced `0` (`estimate.rs:56`). Both are deliberate and neither is a real count.

### 2.2 `full_history_tokens` — the counterfactual

The estimate of the **whole live transcript** at this request, i.e. what an agent with no dynamic
memory would have sent. The fold shapes the *request* only; the transcript is untouched
(`agent.rs:5830-5832`), so this is measurable as the sum of `estimate_tokens` over `messages` before
shaping.

It is `O(history)` per request. That cost is accepted: it is the one quantity the ledger exists to
show staying flat, so sampling it would remove the evidence. If it ever needs bounding, the bound is
a stated sampling fraction recorded in the line — not a silent cache.

### 2.3 `recall_path` — the one field with no producer today

Nothing in the tree distinguishes these; `grep -rn recall_path crates/` is empty. The values mean:

| value | meaning | how it is known |
|---|---|---|
| `hybrid` | at least one transcript query embedded and was ranked densely | `RecallDeps::embed_one` returned `Some` (`virtualize.rs:347`) |
| `keyword_only` | recall ran, but every query fell back to sparse ranking | every `embed_one` returned `None` |
| `failed` | recall was attempted and raised | the recall call returned an error |
| `none` | recall was not attempted — empty cue, unarmed store, or sub-agent with no tier | the call was not made, or returned empty for want of a cue |

`hybrid` and `keyword_only` are inferable from `embed_one`'s result inside
`recall_for_request_anchored` (`virtualize.rs:450-485`). `failed` and `none` have **no
representation** and must be assigned where the decision not to recall is made — not inferred later:
an empty result is not evidence of failure, and the codebase is uniformly fail-open, so treating
"empty" as "failed" would mislabel every healthy empty store.

### 2.4 `cached_tokens` is a breakdown, never an addend

`cache_read_input_tokens` counts tokens **inside** `input_tokens` (`turn.rs:27-32`), and
`UsageTotals::add` accumulates it alongside, never into, the prompt total (`agent.rs:1405`). The
ledger column carries the same meaning. **A reader must never add it to `prompt_tokens`** — doing so
roughly doubles a warm prefix — and the spec page states it here because it is the single field in
the requested list that is actively easy to get wrong.

## 3. Where the file lives, and how it is written

`<config-home>/ledger/<session-id>.jsonl`, where config home is `~/.jack`
(`JACK_CONFIG_DIR_NAME`, `jack-config/src/lib.rs:48`; resolved by `resolve_config_home`, `:92`). It
sits beside `scratch/`, `jobs/`, `dynmem/`, `sessions/`.

**One file per session, appended, never rewritten.** The write discipline is copied from
`debug::line` (`jack-cli/src/debug.rs:98`) and `ReportLog::append` (`agent.rs:1000-1014`): open
`create + append`, write **one complete line** in a single `write_all`, then the newline. This is
what makes concurrent writers safe — the model-call thread and every sub-agent all log into the same
file, and a buffered writer would interleave partial lines. A torn line is worse than a missing one,
because it makes the file unparseable rather than incomplete.

Extension is `.jsonl`, deliberately: `SessionStore::latest_session_id` scans project dirs for
`*.jsonl` stems, so the ledger **must not** be written inside a project transcript directory
(the `*.reports.ndjson` precedent, `agent.rs:939-944`).

### 3.1 Retention

The #671 cleanup rules apply only as an **explicit retention limit**, never as session-end removal:
`~/.jack/ledger` is not session scratch, and the whole point is field data that outlives the session
that produced it. A retention policy is a separate, stated number.

### 3.2 The switch

On by default. `JACK_TOKEN_LEDGER=0` (or `false`/`off`/`no`) disables it, following the existing
falsy convention (`jack_dynmem::scope_mode_from_env`, `dynmem.rs:87`). A disabled ledger writes no
file and creates no directory — "off" must not leave an empty `ledger/` behind, which would read as
"the ledger ran and recorded nothing".

## 4. What must never reach the file

The record holds counts and identifiers only. Two rules, both testable:

1. **No text** from any message, tool result, memory item, or model reply. The test asserts by
   construction: build a request whose every text block carries a unique sentinel, run the write, and
   assert the sentinel appears **nowhere** in the file. A field list cannot prove absence; a sentinel
   can.
2. **No credentials or paths from the request body.** `lane`, `model`, `session_id` and `agent` are
   the only strings, and each is an identifier the operator already sees.

## 5. `turn` and `round`

- `round` is the existing `turns: u32` (`agent.rs:3752`), incremented per provider round-trip and
  reset per `run` (`agent.rs:4210`).
- `turn` is the conversation turn — the operator's ask, which a tool loop must not inflate. **No such
  counter exists today** (`grep -n "user_turn\|turn_index" agent.rs` is empty). It is added at the
  run's entry and incremented per accepted user turn, so a ten-round tool loop logs one `turn` and
  ten `round`s.

This distinction is why both fields are in the record: `round` alone cannot tell a long tool loop
from a long conversation, and those are the two shapes the claim is about.

## 6. Done-when, restated as tests

1. **One line per request.** A two-call run (primary + recovery) writes two lines; a ten-round loop
   writes ten.
2. **The fields above are present and typed** as specified, on a request with no usage reported
   (`prompt_tokens: null`, not `0` — "the provider did not say" is not "it was free").
3. **No message text reaches the file** (§4, sentinel test).
4. **The split sums to the whole within the stated tolerance** (§2.1), with the tolerance's cause
   named in the test.
5. **Sub-agent requests carry `agent` and `parent_session`.**
6. **Disabled writes no file and no directory** (§3.2).

## 7. What this page does not decide

- Whether `full_history_tokens` is measured every request or sampled (§2.2) — measured, until a
  bound is needed.
- A retention limit (§3.1) — out of scope for this issue.
- Any use of the data. The ledger is evidence; nothing reads it back in this change.
