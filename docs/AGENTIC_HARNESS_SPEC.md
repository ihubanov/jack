# Agentic Harness — Implementation-Ready Behavioral Specification

## 0. Purpose and reading guide

This document specifies, at the behavioral and architectural level, a self-hosted command-line agentic harness: a long-horizon coding/research assistant that drives a locally-hosted reasoning model through a disciplined turn loop, executes tools, manages a bounded context window, spawns and governs subordinate workers, carries persistent institutional memory across sessions, and coordinates multiple concurrent sessions. It is written so that an implementer with no access to the original source and no prior context can rebuild the system end to end.

Three model *roles* recur throughout and are never conflated:

- **The reasoning model** — the main agent. Streams text, hidden reasoning, and tool-use requests. Runs with reasoning/thinking enabled.
- **A calibrated yes/no judge** — a single shared oracle service that turns a typed question into a probability read from one constrained output token. Used for every "is this X?" meaning-decision in the system. Runs on the *same* model/endpoint as the main agent by default; accuracy is dialed by reasoning effort, not by swapping models.
- **A small utility model** — short, cheap, non-reasoning calls (auto-naming, titling, one-line summaries, token-count probes). Falls back to the main model if unconfigured.

A separate **sentence-embedding model** (semantic, 1536-dimensional) serves recall and tool matching.

**Two cardinal cross-cutting principles** govern almost every design decision and should be treated as requirements, not style:

1. **Fail-open where safety is not at stake; fail-closed where an action mutates durable state.** Every optional enrichment degrades to plain behavior on any error. But any decision that *edits persistent memory, moves ranking, spawns work, or exports data off the machine* treats an unavailable judge as "do not act."
2. **Never report success that was not verified, and make silence impossible.** A dropped message, a lost write, a skipped step, and a never-triggered path must all be *visible*, never indistinguishable from success. Numerous subsystems exist specifically to convert silent degradation into a surfaced signal.

---

## 1. Deployment topology and runtime composition

### 1.1 The harness as a retargeted client

The harness speaks a single rich **messages protocol** (structured content blocks: text, reasoning, tool-use, tool-result, images/documents) and points that protocol at any server implementing it — typically a locally-hosted inference gateway. There is **no** legacy completion-style translator in the main loop; the local server is expected to speak the messages protocol directly. All configuration and state live under the harness's **own private configuration home**, kept strictly separate from any co-installed mainstream tool's directory so the two never read or pollute each other's settings, registries, or memory.

### 1.2 Launcher, profiles, and capability tiers

A launcher script loads a named **profile** (environment file) that sets the endpoint, the model-tier names, and the private config home, then starts the harness. Profiles are selectable; a default loads with no arguments. The launcher resolves two stacked **capability tiers**:

- **Base capability (default on):** wraps the single local model in a verification discipline — a behavioral system-prompt overlay (§2), elevated reasoning effort, an edit-review gate, and a turn-end verification gate (§10).
- **Memory capability (opt-in):** everything in the base tier, **plus** a persistent consensus-memory network (§13), plus parallel-worker teams (§11, §14), plus an optional cross-model judge endpoint, plus adaptive mid-turn recall and self-observation overlays. Selecting it swaps in a larger asset bundle (overlays + hook wiring + worker-agent templates) and wires the memory network's tool bridge into the session.

Explicit command-line flags override environment defaults, which override built-in defaults. Turning the base capability fully off yields a vanilla client (no overlay, no effort bump, no gates).

### 1.3 Overlays appended to the system prompt

The active capability tier appends one or more **behavioral overlay** documents to the system prompt (§2). The memory tier additionally appends: an **adaptive mid-turn-recall** overlay (recall sparsely when memory is cold, aggressively when warm), a **self-observation / capability-ratchet** overlay (inherit the best prior result on hard problems, record only verified advances), and, when verification is disabled for a session, a **reduced-verification** overlay that still forbids claiming unverified success.

### 1.4 Reasoning-effort control

When a capability tier is active the harness requests elevated reasoning effort. Because the local gateway ignores the protocol's native effort field, effort is instead passed through a **chat-template keyword-argument** channel the gateway forwards into the model's template (see §15.3). An optional thinking-token budget is passed best-effort by the launcher but is ignored by the gateway, so it has no effect in practice.

### 1.5 Feature-flag gating

A runtime feature-flag mechanism gates many behavioral modules on/off independently (reactive compaction, context collapse, request virtualization, token-budget continuation, coordinator mode, background sessions, snip, extract-memories, and so on). A module behind an off flag must be byte-for-byte inert. The spec notes each flag-gated module as "gated"; a rebuild should provide an equivalent per-module switch.

### 1.6 Interactive vs. headless/server mode

The same fully-bootstrapped runtime runs in two shapes:

- **Interactive CLI** — a single user driving a terminal session.
- **Long-running server** — a thin wrapper starts an HTTP/streaming API over the identical bootstrap. It exposes: create-session (returns a session id + a per-session sandbox working directory), send-message (server-sent-events stream of partial deltas and status), a permission-decision endpoint (human-in-the-loop approval relayed back), health, and a brain/memory-inspection endpoint. Controls: a bind host/port; an optional mandatory bearer token (required whenever binding non-localhost); a per-IP rate limit (default 120 req/min); a max-concurrent-turns setting (default 1 = fully serialized; >1 lets *different* sessions run concurrently while each session's own turns stay sequential); an auto-approve-all-tools bypass for trusted automation; and partial-delta streaming (plumbed; the live UI needs token-by-token text and a status line, but the default is uncertain — see §19). The memory-network node lifecycle (start-if-down / stop-on-last-exit) is **not** owned by the server wrapper; it is owned by reference-counting session-start / session-end hooks plus the judge service's own auto-provisioning (§8). The server wrapper only reports whether the node is connected and proxies its dashboard.

A held CLI session (`--input-format stream-json --output-format stream-json`) can also be driven by the local supervisor that launched it. The supervisor creates a Unix socketpair, passes one end to Jack and names its number with `--bridge-fd <n>`; permission prompts, questions and interrupts then travel over the other end, as `herdr-agent-stream/1`. The descriptor serves one connection, and holding it is the permission. When that connection ends, pending and later prompts are denied, and the session goes on until stdin ends. A line that is not UTF-8 ends it; any other malformed line after `hello` is answered with an `error` frame and changes nothing. The supervisor must:

- send `hello` with `from_seq: 0`, because a prompt can be raised before `hello` arrives and only the replay delivers it. The replay holds the last 1024 frames, and also repeats prompts that were already resolved, each followed by its `*_resolved`;
- keep its own end out of Jack: create the pair close-on-exec and pass only Jack's end, because a process that holds the supervisor's end can answer every prompt;
- close its own copy of Jack's end, so that it sees end of file when Jack exits;
- keep a terminal pane's variables (`HERDR_PANE_ID`, `HERDR_BIN_PATH`) out of Jack's environment: the flag is refused when they are set.

### 1.7 Private tool-server declarations

The harness reads a project's shared tool-server manifest **and**, additionally, a private manifest in the same directory tree that the mainstream tool never reads. Private servers (or private credentials for a shared server) go in the private manifest; on a name clash the private one wins. Same format and same per-project approval as the shared manifest.

---

## 2. The behavioral system-prompt overlay (the agent's operating discipline)

The overlay reframes the agent from a prompt-answerer into **a senior research engineer running a verification loop**, calibrated to task weight (a one-line factual answer needs none of it; multi-step or code/file work needs all of it). Its mandated behaviors, each of which downstream mechanisms *enforce*:

- **Confirm before you change.** A request to "do X" authorizes investigating and *proposing* a change, not editing immediately. For any non-trivial change (multi-step, new files, touching more than one place, not easily reversible, or intent uncertain) the agent must stop after planning, present a concise proposal, and **yield the turn** to await explicit approval. Presenting a plan and applying it in the same turn is explicitly *not* approval. Skip the gate only for trivial, reversible, unambiguous edits.
- **Produce → Check → Correct.** After a change, verify against **ground truth** (run tests/build/linter, execute the code and read real output) — never against the agent's expectation. If a check cannot be run, say so and state precisely what is unverified. One-shot-and-stop is a failure mode; the loop ends when a real check passes.
- **Belief revision.** State working hypotheses explicitly ("Hypothesis: …") so they can be audited. When evidence contradicts a hypothesis, discard and restate it out loud rather than rationalizing forward. Delegate surprising results and decision points to a fresh-context auditor rather than self-judging.
- **Graceful recovery.** On a failed step, re-plan — never retry the identical call verbatim.
- **Calibration.** State confidence honestly; "unverified" and "I'm guessing" are correct when true.
- **Stop, or keep watching.** When the turn depends on an event outside it — a CI pipeline, another session, a merge — either keep watching that event inside the turn until it lands or fails, or stop and say plainly that you are stopping, naming who must resume it. Never end the turn promising to continue later: nothing will wake the agent, and that promise cannot be kept.
- **Large data via scripts, never through context** *(memory-tier addition, not base)*. Never pull a large file/table/log into context (the gateway times out on oversized requests, and the model reasons worse over pasted rows than a script does). Write a script that reads → transforms → writes a file, then read back only the small result.
- **Delegation and long-horizon planning.** Lay out stages first; delegate independent sub-investigations and verifications to subordinate workers; always check a worker's output against ground truth (a same-model worker shares the parent's blind spots — its value is fresh, uncontaminated context).
- **Memory discipline** (memory tier) — see §13.6.
- **Vision/video via a describer** *(memory-tier addition, not base)*. The text-only main model cannot see; attached images are auto-transcribed by a separate vision model and injected as a described-image text block, with a focused follow-up tool for OCR/detail and a watch-video tool for clips.

**Tiering:** the base tier carries the discipline from "confirm before you change" through graceful recovery and calibration; the memory-discipline, large-data-via-scripts, and vision/video behaviors are appended only by the memory tier. A reduced-verification session keeps the honesty rules but drops the formal self-verification passes and verification sub-agents.

---

## 3. The conversation engine and turn lifecycle (outer layer)

The engine owns per-conversation state that persists across turns: the message history, a file-read cache, cumulative token usage and cost, and a permission-denial log. Each submitted user message starts one **turn-submission** that yields a stream of structured events and ends with exactly one terminal **result** event.

**Per-submission sequence:**

1. Reset turn-scoped discovery tracking (e.g., which capabilities were surfaced this turn).
2. **Assemble the system prompt** from parts: a default or caller-supplied prompt; optionally a memory-mechanics block (a short block describing the memory directory and how to read/write it, injected only when a custom prompt is combined with an explicit memory opt-in); optionally an appended policy block. User-context and system-context key/value maps are fetched alongside: string-keyed maps populated by the host application and by context providers (project environment, current working state, injected reminders). The user-context map is prepended to the request's messages; the system-context map is appended to the system prompt.
3. **Process the raw input** — expand slash commands and attachments; possibly rewrite the model or allowed-tool set. If the input resolves entirely to a local command (no model needed), emit its output as synthetic messages and return a **success** result immediately.
4. **Persist the user message to the transcript before any model call** — so a process killed before the first response is still resumable.
5. Emit a **system-init event** announcing the active tool set, integrations, model, permission mode, commands, sub-agent definitions, and skills.
6. Enter the inner query loop (§4), relaying its events and tracking usage/stop-reason.

**Terminal result subtypes (enforced at this layer):** *success* (carries final text, usage, cost, any captured structured output); *max-turns error*; *max-budget error* (checked after every relayed message: cumulative cost ≥ the configured budget aborts immediately); *max-structured-output-retries error* (a required JSON-schema output not produced within a retry cap, default 5); *error-during-execution* (the loop returned in an unrecognized state — the diagnostic carries a turn-scoped slice of an in-memory error ring buffer, bounded by a watermark captured at turn start so a rotating 100-entry buffer cannot leak prior turns' errors).

**Interruption.** One abort controller per conversation. The abort *reason* matters: "user submitted a new message mid-turn" injects no synthetic interruption (the new message is the context); any other reason injects a synthetic user-interruption message. Abort is cooperative — checked before each tool runs, during streaming, and after tool execution.

---

## 4. The inner query loop (core state machine)

The loop drives one agentic exchange and iterates. It carries mutable cross-iteration state: the message array, tool-use context, auto-compaction tracking, an output-token recovery counter, recovery-attempted flags, a pending tool-summary promise, an "already-blocked-once" flag, the turn counter (starts at 1), and the reason the previous iteration continued. Two optional pre-turn seeders run once (inert unless their flags are on): an auto-dispatch seeder (may hand the whole turn to a team, §11.5) and a recipe/ranking seeder (recalls a learned tool ranking, §13.5). One specific self-continuation path (queue-drain) is hard-capped at 3 per loop call to guarantee termination.

### 4.1 Pre-request context management (fixed order)

Applied cheapest-first so an earlier reduction makes a later one a no-op (full detail in §5): per-message tool-result byte budget → history snip (gated) → micro-compaction → context collapse (gated) → request virtualization (gated) → auto-compaction. If none fired and auto-compaction is disabled, a **hard blocking-limit** check may emit a prompt-too-long error and terminate — *skipped* whenever a recovery subsystem (reactive compaction / context collapse) is active, because those need the real server error to react to.

### 4.2 Model request and streaming

Call the model with assembled messages (user-context prepended), the full system prompt (system-context appended), thinking config, the **active tool set**, and the abort signal.

- **message-start** reseeds the current-message usage accumulator.
- Each **assistant** message is appended; its tool-use blocks are collected and set a follow-up flag. **The presence of tool-use blocks — not the model's declared stop-reason — is the sole loop-continuation signal** (the declared stop-reason is treated as unreliable).
- **message-delta** captures the authoritative stop-reason (it arrives only here) and updates usage.
- Tool-use inputs are **backfilled on a clone** before being yielded to observers; the original model-emitted bytes are never mutated, to keep the prompt cache byte-stable. A clone is produced only when backfill adds fields.

**Fallback model:** a mid-stream fallback-trigger error (see §15.4) with a configured fallback switches models, discards all partial assistant content from the failed attempt (emitting tombstones so the UI drops invalid partial reasoning), optionally strips reasoning signatures, emits a "switched model" notice, and retries the request once.

### 4.3 Withheld recoverable errors

Certain model-produced errors are **withheld from the event stream** until the loop knows whether it can self-heal (a downstream consumer that terminates on any error field would otherwise kill a recoverable session): prompt-too-long, oversized-media rejection, output-token-limit hit, and first-occurrence degenerate-output (a repetition loop the stream guard aborted). They are still appended to the assistant list for the recovery logic.

### 4.4 Post-stream recovery (no follow-up tool calls)

Inspect the last assistant message:

- **Prompt-too-long:** first drain staged context-collapses (cheap, guarded against double-retry); else one reactive compaction; else surface the error and terminate. Deliberately does **not** run stop hooks (running them on a non-response creates an error→hook→retry spiral).
- **Oversized media:** reactive compaction with image-stripping, single-shot.
- **Degenerate output:** detect it, discard the reply from the conversation **and never write it to memory**, then retry once; if the retry is also degenerate, stop the turn with a visible error. Discarded replies are logged for debugging. Deliberately does **not** compact, collapse or snip (operator ruling 2026-11-12, #380 note 28459 — replacing "force one compaction", which resolved to the `WONT` H-04; `docs/spec/core/post-stream-recovery-degenerate.md`).
- **Output-token-limit:** if the capped default output limit (8,000) was in use, retry the same request once at an escalated limit (64,000) with no extra turn (this escalation is flag-gated, and skipped when an output-token limit is set by configuration); otherwise inject a "resume mid-thought, break work into smaller pieces" message and retry, up to 3 attempts; then surface the error.
- Any other API error: skip stop hooks, terminate cleanly (the model simply produced nothing actionable).

### 4.5 Stop hooks (turn-end verification gate)

If the model produced a normal response with no tool calls, the turn-end hooks run (§10). Outcomes: **prevent-continuation** → terminate; **blocking** → the hook's feedback is appended as an instruction and the loop continues, giving the model exactly **one** self-correction chance, with that retry forced **non-streaming** (atomic, so a complex tool call cannot be dropped by a streaming gateway). A second block (already-blocked-once) is honored as prevent-continuation so a stubborn model cannot loop.

### 4.6 Token-budget continuation (gated)

After stop hooks pass, an optional per-turn target can keep the turn going: disabled for sub-agents or budget ≤ 0; while cumulative tokens are below 90% of the target and progress is not diminishing, inject a "keep working, don't summarize" nudge and continue; after ≥3 continuations, stop if both the last and current token deltas fall below 500 (diminishing returns). The target is parsed from the user's prompt in a shorthand form (a leading "+" then a number with a k/m/b suffix, e.g. "+500k", "+2m") or a verbose form (e.g. "use 2M tokens"), with multipliers k/m/b = 10^3 / 10^6 / 10^9.

### 4.7 Tool-execution path and mid-turn injection

When follow-up tool calls exist, execute them (§6). After the batch, the loop may inject (each as an attachment seeding the next request): a **queued-command drain** (queued prompts / notifications addressed to this thread, consumed); a **mid-turn peek** (gated; folds the queued prompt whole without consuming it, no truncation, deduped once per run); a **memory prefetch** (once-per-turn associative prefetch started at loop entry, consumed when settled, filtered against the file-read cache); a **skill-discovery prefetch**; and **mid-turn adaptive recall** (gated, §13.5). Tools are refreshed between turns so mid-turn-connected integrations become available. Each tool-result→next-request transition increments the turn counter; exceeding max-turns emits a notice and terminates.

### 4.8 Reason vocabulary (conceptual labels)

These are conceptual names; the implementation uses snake-case identifiers, the "tool-use" continuation is the ordinary next-turn transition, and the output-token reasons are the recovery/escalate identifiers. Terminal reasons: completed, blocking-limit, image-error, model-error, aborted-streaming, aborted-tools, prompt-too-long, stop-hook-prevented, hook-stopped, max-turns. Continue reasons: tool-use, reactive-compact-retry, output-token-recovery, output-token-escalate, collapse-drain-retry, stop-hook-blocking, token-budget-continuation, queued-command.

---

## 5. Context-window management pipeline

### 5.1 Token accounting and thresholds (derived from the model's context window)

- A **summary reserve** of 20,000 tokens is withheld for the summary the compactor will produce (sized from the observed 99.99th-percentile summary length).
- **Effective window** = context window − min(model max output, 20,000), clamped non-negative (a negative value would make the threshold trip forever).
- **Auto-compaction threshold** = effective window − 13,000.
- **Warning / error** states are both raised 20,000 tokens below the threshold; because the two buffers are equal, the "error" band never fires independently of the "warning" band (a known quirk — a rebuild wanting a distinct error band must give it a smaller buffer).
- **Hard blocking limit** = effective window − 3,000; at or above it the request is refused until compaction occurs.
- Percent-remaining shown to the user = round((threshold − usage)/threshold × 100), floored at 0.
- The window ceiling, threshold percentage, and blocking limit are each overridable for tuning.

**Auto-compaction suppression guards** (will not fire when): the request originates from the summarizer or a memory-extraction fork (recursion guard); a dedicated context-agent is the caller and collapse is on; auto-compaction is disabled; a reactive-only mode is active; or context collapse is active (collapse owns headroom then). Beyond these guards, auto-compaction also has independent environment kill-switches and remote-config gating. The per-turn token budget (§4.6) carries a decrement — each compaction subtracts its pre-compaction window from the remaining budget, so repeated compactions draw it down.

### 5.2 The four compaction modes

| Mode | Lossy? | Summary model call? | Keeps verbatim tail? | When |
|---|---|---|---|---|
| **Full / externalized-memory compaction** | Yes (older turns → summary) | Yes / No | No / Yes | At the threshold, on manual request, or as the prompt-too-long fallback |
| **Micro-compaction** | Tool *results* only | No | n/a | Every turn, pre-request, as pressure builds or the cache goes cold |
| **Reactive compaction** | Yes | Yes | Yes (peels the tail) | On a server prompt-too-long error, and on an oversized-media rejection (image-strip retry) |
| **Snip** | Interior messages removed | No | Yes (protected tail) | Every turn, pre-request, when enabled |

**Micro-compaction** targets only the results of a fixed set of bulky tools (file read/write/edit, shell, grep/glob, web fetch/search), never reasoning text — **notebook-edit is not in this client-side set** (it appears only in the server-native clear set below). Three strategies: (a) *idle/cold-cache clearing* (**default-off, remote-config-driven**) — if the gap since the last assistant message exceeds a threshold (60 min when enabled, by which the server prompt cache is surely expired), replace all but the most-recent N (5 when enabled) bulky results in place with a marker; (b) *cache-safe clearing* — delete old results via a server-side cache-edit mechanism without invalidating the cached prefix (count-based keep threshold); it is **two-phase** — it returns the messages unchanged and defers the boundary bookkeeping until after the API response, so it can record the real server-reported deleted-token counts; (c) no-op fallback. Every clearing path (like every full compaction) emits a prompt-cache-break-detection notification. Main-thread only (a fork must not clobber shared deletion state). Token estimation here counts text + tool name/input + reasoning text; images/documents at 2,000 each; padded by 4/3 for safety.

A **server-native context-management** alternative can instead carry a directive asking the server to clear old reasoning (keep only the last 1 reasoning turn when >1h idle) or clear old tool results (trigger at 180,000 input tokens, keep 40,000).

**Snip** removes interior messages while protecting a tail and reports the tokens it freed to the auto-compaction trigger (whose estimator reads the protected tail and otherwise could not see the saving).

### 5.3 Full compaction detail

Discards everything before the compaction boundary from the *request* while **always writing the full transcript to disk untouched** and pointing the model to it. The summarization call is a tool-less fork (tool calls forbidden — a wasted tool turn yields no summary); images/documents are replaced with short markers so the summary request itself cannot overflow. The summary follows a fixed nine-section structure (primary request & intent; key technical concepts; files & code with full snippets; errors, fixes & user corrections; problem solving; **all** non-tool user messages; pending tasks; current work; optional next step with verbatim quotes), drafted in a scratchpad that is stripped before the summary enters context. This nine-section structure is the **full** (base) variant; two further variants exist — a **partial** variant, and a **partial-up-to** variant that renames section 8 to "Work Completed" and section 9 to "Context for Continuing Work" (used when summarizing up to a chosen point rather than the whole history). If the summary request itself overflows, drop the oldest whole round-trips (sized to the reported gap, else 20% of rounds; always keep ≥1; prepend a synthetic user marker if dropping leaves an assistant-first sequence) and retry, up to 3 attempts. A second, distinct retry also exists — a streaming-summary retry with its own cap and flag — separate from this prompt-too-long head-drop retry.

The rebuilt conversation is: a **boundary marker** (records pre-compaction token count, last original message id, and the previously-discovered deferred-tool set so their schemas keep being sent) → one **summary message** → kept tail (none for full summarization) → **restored attachments** → session-start hook outputs. Attachment budgets: recently-read files up to 5, ≤5,000 tokens each, ≤50,000 total (skip files already visible in a kept tail); invoked skills ≤5,000 each, ≤25,000 total (truncate rather than drop). On compaction the read-file and instruction-path caches are cleared, summarizer tracking reset, cache-break detection warned to expect a legitimate drop; memoized caches cleared only for main-thread compactions. **Circuit breaker:** after 3 consecutive auto-compaction failures, skip further attempts.

An **externalized-memory compaction** is tried first: it reuses a continuously-maintained structured session-memory document as the summary (that document is produced and kept current by a dedicated session-memory maintenance pipeline running alongside normal turns — it is not generated at compaction time; compaction only reuses it). The reuse keeps the tail after the last-summarized message and expands backward until both ≥10,000 tokens and ≥5 text-bearing messages are kept (hard cap 40,000), never splitting a tool-call/result pair or orphaning reasoning blocks, and flooring the backward expansion at the last compaction boundary (so it never reaches across into an already-summarized disk-chain segment). If no such document exists or the result still exceeds the threshold, fall back to full summarization.

### 5.4 Context collapse (gated, read-time projection)

A projection over full history, not a mutation: committed collapses (archived ranges replaced by compact summaries) live in a separate store whose commit log is replayed every turn, so collapses persist without ever entering the message array. Begins committing around 90% of the window and blocks/spawns work around 95%; while active it suppresses auto-compaction so the two do not race. Helper collapsers fold background-shell notifications, hook output, read/search results, and teammate-shutdown notices into summaries, with a tool-output classifier deciding eligibility. (The specific 90%/95% thresholds and the helper classifier are feature-gated out of the inspected build — the integration-level behavior is corroborated, the exact numbers are not; see the §19 collapse/reactive/snip caveat.)

### 5.5 Request virtualization ("flat-request" mode, gated, off by default)

Makes request size roughly flat regardless of session length by rebuilding each request as **a verbatim recent tail unioned with dynamically recalled older memory** (validated offline at ~45× cheaper request size with ~0.92 task-apply quality at 400 turns). Recalled memory draws from two tiers:

- **Tier A — transcript store:** every turn, new messages are chunked (one per message, id = message id, min length ~16 chars), embedded, and appended to an on-disk vector store (one line-delimited file keyed per project directory — not per session). Retrieval is **hybrid** — brute-force cosine unioned with sparse lexical (BM25) scoring, fused by Reciprocal Rank Fusion (constant 60). Corrupt lines are skipped, never fatal. No native dependency, no external service.
- **Tier B — decisions tier:** a small, first-class set of salient decisions/conventions promoted into the associative memory store under a per-project, cross-session namespace (stored as durable facts, confidence 0.9, distinctly tagged, optionally carrying corroborating evidence). A decision is promotable exactly when it would pass the durable fact-capture gate of §13.8 (a verified, normalized, grounding-checked statement committed at confidence 0.9). Because Tier B lives in the consensus substrate, it requires that substrate to be present; the transcript tier — and thus plain virtualization — works without it. This is the quality fix: promoting decisions to their own tier raised needle-recall 75%→100% and apply-quality 0.75→0.92 at the same flat cost, because a key decision stops being one undifferentiated turn in a huge haystack.

**Engagement:** only when enabled *and* estimated history exceeds a budget (default 15,000 tokens); below that the request is byte-identical to baseline. The last 16 messages are kept verbatim. The recall cue is the most-recent user message. Recall merges tier B first, then tier A, de-duplicated by id and capped (default 8 total: decisions-tier fetch 4, transcript-tier fetch 6). **The virtualizer uses plain hybrid recall — no judge, no over-fetch**; the recall-precision filter is *not* part of this path (it belongs to mid-turn knowledge recall, §13.5 — the two are gated together, which is why they are easy to conflate, but the virtualizer itself does plain recall and the precision judge never touches it). Each recalled item appears as one entry in a single "relevant memories" attachment placed *before* the tail, carrying the text, a source-tier label, and a "recalled" header; the raw older turns are absent.

**Hard invariants (all fail-open):** byte-identical when off; any failure returns the input unchanged; **older history is never dropped unless recall returned something to replace it with** (an empty recall degrades to full history, never to a crippled request).

### 5.6 Working-memory snapshotting (gated, opt-in)

Externalizes the warm working set — the task plan (a goal, an ordered step list with pending/in-progress/done markers, optional notes) — so a long-horizon task survives a context reset. Persisted at turn end to a per-task namespace as a non-decaying memory, each save superseding the prior plan; restored at turn start **only** when the turn begins with no live task items (fresh session or just-compacted). Injected by the request builder from an in-memory per-session slot, decoupling the write side (the orchestrator, which holds the memory client) from the read side (the request builder, which does not). Task identity is a stable hash of the working directory. Fail-soft: any error just keeps the caller's context.

### 5.7 Degradation ladder

Under pressure: micro-compaction → snip/collapse/virtualization → externalized-memory compaction → full summarization → (on a real backend rejection) reactive tail-peeling → prompt-too-long head-dropping retry (≤3) → circuit-breaker stop after 3 consecutive failures. Across every keep/slice operation, API well-formedness is preserved (tool-call/result pairs and streamed reasoning groups never split; a kept segment never begins with an assistant turn).

---

## 6. Tool system and dispatch contract

### 6.1 Two execution engines, one per-tool pipeline

A runtime gate selects a **streaming executor** (tools begin executing as each tool-use block streams in, results buffered and emitted in receive order) or a **non-streaming orchestrator** (runs after the full model message, partitioning the tool list into batches). Both call the identical single-tool pipeline.

### 6.2 Concurrency safety

Each tool declares whether a given input is concurrency-safe; default **false** (fail-closed). Read-only operations are safe; anything that writes/mutates is not. Non-streaming folds consecutive safe tools into one parallel batch and makes each unsafe tool its own serial batch, preserving batch order. Streaming starts a tool only if nothing else is executing, or it is safe and every currently-executing tool is also safe. A schema-parse failure or a thrown safety check is treated as unsafe. Context mutations a tool returns must be applied only for unsafe tools — this is enforced in the streaming executor; the non-streaming safe-batch path still collects and applies them (latent only because safe tools do not currently emit any). Treat it as an invariant to enforce on both paths. Max parallel executions default to 10 **in the non-streaming orchestrator only**; the streaming executor applies no numeric cap (it admits every concurrency-safe tool while all currently-executing tools are safe).

### 6.3 Single-tool pipeline (strict order)

1. **Lookup** by name in the active set; fall back to the full set only for a deprecated alias. Not found → an error tool-result ("No such tool available").
2. **Abort check** → cancel result if already aborted.
3. **Schema validation** → on failure, a validation-error result. For a *deferred* tool whose schema was not actually sent this request, the error is augmented with a hint to load the tool first (§7). Note that this augmented hint exists only for the native-deferral path; the client-side discovery path uses a different deferral predicate and has no equivalent hint.
4. **Tool-specific value validation** → an error result with the tool's message/code on failure.
5. **Speculative pre-checks** (e.g., a shell allow-classifier started early to run in parallel with hooks/dialog).
6. **Observable-input backfill** on a clone for hooks/permission visibility; the original bytes are preserved for the real call.
7. **Pre-tool hooks** — may emit messages/progress, supply a permission decision, rewrite the input, request stop-continuation, or hard-stop.
8. **Permission decision** — allow / deny / ask (from a hook or the permission callback). Any non-allow ends with an error result carrying the denial reason. Every non-ask decision emits a classified decision-telemetry event (config / hook / user-permanent / user-temporary / user-reject).
9. **Execute** with the resolved input, abort signal, and a progress callback that streams progress immediately.
10. **Result shaping** — map to a tool-result block, run it through the result-size budget (persist to disk + return a preview if over the tool's max), capture any structured output, run post-tool hooks.
11. Thrown errors become an error result.

**Invariant: every tool-use block gets exactly one matching tool-result block** (success / error / cancel / synthetic) — otherwise the next request is malformed.

### 6.4 Sibling-error cascade and abort semantics

In the streaming executor, each tool's abort controller descends from a **sibling** controller under the turn controller. Only an error from the **primary shell tool** trips the sibling controller (a secondary shell variant's error does not cascade; shell commands often have implicit dependency chains), cancelling in-flight siblings with a synthetic "parallel tool call errored" result; read/fetch failures are independent and do not cascade. Tripping the sibling controller does not end the turn, but a permission-rejection abort bubbles to the turn controller so the loop ends. Each tool declares an interrupt behavior — **cancel** (stop/discard on a new user message) or **block** (keep running; the new message waits), default block. On a user-interrupt abort, only cancel-tools get synthetic rejections; on any other abort, all unfinished tools get synthetic results. A streaming executor aborted mid-flight must still synthesize the missing tool-result blocks to preserve the one-result invariant.

### 6.5 Tool catalog (behavioral families)

Shell / PowerShell execution; file read/write/edit; notebook edit; glob / grep / list; image inspection; web fetch / web search; a sandboxed code REPL; video watching; a to-do writer; plan-mode enter/exit; worktree enter/exit; a brief/structured-output tool; a config tool; subagent and task tools (§11); cross-session peers and messaging tools (§14); a schedule/cron tool and a remote-trigger tool (§14.11); a skill invoker; a tool-search/load tool (§7); integration-server resource list/read/auth tools; a synthetic-output tool; and a sleep tool. A **tool-use summary** (optional, small model, non-blocking) produces a one-line summary of a completed batch, awaited lazily on the next iteration so it overlaps the model stream. A **default-on prose-as-command guard** is wired into the shell and monitor tools on the live path: when a local model emits prose where a tool invocation was expected (a tool-mangling failure mode), the guard refuses to run it rather than executing the prose as a command.

---

## 7. Progressive tool disclosure

Large integration tool sets (dozens to >100 heavy schemas) blow out the prompt and its cache. Disclosure keeps the visible set small: a stable core is always loaded; the schema-heavy bulk is **deferred** (name + short description only) until requested. Two interchangeable implementations: (A) rely on the platform's native deferred-loading capability; (B) do the split entirely client-side (works against any compatible gateway). B is the relevant one for a self-hosted rebuild.

**Never deferred:** an explicit always-load opt-out; the search/load tool itself; a fixed eager core (shell, read, edit, multi-edit, write, glob, grep, list, notebook-edit, subagent/task, to-do, exit-plan, load tool); the memory layer's own tools; and a per-workflow eager allowlist. **Deferred by default:** every integration tool (B conservatively defers only non-core integration tools — over-deferring was measured to cause regressions; policy is "defer narrow, widen by measurement"). Deferral is set by an external tool registry, not self-declared by the tool.

**On-demand load tool (B):** input is a query + max_results (default 5, hard max 25). Two-stage selection:

1. **Shortlist 12** by meaning: primary signal is **semantic embedding cosine** of the query against each deferred tool's "name: description" text (tool vectors cached by name; only the query and misses embedded per call; embedding timeout 5,000 ms, fail-soft to null); a **learned ranking** from the memory service (tools that worked before) is interleaved so neither source crowds the other out; offline fallback is token-overlap scoring (verbatim whole-query substring +100, exact token +3, substring token +1, the ubiquitous integration-prefix token treated as noise). Duplicate installations of one integration are collapsed to one copy per capability (the shortlist pool is over-fetched ×2 so the collapse still leaves a full 12) — keeping the copy on an already-loaded server, else the rank-weighted strongest server across the list (a plugin-wrapped server is treated as the same server).
2. **Gate** the shortlist with one batched judge call (§8), at **low** effort (~0.6 s), in one of two framings: a **turn-start preload** asks "would the agent need this tool for this request?"; a **model-initiated discovery** asks "does this tool provide one of the things the query searched for?" (judging discovery against the whole request mis-loaded tools). A tool loads only at P ≥ 0.5; survivors are sorted by probability and capped at max_results. (Rationale: neither raw similarity nor the memory confidence score separates "relevant" from merely "nearest" — a *judgement*, not a score threshold, makes the final cut.)

**Becoming callable / eviction:** the load tool records matched names into a **per-agent loaded set** (keyed by agent id, not session id — in-process teammates share a session id, so a session-wide set would leak each teammate's tools to the others). Schemas appear in the **next** request, not the current one. Each request splits the pool into *active* (eager + loaded, full schemas) vs *stubs* (name + description truncated to 200 chars + up to 8 argument-name hints), rendered in a block that explicitly says stubs are not callable — call the load tool first. **Idle eviction:** a loaded tool not re-loaded or called within 3 turns (0 = keep for the session) is dropped at the next turn start; calling it extends the window. **The full discovery flag surface:** the memory-tier provider must be active **and** a defer switch on; an eager-prefix allowlist (re-read each call); idle-turns (default 3); an embedding URL/model/timeout (or off); and the recall-judge on/threshold. The default defer policy is narrow — integration tools except the memory server's. The discovered-tool set is reconstructed from message history (tool-reference blocks + a snapshot carried across a compaction boundary) and is what the schema-not-sent hint checks against.

---

## 8. The calibrated judge service (shared oracle)

**All meaning-decisions route through one service.** A typed question becomes a probability read from a single constrained output token (one of two label tokens — a yes-token and a no-token); the service renormalizes the model's probability mass over just those two tokens and can ask both answer orders to cancel first-listed bias. The judge service should ship a self-test proving the single-token constraint actually binds (that self-test is a property of the external pinned build, asserted there rather than in this component).

**Call shape:** a **context** object plus one or more named **checks**, each `{question, yes_if, no_if}`. Checks over one shared context run on a cached prefix — asking several costs barely more than one (the rule: *ask everything about one context in one call*). The highest-value field is `no_if`, naming the **look-alike** — the case that reads like yes but is not (a restated value vs a changed one). Omitting the look-alike once cost a real judge 39/40 wrong.

**Model and effort:** runs on the host's own main model by default, against the same gateway. Accuracy is dialed by **reasoning effort**, not model choice: low ≈0.6 s/~94%, high ≈1.7 s/~97% (the **default gate** effort), max ≈8 s/~97.5% (the **durable / close re-ask** effort). The ~8 s is a single max-effort call's latency; the ~30 s that appears for the Stop-gate second opinion (§10.2) is a re-ask/overturn *budget*, not a per-call latency. The cheap gates run below the default: the tool-discovery shortlist gate forces **low** effort and the recall-worthwhile judge uses a ~5 s budget — the ~20 s tail budget below is the durable-verdict setting, not these. A reasoning model must run in a deliberate mode (think first, constrain only the final verdict token); given a single token with no deliberation it scores far worse (~68% vs ~98%). Request budget is sized above the *tail* latency (~20 s), not the median, because a timeout **fails open to null**, indistinguishable from "no". The unsure band is ~0.15–0.85; a durable-verdict helper re-asks at max effort (~30 s) only when the first answer lands there.

**Fail contract:** a failed judgement returns null. Graph-editing / rank-moving / dispatching callers treat null as "don't act" (fail-closed); filtering callers treat null as "keep everything" (fail-open).

**No drifting fallback:** the judge shares the gateway with the main model, so an unreachable judge usually means an unreachable gateway — a session whose model is down has nothing to fall back to. The one case a fallback would cover (the judge *process* not running) is solved by **auto-provisioning**: on startup, if nothing answers on the judge's loopback port, clone a pinned build, build an isolated environment, and start it detached against the gateway (all slow steps off the critical path); until it is up, judgements return null. A failed call also kicks a throttled (≥60 s) restart. The judge holding the port is killed and re-provisioned whenever its pinned version is out of date **or its backend model no longer matches the session's current model** (a mid-session model swap would otherwise silently break every judgement) — but only once the port-holder is confirmed to be a judge process by inspecting its command line (so an instance started by hand, by a crash, or by another session is included, not only one this harness started). A non-loopback judge URL is treated as a shared deployment and never auto-started. **Managed judge configuration (for a rebuild):** deliberate mode is pinned (not auto), with a thinking budget, default effort high, a default concurrency (~8), a pinned judge version, and a default model equal to the session model; a user-supplied config always wins; the config lives outside the build tree; and the build directory is cleaned before install so stale modules never ship.

---

## 9. Hooks pipeline

### 9.1 Lifecycle events (and when each fires)

**Session:** session-start (sub-kinds startup / resume / compact), setup, session-end, instructions-loaded, config-change, cwd-changed. **Prompt/turn:** user-prompt-submit (before the model sees the prompt), pre-tool-use (before dispatch), post-tool-use / post-tool-use-failure, stop (turn-end gate) / stop-failure, notification. **Subagent:** subagent-start / subagent-stop. **Compaction:** pre-compact / post-compact. **Permissions/elicitation:** permission-request, permission-denied, elicitation / elicitation-result. **Tasks/teammates/worktrees/files:** task-created, task-completed, teammate-idle, worktree-create / -remove, file-changed (for registered watch paths).

Only session-start and setup are always surfaced to observers; others are suppressed from the event stream unless "all events" is enabled (programmatic/remote modes) — suppression affects observation only; hooks still execute and gate. A bounded in-memory queue (cap 100) buffers events emitted before an observer attaches.

### 9.2 Hook kinds and contract

Four executable kinds: **command** (external process via stdin/stdout/exit code), **prompt** (a small-model JSON-verdict call), **agent** (a full subagent returning a structured verdict), **HTTP** (POST the payload, read a JSON body); plus an internal in-process callback kind.

**Input** (JSON) carries at least: session id, transcript path, cwd, permission mode; agent id + type when inside a subagent (presence of an agent id distinguishes a subagent call); the event name and event-specific fields (tool name + input for tool events, the prompt for prompt-submit, a standard already-blocked-this-turn flag the stop event carries). Prompt hooks substitute the whole input JSON into an arguments placeholder.

**Output interpretation** — command hook by exit code: **0** = success (stdout starting with `{` is parsed as control-JSON, else injected as context); **2** = blocking (stderr fed back to the model; the action is prevented); any other non-zero = non-blocking error (shown, ignored). **Control fields in that object:** a continue flag (false → stop continuation, with an optional reason message); a suppress-output flag; a decision field (approve | block); a system-message warning string; and an event-discriminated hook-specific-output object that must match the firing event — per event it carries a permission decision (allow/deny/ask) + reason + rewritten tool input, injected additional context, rewritten tool output, a full permission decision object, a retry flag, an elicitation action, or watch paths. An **async** flag marks a hook to run in the background; on completion a blocking exit enqueues its message as a notification. Async hooks survive a new user prompt but not a hard cancel.

**Matching/config:** declared under the event name as groups `{matcher?, hooks:[{type, command|prompt|url, timeout?}]}`. No matcher / empty / `*` matches all; a word-and-pipe matcher is an exact or pipe-separated set; any other string is a regex (an invalid regex matches nothing). The match key is the tool name for tool events, the sub-kind for session-start. Config layers across global, project, plugin, skill, and session-registered sources. **Trust gate:** in interactive mode, all hooks are skipped until workspace trust is accepted (hooks run arbitrary commands); in programmatic (non-interactive) mode trust is implicit.

### 9.3 Prompt-hook robustness

A prompt hook asks the small model for a strict `{"ok": true|false, reason?}` verdict with thinking disabled. Because local models wrap verdicts in prose, parsing **never throws** and begins with tolerant JSON extraction (whole reply → fenced block → any balanced object with an `ok` field, scanned last-first because reasoning models answer last). When no structured verdict is found, two **flag-selected alternatives** (not a cascade) decide: with the gate-judge flag **on**, a secondary prose-judging call reads the prose and **blocks only on a confident "not met"** (P ≥ 0.85; null/doubt → pass); with it **off**, a keyword heuristic that defaults to pass is used instead. The cardinal rule holds either way: **never block on doubt.** Default hook timeout ~30 s; a prompt hook may point at a different model/endpoint for cross-model verification.

---

## 10. The verification gates (behavioral enforcement of §2)

### 10.1 Edit-review gate (pre-tool-use)

On file-modifying tools, in interactive mode and when the permission mode is not an auto-accept/bypass mode, the gate returns an "ask" decision so the user reviews the change before it applies. Auto-accept/bypass modes pass through. This gate is a **settings-level command hook** — a shell one-liner matched on file-modifying tools and gated on an interactive-session marker — installed and removed by the launcher, not harness logic.

### 10.2 Turn-end verification gate (stop)

A judgement decides whether the latest turn is safe to conclude, on up to three axes:

- **(A) Verification** — if the turn modified code/files or claimed a fix/feature complete, was it actually checked against ground truth, or the gap honestly stated?
- **(B) Belief revision** — did this turn's evidence contradict a stated/relied-on hypothesis without the agent acknowledging and revising it?
- **(C) Stated-but-not-done** (memory tier) — does the final message announce an imminent action the agent was about to take *itself* while the turn ends with no corresponding tool call (judged by intent, in any language — not by keywords)? Does not flag: a finished turn summarizing; a question; an explicit hand-off telling the *user* to run something; a plan offered for approval.

Return "ok" for trivial/conversational/planning turns, or when (A) is satisfied and (B)/(C) are fine; otherwise block with a reason naming the failed check and what to do. **Be conservative — block only on a clear failure.**

**Stop-loop safety invariant:** when the input shows the turn was already blocked once, a (C) failure must **not** re-block (a repeated stated-but-not-done means the tool call is being dropped or cannot be made now; re-blocking only wedges the turn in an infinite loop — the single worst outcome). Only a still-present (A) or (B) failure may re-block. Before enforcing any block, an independent high-effort judgement confirms the stated reason is actually true of the conversation tail; the block is overturned only when that judge is confident the reason is false (P ≤ 0.15); an absent judge leaves the block standing. The block-confirm runs at max effort (~30 s). An always-registered agent-hook variant may declare a "skip unless these tools were used" pre-gate so it costs nothing on no-work turns, erring toward running (high recall).

A separate flag governs the second-opinion confirmation and the prose-verdict reader together (default on); turned off, the gate falls back to a legacy single regex-parsed vote with no confirmation pass. (The capability tier also ships a turn-end lifecycle **shell** hook that is a deliberate no-op — the real turn-end gate is the prompt hook above.)

### 10.3 The externalized verification engine

An **advisory, fail-closed** property checker for computational results, orthogonal to the calibrated judge (§8) and the Stop gate (§10.2). The model only *proposes* a check; a **deterministic sandboxed run — never the model — rules** on it.

**Default-off gate.** A master flag, unset by default. When unset the engine never runs and the loop is byte-identical to vanilla. All tunables below are read from configuration with the listed defaults.

#### The ruling (what "verified" means)

A proposed checker is a function returning true **iff** a given output is correct for a given input. The sandbox rules it **verifiable** only when all three hold:

- **ACCEPT** — the checker returns true on the known-correct / real output.
- **REJECT** — the checker returns false on **every** perturbation (mutant) of that output. If there are no mutants, this fails (nothing was discriminated).
- **CHEAP** — the checker did **not** just redo the expensive search. Measured two ways:
  - *With an expensive oracle present:* the ratio of the checker's oracle-calls to the solver's oracle-calls must **decrease across growing input sizes** and fall below a threshold — a succinct certificate, not a recompute (flat ratio ⇒ recompute ⇒ not cheap).
  - *Without an oracle:* a wall-time backstop — the checker's CPU time must be within ~4× the solver's.

No model vote enters the ruling; the residual error is **coverage** (ground-truth reach and mutant coverage), not a floored model judgement.

#### Two entry points

**(a) Exerciser (offline).** For each validated task (carrying *trusted* generator/solver/mutator scaffolding, optionally an oracle), the flow is:
1. If a cached checker exists for the task signature, re-run it through the full ACCEPT∧REJECT∧CHEAP ruling (re-validated, never trusted blind); on pass, return a re-validated cache hit.
2. Otherwise prompt the model up to *N* times (default 3) for a checker, extract the function, and run each through the ruling; on the first that passes, **cache it** under the task signature and return a freshly-derived+cached result.
3. If none pass, return not-verifiable with the worst diagnostic.

**(b) Live hook (per tool result).** After a tool returns (skipped for external/connector tools), within a whole-branch wall budget (default **8000 ms**):
1. **Frame** — one model side-query inspects the result and either declines or emits: a verifiable flag, a short property name, the structured `(input, output)`, and a self-contained checker. Decline / malformed / throw ⇒ null ⇒ no-op.
2. **Perturb** — generate structural mutants of the output **on the trusted harness side** (reverse, drop-last, bump-first, duplicate, ±1, string reversals, de-duplicated) — *never* a model-authored solver, so the discrimination ground truth stays sound. No mutants ⇒ no-op.
3. **Build cases** — the real output with expect=true, each mutant with expect=false — and run the checker in the sandbox in "cases" mode.
4. **Rule & annotate** — require the checker to be discriminating (rejects all mutants); if not ⇒ no-op. Then:
   - accepts real output ⇒ emit a visible **✓** advisory ("property holds; rejects all N perturbations; high confidence correct");
   - rejects real output ⇒ emit a visible **⚠** advisory ("output fails a discriminating property check — likely wrong, recompute before relying on it").
5. The advisory is attached to the turn as additional context. Any error on any branch ⇒ null ⇒ no-op.

#### The sandbox

A single hardened isolation recipe runs the **fixed, trusted harness** (which in turn executes the proposed untrusted checker under a restricted builtin allowlist). Constraints:

| Constraint | Setting |
|---|---|
| Namespace isolation | Unshare everything; die-with-parent; new session |
| Network | **Off** |
| Filesystem | **Read-only** binds of system directories; private/ephemeral temp, process, and device views; a single writable scratch work dir |
| Wall-time | Outer hard-kill timeout, default **10 s** |
| CPU-time | Resource limit, default **8 s** |
| Process count | Resource limit, default **256** (anti-forkbomb) |
| Address space (memory) | Resource limit, default **1 GiB** |
| Interpreter | Isolated mode; byte-compilation disabled; minimal environment |
| Untrusted code builtins | Restricted allowlist only (no I/O, no reflection) |
| Pre-run token deny-list | Checker rejected before execution if empty or containing dangerous tokens (imports, I/O, process/network, reflection/introspection) — cheapness filter plus defense-in-depth; the sandbox is the hard boundary |
| Capability probe | Memoized check that the OS and all required sandbox binaries are present |

**Fail-closed everywhere:** if the platform or any required sandbox binary is missing the run returns **cannot-sandbox** and the result is treated as unverifiable — untrusted code is **never** run unsandboxed. A kill (CPU/wall), unparseable output, denylist hit, or harness error are all inconclusive ⇒ not verified. A checker that **throws on the real output** is inconclusive ⇒ fails closed. The sandbox prints exactly one structured verdict line, which the caller parses.

#### The learned-checker catalog

- An **exact-key** local store keyed by a stable task signature. **No fuzzy matching** — the ruling must be deterministic.
- It grows **only from checkers that actually passed** the full ruling.
- Every cache hit is **re-validated** (re-run through ACCEPT∧REJECT∧CHEAP) before reuse, so a stale or tampered entry cannot smuggle in a false "verified".
- Store I/O is best-effort **fail-open** (a write failure must never break a turn) — this is orthogonal to the ruling, which stays fail-closed.
- An external consensus/provenance memory may *mirror* entries as an audit layer, but is **never** the ruling oracle.

#### Advisory discipline

The engine **only ever adds a visible annotation**. It never silently trusts, discards, or rewrites a result. Any uncertainty, any missing sandbox, any non-discriminating checker ⇒ **no-op**.

---

## 11. Subagents, tasks, and auto-dispatch

### 11.1 Common task framework

One in-memory registry holds all worker/background kinds. **Status:** a five-value base enum — pending → running → one of completed / failed / killed. (These are the base states; "needs-input" and "plan-ready" are remote-scanner display states outside the enum, and "stopped" is only a terminal tag used by the programmatic interface, not a base state.) **Eviction invariant:** a task leaves state only when it is **both terminal and notified** — a kind with no notification path must set "notified" inline or it leaks forever. **Output capture:** most kinds stream to a per-task on-disk output file whose path is given to the parent at launch and again on completion (preferred inspection route; file cap ~5 GB, default single read ~8 MB). **Notification shape:** completion wakes the parent via a queued notification embedding the task id, a status tag, a one-line summary, and the output-file path; a notification *without* a status tag is a mid-run progress ping, not a terminal close. **Backgrounded means detached:** cancelling the parent's turn never kills a background child; it ends only by explicit stop or completion. Terminal tasks stay panel-visible for 30 s unless their transcript is open; the 5 most recent tool activities are kept per worker for the live display. The **main session is itself a registry member** — not a distinct task type but the local-agent type carrying a main-session agent-type marker and an "s" id-prefix — load-bearing for addressing (a name is treated as a subagent only after confirming it is not the main session) and for eviction (it sets its own notified flag).

### 11.2 Task kinds

- **In-process anonymous worker** — runs in the parent's process, no team identity, foreground (promotable to background) or pre-backgrounded. If messages arrived after its final tool call and were never drained, the result explicitly names the unread messages rather than dropping them.
- **In-process named teammate** — team-addressable identity, a plan-mode approval flow, independent permission mode, two abort handles (kill vs. abort-current-turn), can sit idle waiting for work (idle-callback hooks let a leader wait without polling), accepts injected messages while running/idle. Shutdown is a cooperative flag; kill is forced. The UI conversation mirror is capped at 50 messages (a memory guard — one burst of ~292 workers reached tens of GB; the authoritative history lives elsewhere).
- **Remote cloud-machine session** — runs on another machine; the parent only polls over an API. Preconditions each checked with a specific message; identity persisted to a sidecar so a resumed parent reconnects to still-running sessions (status re-fetched live, never trusted from disk). A detached poller runs ~every 1 s, appending new events to the output file. **Idle is untrustworthy** — believed only after 5 consecutive idle polls with no log growth. A review subtype has a hard 30-min timeout clocked from poll-start. Completion keeps the session alive (its URL is a durable record) until a TTL reaps it; kill archives it to free resources.
- **Local shell / monitor process** — stdout/stderr flow straight to the output file (progress observed by polling file growth). A stall watchdog checks growth every 5 s and after 45 s of no growth tails the last 1 KB and fires one "looks blocked on input" ping only if that tail matches interactive-prompt patterns. An opt-in stall reaper (default off) force-kills a shell whose output has not grown past a threshold. A monitor tails every 5 s, ≤16 KB/tick, one notification per tick. When a spawning worker exits, all its background processes are bulk-killed and their queued notifications purged.
- **Memory-consolidation fork ("dreaming")** — UI wrapper around an invisible consolidation fork; marked notified immediately (UI-only); kill rewinds the consolidation lock so the next session retries.
- **Tool-server activity monitor** — a UI mirror of in-flight external-tool-server work; no process, no output file; sets notified inline on every terminal transition; completion is idempotent (a human kill first makes a later completion a no-op, preserving the cause of death).
- **Background message-delivery bridge** — a routing shim (not a task) delivering a cross-session message into a specific backgrounded worker's inbox; on not-delivered it falls back to the session-wide queue so nothing is lost; a failed mailbox write explicitly falls back rather than reporting false success.
- **Local workflow** — a seventh kind: a scripted local workflow run as a task (same registry/lifecycle as the others).

### 11.3 The delegation tool (spawns a worker)

Inputs: a short label; the task prompt; an optional agent-type selector (omitted → inherits the parent's definition when a "fork" mode is active, else a general-purpose definition); a model override (precedence override → definition → inherit parent; **refuses an undeclared model id and falls back to the parent's model** — never invents a name); a run-in-background flag; optional team/name/mode (re-routes to spawn a named teammate); an isolation selector (an isolated version-control worktree, or a remote machine which always runs in background); an optional working-directory override (mutually exclusive with worktree).

The agent definition supplies tool allow/deny lists, model, effort, permission mode, max-turns, an always-background flag, isolation default, a memory scope, and required-tool-server patterns. Required tool servers must be connected and authenticated before spawning (poll up to 30 s every 0.5 s, then refuse). The child's tool pool is computed under **its own** permission mode with a peer-privilege floor (delegation cannot bypass a gate the parent itself would face). Read-only search agents are stripped of heavy context to save tokens.

**Synchronous** runs stream the child inline and return the final answer plus usage; **background** runs return immediately with the child id + output-file path. A sync run auto-promotes to background after 120 s (a "running in background" hint after 2 s); on promotion the foreground iterator closes cleanly (1 s cleanup) and the run continues detached. The budget is not the only trigger (#797): an **operator** prompt that arrives while the run is still in the foreground preempts it at once and takes the same adoption arm — the run is continued where it stands, never restarted, and its report still arrives exactly once. A prompt the turn had already folded before the spawn does not count, nor does a team-inbox or schedule prompt: only the operator's own words may cut a wait short, because only they are the human waiting on the turn. A queued **slash command** does not count either — the fold skips it (§"a known command is its own turn") and it waits unmarked for that turn, so counting it would detach every later spawn on a command no child will ever be handed. Background workers are inspectable (incremental transcript) and resumable. Caps: result payload 100,000 chars; fork-child turn cap 200; the child's background shells die when it ends.

### 11.4 The deep-exploration tool (read-only programmatic search)

A fixed **plan → execute → synthesize** pipeline run directly against the model, not a conversational child. Ask the model for an 8–20-step JSON plan (glob/grep/read/shell/list; keyword-fallback plan on failure); execute read-only and programmatically (the model never issues the individual calls), capped at 15 steps in round one, each output truncated ~3,000 chars; adaptive follow-up (if <3 files read but useful hits exist, request 5–10 more steps, run up to 10); synthesize a cited answer. Caps: per model call 4,096 tokens / 120 s; shell step 30 s, grep 15 s, glob/find 10 s; default read 200 lines; grep 50 matches; find depth 5, ≤100 files; result payload 200,000 chars. A companion read-only explore *agent* (run via the delegation tool with edit/write/spawn removed) exposes a thoroughness level and instructs a 10–30-call minimum (floor 3).

### 11.5 Auto-dispatch (should the parent hand this off at all?)

Keeps the parent free for conversation by handing real work to teammates so the user's prompt returns in seconds. Default on. It **arms a one-shot directive injected into the turn's system prompt** rather than spawning programmatically — because a worker inherits none of the conversation, only the model (which read it) can write a self-contained brief. Fail-open at every step.

Two modes: **always** (default — hand every request to ≥1 teammate; only slash commands, pure acknowledgements, and machine-delivered reports stay local) and **judged** (a yes/no judge first decides whether the request is real work at P ≥ 0.7; question-phrasing does not exempt it).

**Turn-start sequence** (set-or-clear every turn so a directive never leaks forward): skip entirely (no judge) when disabled, inside a teammate/worker loop, in a headless run (the process would exit and kill workers), or in plan mode; a cheap pre-filter rejects slash commands, a short confirmation/steering set, messages under 25 chars, and requests that already ask for a team (words like team / swarm / parallel / delegate / fan-out — no directive needed); a user "do it here" phrase buys one judge call (a null verdict keeps dispatch armed — a judge outage must not silently disable the feature); a worker cap (default 3, settable 1–10) switches "always" mode to "reuse an idle teammate" at the cap; then arm the directive.

**The directive** instructs the model to hand off to 1..N teammates (one per separable piece) or message an idle one; **not** investigate first; write each brief self-contained; tell each teammate to verify its own work and state how; put one board entry per teammate and paste its id into the brief (so a teammate that re-creates it does not open a duplicate); then tell the user in one line who is doing what and **end the turn** — never start/verify/wait. A standing report-rule keeps the parent a relay (summarize a teammate's report, do not re-verify, read the board, end the turn) — this report-relay rule is always-on and independent of the dispatch directive.

**Enforcement gate (default off, gated).** Because the directive alone was measured not to hold on some models, an optional gate makes hand-off a constraint: while armed-and-not-handed-off it **refuses** the tools that constitute "doing it here" (including reads/searches — investigation *is* the work), leaving hand-off, board, memory, and to-do tools free. A hand-off tool use stands it down permanently. It is a counter not a wall: after 3 refusals it **fails open**, lets the work happen locally, and says so in plain user-facing language. Kept off by default because its only measured firing was a false positive.

**Dedup / loop prevention.** The single most dangerous input is a worker's **report**, delivered as a fresh user turn by the inbox poller — it reads like a meaty work request, and dispatching it would spawn a worker whose report dispatches another. Any machine-delivered turn (teammate message, task-notification, cross-session message) is recognized and never judged or dispatched. A **task signature** (volatile specifics — URLs, IPs, UUIDs, long hex, absolute paths, bare numbers, Unicode-digit-aware — masked to placeholders before embedding) collapses similar requests so they retrieve the same recipe.

---

## 12. Safety guards (bounding and redirecting workers)

### 12.1 Runaway guard

Motivation: a worker once held a turn ~5 hours (~1,480 calls, the same search ~140 times) because every repetition is a legal turn, so turn caps do not help. **Count cheaply first, judge once before acting.** Per-worker bookkeeping on every tool call: total count; a sliding window of the last 25 calls (tool, a hash of tool+input, error flag); the current identical-repeat run-length.

- **Hard caps, consulted first, no judgement** ("the judge was down" must never mean "run forever"): ≥600 total calls → stop; ≥45 minutes wall-clock → stop.
- **Suspicion triggers** (only then is a judge asked, at most 3 times per worker): a failing repeat (same call ≥8 times in a row with ≥4 of those in-window erroring); or an error flood (window full and ≥15 of 25 errored).
- **The judge** gets a compact digest — total calls, per-tool counts with failures, distinct in-window calls, the repeat run-length, **how many failing calls differ from each other and how many recent calls succeeded**, and the worker's last stated intent — and answers one question: **stuck, or narrowing in?** Stuck = same call / same failing kind with unchanging results, or almost nothing succeeding however varied; not stuck = normal polling/retry/file-walking, or failures that vary each time while other calls succeed and it says it is close. **Stop at P ≥ 0.7.** Judge unavailable → continue (hard caps remain).

**The one tool-free write-up turn** (on any stop, by this guard or the remote leash): give the worker exactly one final turn with no tools — "you are being stopped because X; write up what you actually established (concrete findings with paths/lines/values), then what is unknown; do not plan further or claim anything unseen." Exists because a working explorer's last message is usually a progress line ("now let me inspect…"), so carrying the last message lost 25–45 min of real reads. The write-up (or, on failure, the last substantive text) is wrapped with a bracketed **appended** stop note ("treat as PARTIAL findings") — appended not replacing, because the parent builds its result from the last assistant message — and is recorded into the worker's own transcript. Fail-open throughout.

### 12.2 Remote nudge (the files are on another machine)

Addresses the *cause* the runaway guard only bounds: a worker searching this machine for a codebase that lives on another (observed: 140, then 89, then 125 local searches for a remote codebase the task named). **Not** tool removal (many remote tasks legitimately read a local config/key). Default on. Count first, judge once.

**Trigger:** consecutive **empty** local file-tool calls (file-search/read/list; the shell tool is excluded — a remote shell command runs through it and an empty shell result says nothing about which machine was searched). Any non-empty result resets the streak. Nudge at 3 consecutive empties. "Empty" is decided by recognizing the *success* shape (output names a path, a filename, a file:line, or a positive count), with failure wording checked first; **anything unrecognized is treated as empty on purpose** (a false "empty" costs one judge call, a false "found" costs the long loop).

**The judge** (at most once per worker, cached) gets the task text, the empty-call count, which tools, **what was searched for** (patterns/paths), and a host name lifted from the task if present, and answers a **fact** — *are the files on a different machine?* — with **no premise that the task mentioned a remote protocol** (an earlier version gated the judge behind a remote-keyword regex; a judge downstream of a gate cannot rescue what the gate drops). **Remote at P ≥ 0.6.** Judge unavailable → a conservative fallback: nudge only if a concrete host name was lifted (remote-sounding prose alone is not enough).

**Delivery:** one system-reminder line queued to the worker's own inbox, delivered at its next tool boundary — **no tool withheld, the decision stays with the model**; names the evidence, does not order, does not prescribe a specific access route. **Cap: 2 nudges per worker** (a second needs a fresh streak of 3).

**Escalation — judged verdicts only (the stronger intervention takes the stronger evidence):** after a judged-remote verdict, a local file call made while the streak stands gets a **tool error** instead of another empty result (arrives in a channel the model cannot skim past, at the moment of the mistake, costing no model call), capped at 8 refusals; then **the leash** (a judged-remote verdict + ≥8 refusals + a standing streak of ≥3 — the "both nudges sent" precondition is not actually enforced) ends the worker through the same path as the runaway guard (so it still gets the write-up turn). Justified because, as measured, every arm did the real remote work in its first ~3 minutes and the remaining ~40 produced nothing — ending returns the same answer ~40 min earlier. *(Measured efficacy is openly weak in the source's own notes: one model received two judged nudges and did not change behavior, which is why the tool-error and leash were added; whether they change behavior is model-dependent and unresolved.)*

### 12.3 Fanout detection (split one request across parallel workers)

A prompt-submit hook detecting **N genuinely-independent items** and injecting a directive the model reliably obeys — because making parallel workers *available* does not make the model *use* them (handed 5 independent files with no hint, it did all 5 sequentially). On by default when a team is available (concurrency cap default 5; 0 = off); **silent when auto-dispatch is on** (auto-dispatch already hands every request to a team, so the detector would add nothing and only cost a classifier call). Minimum to fan out: 2 items.

**Two engines behind one interface:** a **rule** engine (deterministic, zero cost, ~0.5 recall — nails file-lists and distributive lists, blind to prose-parallel) and a **classifier** engine (capability-aware, told that spawning a worker is expensive and worth it only when pieces are truly independent/simultaneous/unordered, replies one line of strict JSON, pointed at a separate fast model so it does not contend with the session backend, 1 retry, any failure → null). The default **mode**, *auto*, is an orchestration over the two (not a third engine): a cheap high-recall pre-gate → the classifier → a conservative rule-engine fallback if the classifier is down (where bare file paths are *not* enough at any count — the classifier is precisely what distinguishes "N independent files" from "the same edit across N files"). Safety bias: tight and silent unless structure is clearly parallel (over-fire is the only failure that hurts; a missed one merely runs normally).

**On fire:** inject either a **team directive** (the default on-fire output: create a team, one board entry per part with dependency blockers, one teammate per track, do not read idle as progress, run a completion gate, synthesize) or an **independent fan-out directive** (issue N parallel delegation calls in a single message, one item each, then merge — explicitly forbidding the one-after-another anti-pattern).

---

## 13. Persistent institutional-memory subsystem (memory tier)

### 13.1 Layering

- **The memory substrate** — an external, model-agnostic, consensus-validated **typed-graph store** of confidence-weighted, *decaying* memories, shared across agents and sessions. It persists typed records, typed edges, and embedding-based recall; it has no vocabulary, reasoning, or model of its own ("a dumb typed-graph store"), kept stable so the orchestration layer can get smarter without changing it.
- **The orchestration layer** — decides *what* to store, *when* to recall, *how* to rank, and *which* judgements to make. All model/endpoint, ontology, and policy concerns live here.

The whole overlay is opt-in and fail-open: off or unreachable, every hook is a no-op and the host behaves like the plain harness. A master gate decides activation; a missing memory bridge skips memory with a visible warning while verification behaviors stay on.

### 13.2 Identity and per-user scoping

Writes are attributed to **principals** — a small, stable set that own (or are granted access to) domains, not ephemeral per-session identities. Three roles: an **operator/root** (a raw signing seed on disk, no passphrase; mints access tokens and approves others); a **per-role principal** (each role — orchestrator, worker-1, … — gets its own persistent signing keypair reused across launches; load-or-provision on first use: load the keyfile, else generate, register, and have the operator approve a standard profile — this replaced a prior state where ~82% of memories landed under one shared key); and a **companion** (co-located teammates: the node mints and owns the key and returns a one-shot bearer token; the teammate holds only the token). A memory is **never lost — attribution degrades, not the write** (a failed attribution falls back to the shared write path). Exception: an **indeterminate** write result (the store neither confirmed nor rejected) returns immediately with **no resubmit and no retry** and does **not** fall back to the shared path — a resubmit would double-write, there being no idempotency key. (A distinct **held** result is the one that gets a bounded retry: 3 attempts, ~150 ms apart.)

Request signing (for direct principal calls): the canonical message is method + path + body; the signed payload is a SHA-256 hash of the canonical message concatenated with a big-endian timestamp and a nonce; it is signed with the principal's private key using **Ed25519** (a public-key signature over that SHA-256 digest; the scheme matches the substrate's own authentication) — and transmitted as an agent-id (the public key), the signature, the timestamp, and the nonce as headers.

A newly provisioned identity is **auto-approved in-process** — the harness signs a policy write with the on-disk operator seed, so there is no interactive human gate. It falls back to a local-only identity (its memory effectively offline) only if the operator seed is unreadable or that policy write fails. Identities are provisioned **per role, not per worker** (one per worker would multiply provisioning on every fan-out). Corroboration is counted by **distinct principal**, and the substrate rejects self-corroboration — so under a single real identity confidence only decays, which is the entire motivation for the client-side fitness ledger (§13.9).

### 13.3 Memory types, domains, write model

**Types** (each with its own default confidence and decay): *fact* (durable, high confidence, written only after ground-truth verification); *observation* (ephemeral, ~0.80, decays, provider-local); *inference* (unverified hypothesis, lower); *task* (actionable, does not decay while open, carries a kanban status + optional assignee). Every memory decays unless corroborated; corroboration applies a roughly logarithmic boost (clamped to 1) and increments a count that recall leans on heavily.

**On the substrate's math (external contract, not spec-defined internals).** The exact decay function and half-life, the confidence model, the corroboration-boost formula, and the recall-ranking math live in the **external substrate node's configuration** and are absent from this component — a rebuild treats the substrate as a pluggable store that must satisfy these *required properties*: (1) each memory carries a confidence in [0,1] that **decays monotonically with age** unless corroborated; (2) a corroboration **raises confidence by a diminishing (≈logarithmic) increment clamped to 1** and bumps a per-memory corroboration count; (3) corroboration counts **distinct principals only** (self-corroboration is rejected); (4) recall **ranks on a blend of confidence and corroboration count**; (5) a challenge/deprecation is **one-way**. The concrete constants (decay rate, boost rate, type defaults, embedding dimensionality) are the node's to set.

**Domains** are dotted namespaces with *first-writer-owns* ownership that cascades up the hierarchy. Two consequences: a fresh namespace is used for internal bookkeeping (tool/skill/agent catalog, recipes, working memory) so the current agent auto-registers as owner (escaping a subtree that an older identity owns and silently rejects writes to); and **facts/knowledge are filed outside the bookkeeping namespace**, because mid-turn recall drops that whole prefix wholesale (filing a fact there would look stored and be permanently unrecallable — asserted at the write seam). Knowledge domains are project-scoped via a stable cwd hash.

**Challenge (deprecation) is one-way** — no reinstate. Recovery of a wrongly-challenged memory is to **re-propose the same content** (it re-commits fresh) and record the bad challenge as its own lesson; re-propose resets confidence/corroboration/age, so every re-propose also records a tagged continuity-loss tripwire (old/new ids, lost corroboration count, age) as a measurable signal of whether the lost standing ever mattered (this tripwire was not located in the client sources this pass — see §19).

**The capability catalog is not knowledge** — the tool/skill/agent catalog is auto-synced into the bookkeeping namespace for internal ranking only, dominates the store by count, and is filtered out of knowledge recall. Catalog sync is idempotent (skip unchanged, deprecate-and-rewrite a changed description) and tracks already-submitted content (the store rejects any previously-seen content hash).

### 13.4 Boot sequence ("inception")

At session start, context loads in order:

1. **Memory-map injection (primary):** a session-start hook reads an unsigned localhost read-only dashboard endpoint (a display-only table of contents needs no signing), fetches ~200 memories (retrying ~10 s because the node may be cold-starting), filters noise, de-dupes, and renders a budgeted (~3.5 KB hard cap, progressive truncation) **map of the brain**. That map carries: top knowledge domains by project-relevance/size/recency (count + max confidence); top facts ("pillars", highest-confidence, ~5); the board (open tasks only, in-progress first, with a WIP count, flagging cards idle ≥3 days and warning when WIP exceeds a soft limit of 3 — nudges aimed at the human, never instructing the curator to close unwitnessed work); and the ~5 freshest memories. If signed memory tools are wired, a line tells the agent to check its personal inbox first.
2. **Noise filtering** — default deterministic rules, namespace-prefix and substring matches with no model (exclude the bookkeeping-namespace prefix, session/lifecycle churn, raw serialized blobs, and self-identity boilerplate); an opt-in **batch judge** replaces the brittle regex (deterministic filter first to honor operator exclusions and spend the judge only on real candidates, then one judge request per memory ("worth showing in a knowledge map?"), cap ~40/request, threshold 0.5, fail-open to the regex). The regex alone once silently ate every task memory — the motivation for grounding this.
3. **Fallback** — on any failure, a simpler signed "10 newest" injection, itself falling back to a soft nudge to load memory before responding.
4. The map's **yield is the warm/cold signal**: pillars/fresh present → warm (recall aggressively mid-task); empty/irrelevant → cold (do not burn turns recalling).

Other lifecycle hooks: a pre-compaction hook mandates consolidating dos/don'ts and durable facts before per-turn detail is lost; a session-end hook posts a lifecycle observation; per-prompt narration nudges are suppressed unless the node is actually reachable. A per-session **mode** can be full / bookend (only end-of-task reflection) / on-demand (no automatic memory calls).

### 13.5 Retrieval pipeline

**The critical degradation mode:** recall quality depends on a semantic embedding model (its dimensionality — e.g. a ~1536-dim semantic model vs a weaker ~768-dim non-semantic hash fallback — together with per-type default confidence and decay rates is configured on the **external substrate node**, not in this component). A dimension/provider mismatch degrades to the weaker hash embedder; the client surfaces a degraded-embedding flag, so the drop is **detectable and logged** rather than truly silent, but recall quietly underperforms until someone notices the flag — so **verifying the embedding configuration is a prerequisite to trusting any recall number.**

**Start-of-turn seeding:** compute the task signature (§11.5); run **two sequential, independently fail-soft recalls** (never parallel — the single bridge connection collides, and identical query strings trip the store's replay protection): one against the recipe domain (top-1), one against the tool domain (top-K, default 25, ranked by learned confidence). A recalled recipe is only *nominated* by similarity (floor 0.3 when the applicability judge is on, else trusted at 0.5); the judge then decides whether it actually fits this request (distinguishing same-words from same-goal), applied at P ≥ 0.7, fail-closed. The seed set = the applicable recipe's composition tools then the top ranked candidates (default 5), pre-loaded into the discovered-tool set.

**Mid-turn knowledge recall:** at most **once per turn**, after a tool batch, keyed off the tail of recent tool output (capped ~800 chars; a cue <8 chars returns nothing without a round trip). **Gating is deliberately NOT keyed on "warm"** — gating on catalog warmth once starved fact recall entirely on any store whose bookkeeping domains were still empty (72/72 queries blocked vs 72/72 answerable with a catalog synced). The live gate is only: the seed ran AND recall has not fired yet. A **relevance judge** then decides whether to recall ("would recalling stored notes about THIS project change how the agent handles this?") — silence-by-default in shape, but **recall-on-doubt in failure direction** (threshold 0.6; null → recall anyway). Then, in this order: **over-fetch** a candidate pool (default 12; 50 in precise mode) at min confidence 0.3; run the **read-path link reasoner** (§13.7) over the *full* pool first (it needs both endpoints of an edge in-set, so it must run before any truncation, and it therefore also sees bookkeeping rows); **then** drop bookkeeping rows; **then** apply the precise **recall-precision filter** (a **default-off** flag) — hybrid-rerank the pool by fusing embedding and lexical ranks (RRF), shortlist to ~20, and run a batched per-candidate judge (one call sharing the cue on a cached prefix) asking *"does this note **govern** this turn — would applying it change what the agent does?"* (yes for a fact/convention/config/host/past-decision about *this* system; no for a different topic, a vocabulary-overlap "look-alike", or a restatement of the cue), keeping P ≥ 0.6 (below the 0.9 used where a wrong answer edits durable memory — here the asymmetric cost is *silently losing* context), fail-open at both levels (judge unavailable → keep all; no verdict → keep it); **slice to the top 4 last**; shape each survivor as an attachment annotated with its edges and corroboration count.

**Reranking:** whenever the model searches for tools, fuse (RRF, damping 60) the search's own order with up to three signals — the store's learned-confidence order, the client-side fitness order, and a *negative* demotion term for proven-bad capabilities. **Only reorders** what the search returned; empty signals pass through.

### 13.6 Memory discipline in the overlay

Mapped onto the verification loop proportionally to task weight: recall before non-trivial work (and re-verify any recalled file/flag/command still exists); record hypotheses as inferences; corroborate on a passing check and promote to fact when durably true; challenge on contradiction (decisive, one-way); link related beliefs with typed edges; reflect ("sleep") at task end; track multi-stage work as tasks; open non-trivial sessions by checking the inbox; claim a task before working; route follow-ups to a specific agent (assign or pipe) rather than orphaning them; and close the loop on piped work with a result.

### 13.7 The ontology (relation vocabulary and reasoning)

Lives entirely in the orchestration layer over the store's free-form typed edges. **Capture-side link classification:** each new fact is compared with its top recall candidates; a cheap degraded-safe heuristic (token-overlap Jaccard, high bar ~0.6) flags a same-aspect value conflict as *contradicts* (it never emits *supersedes* — a wrong supersedes drops a correct answer, a wrong contradicts only over-warns). This heuristic is a **hard gate**: a differently-worded value change it misses never reaches the supersede judge at all. On a contradicts flag, the supersede judge decides whether the new fact supersedes the old (P ≥ 0.9 → mint *supersedes*, new→old); else if they assert the same value, mint *supports*. Two facts captured in the **same batch** are treated as simultaneous (no recency winner) — flagged *contradicts*, never auto-superseded (a flag, default on). Fail-closed.

Relation vocabulary (each a declarative row with formal properties + a read-path action): *supersedes* (demote the old, recency+cycle guarded); *supports* (consolidate the cluster to one representative, "corroborated by N", demote the rest); *contradicts* (flag both sides); *refines* (prefer the richer source, keep both); *duplicates* (collapse, destructive, default off, similarity-guarded); *causes/precedes* (annotate only); *related* (inert). The **read-path reasoner** runs over the recalled set using only edges whose *both* endpoints are in the set (which is also what makes it access-control-safe) and is **non-destructive at recall** ("demote, not delete") — a recency guard ignores a backward supersedes; a cycle guard neutralizes supersedes cycles; corroboration is counted by distinct principal (a self-restatement does not inflate "corroborated by N"; the badge needs ≥2 distinct principals). At **read** time it also collapses byte-identical content from the **same** author (a **default-off** flag, recomputed each read), while byte-identical content from **different** authors is deliberately kept as independent agreement. Fail-open to the flat list.

### 13.8 Fact capture and the write gate

**Stage during the turn, commit at the verified end.** A memory tool *stages* one durable statement; it writes nothing. Staged facts commit at turn end **only if the turn verified** (terminal reason completed — the same hard floor recipe/fitness capture uses); an aborted/errored/blocked turn drops everything staged (a model writing mid-turn would persist an unverified belief that never corroborates).

**The turn-end commit is queued, not awaited (#497).** A blocking commit runs on the turn thread before the turn is handed back, so a slow or fencing node held the operator's next message behind it (the pane had already promised that message would be seen at the next tool call, with the tool loop already over). The verified turn end therefore hands its staged facts to the same durable local outbox the slow-node path spools to, and returns at once; a backoff retrier delivers them across turns and restarts. The reported outcome is honest about what is known at that instant: `TurnCommit{queued: N}` with the receipt and the operator notice saying **queued N fact(s)**, never *stored* — a queued record is durably on disk and must not be re-stated (a second write would duplicate it, there being no idempotency key), but the node has not accepted it yet. The hold path (§13.9/#798) still runs on the queued records: the read-back and the hold escalation happen off the turn thread, so a hold still raises the streak without making the operator wait for it.

**Commit = write + corroborate** (not write alone): measured, a plain write is buried against equally-matching clutter (0/72 answerable); corroborating on the verified establishing turn recovers 72/72 at mean rank 0.08. Corroboration is the ranking signal and must happen *at capture* (reinforcement-on-later-use scored 0/72 — it can only fire after a hit and never bootstraps).

**The write gate:** (1) the turn verified; (2) the candidate normalizes to a real statement (12–600 chars, ≥4 genuine words — a value list/fragment/transcript is rejected); (3) capture is explicit and narrow.

**Grounding ladder** (decides *corroboration*, not storage): the fact's **specifics** (tokens carrying a digit, an identifier shape, or a non-leading capitalized word — names/numbers/versions/ids) are checked against sources strongest-first: *file* (read from disk — exact), *observed* (found in real tool output the harness captured — mechanical), *quoted* (found only in text the model typed — weaker), *none*. **Corroboration is granted only for file or observed grounding**; a quoted/none fact is still stored (recallable) but not rank-boosted on the model's say-so. Ordinary words are not checked (honest paraphrase passes); a fact whose specifics are *contradicted* by an authoritative file is refused outright (the model is told which specifics are missing so it can restate). Facts committed in one turn are deduped case-insensitively (a turn stating a thing twice must not self-corroborate). Writes never throw (a transport failure on one fact is counted; the rest proceed). An opt-in **write read-back verification** flag re-reads each committed fact in a bounded retried round-trip (the store is eventually consistent) and records in an unverified list any fact that silently failed to land — serving the "make silence impossible" rule.

### 13.9 Fitness ledger (client-side reinforcement)

Because single-principal corroboration is dormant, reinforcement runs through an append-only local journal of **verified** capability outcomes — each a record of a capability's kind (tool / recipe / agent / skill), its name, and a boolean success — **the machine (a real check passing) is the judge; the ledger records the votes.** Capture at verified turn end one outcome per used tool and the used recipe (a turn where no check ran contributes nothing). Aggregate to a per-capability record: invocation count, success count, failure count, a success rate, and a last-seen timestamp. Rank: the success rate fused (RRF) into tool ranking — **boost** proven-good (≥50% over ≥2 tries), **demote** proven-bad (≤40% over ≥5 tries — deliberately more evidence-hungry; this is the forgetting half, independently gateable, whose unique value is sinking a tool that drifted bad). An optional agent-attributable error signal (off by default) folds a per-tool failure into "ok" **only** when the failure carries an agent flag AND no infra flag (~2,663 of 4,479 historical failures were infrastructure — penalizing a recipe for someone else's outage teaches the wrong lesson). Honest caveat: fitness quality = verification quality.

### 13.10 Feedback reinforcement (grounded, human-in-the-loop)

The user's **next message** is read as feedback on the prior reinforced target (no thumbs UI). Default on, fire-and-forget, **soft-only** (modulates fitness rank; never fires a challenge). Tier 1 (polarity): one judge request, two checks ("did the user say it was wrong? / right?") with look-alikes named ("push it" = next task, not approval), threshold 0.7 (a second feedback confidence floor, default 0.66, is distinct from this polarity threshold — it is the minimum judge confidence for a polarity verdict to be acted on at all; below it the feedback is treated as neutral), disapproval wins a tie, null → neutral. Approve → soft boost; disapprove → escalate. Tier 2 (grounded critic): a disapproval escalates to a multi-turn subagent with full tool access on the configured judge model (cross-model decorrelation — the worker must not grade its own work), which inspects the real artifacts, can re-run the check, and returns HOLD (unjustified → no change) or REVISE (real defect → soft demote). Fail-open.

### 13.11 Consolidation, promotion, and the turn record

**Consolidation ("sleep"):** at task end the model reflects (noise decays, insight is kept); a deeper offline pipeline selects *settled* memories (confidence ≥0.85 AND ≥3 distinct corroborations) and distills the recipe library deterministically into supervised training examples with a provenance manifest (the weight-baking phase lives outside this subsystem; a later challenge to a source memory flags the adapter for retraining).

**Promotion (project-scoped → shareable):** the one hard safety boundary — a project lesson may be promoted to a public tier only without dragging a secret along. A sanitizer redacts secret-shaped tokens and a caller-supplied project-name deny-list; the builder only ever produces a **proposal** (never writes) and marks it requires-review unless nothing high-risk and no project name was present. "Recommend, don't auto-apply," because the failure mode is a leaked secret.

**Turn lifecycle:** at **start**, drop idle deferred tools; score the prior reinforced target as feedback; if this is a hand-off turn (it used only team-create / send-message / spawn tools and did no work itself), short-circuit — skip recalls, skip the Stop verification gate (§10.2), and skip recipe crediting (the teammates, not this turn, will do the work); else seed (§13.5), load fitness lists, set turn state, optionally pre-load the specific tools the request needs via one batched judge over a shortlist, restore a working-memory plan if there are no live to-dos, sync the catalog. **During**, accumulate used tools and bounded (~40 KB) observed tool-output text for mechanical grounding, fire mid-turn recall once, let the model stage facts. At **end**, persist the working-memory plan; capture facts if the turn verified; then **grade the turn** via a two-check judge:

| did the request? | something broke? | grade | memory learns |
|---|---|---|---|
| yes | — | strong | recipe + tools credited |
| no | yes | failed | recipe challenged, tools marked failed |
| no | no | unknown | **nothing** (unfinished ≠ failed) |
| unsure | — | unknown | nothing (re-asked at max effort first) |

This replaced treating "ended normally" (~91% of turns) as success. **"Not done" is deliberately not "failed"** — grading a read-only first step as failure would demote basic tools every time work starts. Outcome: verified+strong → corroborate the used recipe (only if the turn actually *followed* it — used ≥1 composition tool), reinforce used tools, or record a new recipe (fresh at confidence 0.7); unverified/failed → challenge the followed recipe. A lost write is surfaced loudly, not swallowed. (This turn-outcome grader is a **separate** judge from the Stop gate of §10.2 — one teaches the fitness ledger, the other blocks conclusion; do not conflate them.) An **observe-only tagger** (off by default, writes nothing, changes nothing — a steering tagger would contaminate the base rates it measures) journals the co-recalled set, positive-outcome unions, terminal reason, and later feedback, time-aligned to the per-tool telemetry journal for offline analysis.

### 13.12 Capability-ratchet progress ledger

The capability-ratchet is **half-wired**. Its *behavioral overlay is live*: when the memory tier is active the launcher appends a ratchet instruction to the system prompt by default (§1.3), directing the model, on a hard or previously-attempted problem, to recall a dedicated progress domain first — start from the best prior advance and avoid recorded dead-ends rather than re-deriving them — and, after verifying a real sub-result, to record it so the next attempt starts higher (a false advance would corrupt every later attempt's baseline, so only *verified* advances are recorded). What is **built but not yet wired** is the specialized store-backed ledger behind it: the typed partial-progress records and the record/recall/score helper functions exist and are tested but have no live caller, so the overlay currently drives this through the generic recall/record memory tools rather than the dedicated ledger API. The intended record shape: a progress record tagged with a kind and a per-kind confidence — *dead-end* (an approach ruled out, 0.85 — a ruled-out path is near-certain), *lemma* (a proven sub-result, 0.75), *narrowing* (a reduced search space, 0.7), or *solution* (0.7) — with a *builds-on* provenance link tying a record to the advance it extended.

### 13.13 The three memory stores

The system maintains **three distinct memory stores**, and a rebuild must not conflate them:

1. **The consensus typed-graph substrate** (this section) — the shared, cross-agent, confidence-weighted, decaying institutional memory with typed edges and consensus corroboration. The durable brain.
2. **The transcript vector store** (§5.5) — a per-project, on-disk local recall index (cosine ∪ BM25) over chunked conversation turns, used only to rebuild a virtualized request. A fast, local, session-history index, neither shared nor consensus-validated.
3. **The file-based memory tier** — at end of loop a fork distills durable memories to an on-disk memory directory as plain files; later turns search them by relevance and age them out. A lightweight, local, human-readable store independent of the substrate and of the transcript index, which runs even when the consensus network is absent.

They differ on three axes: **sharing** (only the substrate is shared / consensus-validated; the other two are local), **purpose** (institutional knowledge vs. request reconstruction vs. lightweight durable notes), and **lifecycle** (substrate memories decay and are corroborated; transcript chunks live as long as the session's project index; file-tier memories age out on their own schedule).

---

## 14. Cross-session peering, teams, and messaging

### 14.1 Governing principle

> **The local socket is only a doorbell; a durable store carries the message.**

A send first commits the message to a durable store, then best-effort pokes the recipient's socket so an idle session reacts immediately. If the poke fails, nothing is lost. This gives: no loss when the peer is not listening; delivery to a session **not running yet** (addressed by place/role); one code path for local and future cross-machine delivery; and an audit record per message. The characteristic failure mode is **silence** (a dropped message is indistinguishable from "nobody sent anything"), so delivery receipts are first-class and a send that goes nowhere must be visible to the sender. (One side-effect worth noting up front: a *delivered* peer send to a memory-keyed recipient writes a typed delivery edge into the memory graph, best-effort and off the critical path — so sending can mutate the memory graph.)

### 14.2 Identity and addressing

Distinct notions, never conflated: a **session name** (human handle; if unset, derived as working-directory-basename + a 2-char stable hash of the session id, using the low bits so same-directory sessions differ); a **session address** (what a sender routes to — equal to the name when unambiguous; two live sessions sharing a name each get a pid discriminator and are flagged ambiguous, and a bare ambiguous name is **refused** rather than guessed); a **place/role address** (`project:<path>` addresses a *directory*, not a session — the message waits in that directory's mailbox until a session next works there); a **backgrounded-agent address** (`<host-socket>#<agent-id>`); and a **durable-store (bus) identity** (operator/root, principal, companion, teammate display name).

**Identity is coarse and known to be so.** The sender's name travels *inside* the payload; the transport does not bind it. On receipt the harness checks consistency only (the reply address points at a socket that exists, owned by a live registered session whose derived name matches the claim) — passing means only "a process running as this user is consistent with this name"; any local process under the same user can satisfy it (a ~15-line spoof passed by naming a real session's socket). A failed check renders with an explicit **unverified** marker. The real fix (kernel peer-credential attestation — connecting pid vs recorded owner pid + process start-time + boot id against pid reuse) needs a native capability the runtime lacks and is **unbuilt**.

### 14.3 The session registry and discovery

Every top-level session writes a registry record at start (per-user directory, mode 0700, record 0600) and unlinks it on exit, carrying pid, session id, cwd, start time, kind (interactive/background/daemon/daemon-worker), name, live status, bus identity, doorbell socket path, a cross-machine bridge id, and any hosted backgrounded agents. Records are written **atomically** (temp + rename) because two writers (startup, socket-bind) otherwise leave a valid object followed by a fragment that a reader skips, making a live session invisible. Discovery lists only records whose pid is **probed alive** (liveness is never trusted from the file). Reading never sweeps stale files (a separate housekeeping path owns deletion); discovery best-effort reaps dead sockets (a reused pid is alive, so its socket is never reaped). Discovery merges in sessions of a **foreign (third-party) harness** from its separate registry, each tagged uncleared-foreign, into one list (the question "who can I reach?" is the same; a name shared by a local and foreign session becomes ambiguous and must be addressed exactly — resolving it silently could send a local-meant message off the machine). A one-time warning fires when another live session shares this exact name (it warns, never renames — the holder keeps the name). The listing tool returns per peer: a routable address (socket when reachable, else bare name), name, cwd, kind, status, a reachable flag, an ambiguous flag, a clearance field (local vs uncleared-foreign), and nested backgrounded agents — insisting the model pass the address verbatim (a bare name is treated as a *teammate* and filed into a mailbox no peer reads).

### 14.4 Transports

- **(a) Local doorbell socket** — per-session, 0700 dir, 0600, owner-only. Newline-delimited JSON frames: optional first auth frame (a per-session token), a message frame carrying the sender, the text, an optional reply-to address, an optional handler selector, an optional sender-bypasses-permissions flag, and an optional target-agent id, and a ping→pong. The server answers **every** frame with a receipt (delivered / held / refused / error + reason). Message text cap **4000 chars** (a note, never history or files); a connection sending >256 KB without a newline is rejected. Binding is idempotent and never fatal (an unbindable session still works, merely unreachable until its next turn). A per-session token lets a child/hook post into its own session (treated as own-child, not a peer).
- **(b) Durable mailbox (store of record)** — a message that cannot be handed over now is deposited under the recipient's key and drained when a session for that key starts. The key is the **working directory** (hashed), not the name (the next session in a directory answers to a different derived name). Per-recipient cap 100 (oldest dropped); messages older than 14 days dropped on drain; **claim-on-read by atomic rename** (two sessions sharing a key cannot both deliver the same message).
- **(c) Dual-backed** — the file mailbox is the floor (works with no node, no identity, offline); when a bus is available the same message is *additionally* recorded for signing/audit/federation — **always additive, never the sole copy** (backing reported as file or file+bus). The module writing the file copy deliberately has no self-service path to the bus (that could report audited when nothing was written).
- **(d) The message bus** — an auditable, persisted channel with a pending→claimed→completed lifecycle; two client shapes (a shared one signing as the node, a per-identity REST client signing each request as a teammate). **Inbox reads claim-on-read** (every returned item atomically transitioned to this agent); a claimed item is owned and must not be dropped. Master switch off by default.
- **(e) Cross-machine** — **uniformly unavailable in this build.** A cross-machine address returns an honest failure: the relay delivery call always returns not-ok, and the relay socket is hard-blocked by the egress guard (it should never connect). Owned-infrastructure bus **federation** is separately unbuilt (a stub that fails honestly). Either way a cross-machine send cannot deliver; the clear failure names the owned-infrastructure bus as the intended future channel.

### 14.5 Sending — routing decision tree

In order: (1) bare name that is a **teammate** → local teammate mailbox (teammates keep precedence for a bare name); (2) bare name resolving to exactly one live peer → rewritten to its socket (>1 match → refuse); (3) cross-machine address → honest failure (relay egress-blocked; federation unbuilt); (4) place address → always durable, deposited into that directory's mailbox (+ bus copy when available); (5) socket address → attempt synchronous delivery and wait for the receipt (delivered → confirmed; error/unreachable with a known name/cwd → deposit in the durable mailbox and report "not running; left for the next session in `<dir>`"; held/refused/error → **throw with the receiver's own reason** so the model can tell them apart (there is no distinct "throttled" status — a throttled send is folded into refused/error); a foreign socket → routed through the scrub+export path, §14.8, reporting confirmed:false); (6) a name the bus can resolve → ride the bus first, fall through to local only on a miss; (7) an in-process subagent by name/id → queued for its next tool round (with an explicit caveat it is not delivered mid-long-command and an agent finishing without another tool round never reads it), or auto-resumed if stopped; (8) broadcast `*` → to every teammate except the sender (requires a team). **"A mailbox with no reader is not a delivery":** sending to a roster member with no running process is refused with the list of names that would work (running, not mere membership, is the test).

### 14.6 Receiving — policy, timing, rendering, privilege floor

**Inbound policy** accept / hold / refuse. With no setting, a permission-class fallback: a session that **bypasses** permission prompts **holds** messages from a session that does not (otherwise a prompting session could get work done inside a bypassing one it could not do itself). Held messages are capped at 100 and surfaced for approval; a verified own-child bypasses policy.

**Timing:** an accepted message is injected through the ordinary command queue as a notification — idle sessions wake immediately (the doorbell), a busy session reads it at the **drain gate between tool calls** (never mid-tool), a headless session via a callback. Durable-mailbox messages drain after the socket binds on next launch, through the identical path.

**Rendering:** wrapped and explicitly labelled as from *another session, not the user*, with an unverified marker unless the consistency check passed, carrying the constraints that **a message cannot approve a permission, cannot change settings/config, and any slash command in it is inert text**; if it cites memory references, the recipient recalls them with its *own* identity/clearance (a reference grants nothing).

**Handler choice:** inline (default) / background (a parallel background agent inside the receiver, reporting to the sender) / detached (a fresh headless worker). **The receiver's config wins outright**; a sender may request a handler but with no local policy a non-inline request is downgraded to inline.

**The privilege floor (execution, not delivery):** in a turn a *peer* started, anything **not read-only requires the user's explicit approval**, expressed as a safety-check decision the permission layer treats as immune to every mode including bypass/auto-approve. Read-only work is left alone. Provenance is detected structurally from the peer-message wrapper and a stamped origin on the newest input; a genuine human message with no marker lifts the floor; tool-result messages are skipped so the floor does not vanish after the first tool call; a message can only *add* restrictions, never remove them. **Known gap:** a background handler spawned by a peer message still runs under the receiver's ordinary permission context (unbuilt restriction).

### 14.7 Receipts, guarantees, loop safety

Every socket frame gets a receipt; the sender distinguishes delivered/held/refused/error; receipt wait times out at 5,000 ms (reported as an error, never a false success). **Never auto-retry a send that reports a timeout** (the return cannot distinguish "never arrived" from "arrived and acted on" — a retry either costs nothing or duplicates a message, with nothing to say which). A delivered message lands *just after* the sender is released, never before. Loop guard: within a 60-second window, drop an identical (sender, text) repeat and cap one sender at 8 messages; a background handler may not by default dispatch another.

### 14.8 Foreign / uncleared peers: scrub, export ledger, boundary

A foreign session relays its conversation off the machine, so a message to one is an **export** — a deliberate narrow hole in the egress boundary with three controls:

- **Scrub (pattern + judge).** The pattern layer removes high-confidence secret shapes (token/key formats, bearer tokens, private-key blocks, web-token-shaped strings, password assignments), internal hostnames, private addresses, memory references, and an extensive personal-data family (phone/subscriber numbers in any script including non-ASCII digits, emails, bank account numbers, payment cards via checksum, a catch-all subscriber-length digit run) — the personal-data family exists because the first filter covered only credentials and real subscriber numbers leaked ("a shape covered is not a domain covered"). Numeric rules deliberately over-match (over-redacting a timestamp is cheap; a leaked number may be reportable); file paths and project names are deliberately *not* redacted (over-scrubbing yields unusable messages, so people disable scrubbing). The **judge layer** runs the calibrated model over the loopback interface (the text never leaves the machine to be judged) over what the patterns left — additive only (may redact more, never less), answering (a) a missed span *is* personal data → redact it (≥0.5), and (b) personal data remains but it cannot point at a span → an affirmative block (≥0.7, only when nothing was caught). Timeout 45 s; **fails closed at the transport** (if the judge did not answer, the export is refused by default — the judge runs on the machine's own model, so "no answer" usually means the backend is down and the session cannot work anyway). Removed spans are reported **to the sender only** (who already holds the original) and **never** written to any log.
- **Export ledger (the primary control).** Every export is appended (by the transport, so no call site can send without logging) recording recipient, a ~140-char scrubbed preview, a cryptographic digest of the exact bytes sent, byte count, redaction categories, timestamp, sender, cwd — but **not** the body (a durable plaintext archive would be a worse liability; the digest proves what went out if the original still exists). The ledger never throws. Because patterns are incomplete by construction, the ledger — not the filter — is the real control.
- **Preamble.** Every exported message tells the foreign session what it is talking to (a self-hosted peer, not a service), where to reply, that the content was redacted *by this sender* (stated as a sender action, never a channel guarantee — the socket accepts unauthenticated frames), and that arriving identities cannot be verified.

The harness accepts the foreign envelope on its own inbox but stays **silent** to a foreign sender and closes promptly (the foreign client half-closes and never reads a reply; a receipt would stall it into a false timeout). The foreign harness cannot discover this one (it does not read this registry).

### 14.9 Teams, teammates, companions, live-worker counting

A **team** is a shared on-disk file plus a task-list directory created by a lead (one team per lead; a taken name gets a generated slug; the lead is the sole initial member and is deliberately not marked a teammate; registered for session-end cleanup). Delete refuses while any non-lead member is active; with force it terminates stragglers (graceful shutdown asks the teammate's *model* to approve and a model may simply not — observed four of five approving, one holding the team open forever) and reports precisely which it killed vs which were already gone. **Teammate messaging** uses a local mailbox teammates drain while running; control messages (shutdown request/approve/reject, plan approve/reject) are structured (only the lead approves plans). With the bus on, team messages ride a single router — a teammate sends as itself if it has a provisioned identity, else via the shared node bus, with a bare name first *resolved* to an addressable recipient; every bus miss falls through to the local mailbox. **Companion provisioning** (so a teammate's traffic is attributed to it): keyed by the full role@team id, granted a clearance level (0–4, default 2) and a capability mask and a unique home domain; fail-soft and idempotent (a failure returns null and the teammate falls back to the mailbox with zero behavior change — a teammate is never blocked by the bus). **Live-worker counting** governs the concurrency cap by counting teammates whose task has **not** reached a terminal state (liveness, not roster membership — a stale roster entry otherwise saturates the cap and silently switches team dispatch off). The parallel-worker cap defaults to 5 (0 disables), each worker taking a distinct board identity. **Coordinator mode** (gated) is an orchestration posture: the top session spawns workers, continues them (a follow-up to a worker id reuses its loaded context), and stops them; worker results arrive as notifications between turns; workers get a restricted tool set and the coordinator synthesizes findings itself.

### 14.10 Shared team memory

Syncs a per-repository team-memory directory to a shared server store keyed by the repository's remote. **Pull** overwrites local (server wins per key); **push** is a delta (only keys whose content hash differs), upsert on the server (keys not in the PUT preserved); **local deletions do not propagate** (restored on next pull). A watcher does an initial pull then debounces local edits by 2 s. Conflicts trigger a hashes-only re-probe and a tighter retry (≤2 conflict, ≤3 request retries); **local wins on content conflict** (the active edit must not be silently discarded). Caps: per-entry 250 KB (oversized skipped); PUT bodies batched under ~200 KB with deterministic sorted-key bin-packing so batches are stable across retries. **Secret scanning before upload** — a file matching a credential pattern is skipped entirely and the user warned by type (never value). Permanent failures suppress the watcher to avoid a retry storm (a prior incident emitted ~167K push events over days).

### 14.11 Remote agents, scheduled triggers, takeover

**Remote session control:** a client manages a session elsewhere over a web-socket subscription + HTTP POST, relays permission prompts back for a local decision, supports interrupt/reconnect and a viewer-only mode. **Scheduled remote triggers:** list/get/create/update/run server-side scheduled agents via an authenticated API (token added in-process, never exposed to the shell), gated behind a flag and a policy allow. Both route through a hosted service, so in a hardened/offline config they are unavailable and the owned-infrastructure bus is the substitute. **Takeover** means **importing work started in a foreign harness** to continue it locally (not seizing another live process): a script reads the foreign config read-only, writes only under the local config, is idempotent with a dry-run, and can detect/list/import a session (copying the transcript **and** its file-history backups so rewind/restore works) and **merge** (not overwrite) foreign agents/skills/commands/rules/hooks, rewriting path segments to the local config dir.

---

## 15. Model/API bridge, egress guard, token estimation

### 15.1 Translation

Three adaptation mechanisms: a **base-URL retarget** (a per-call base-URL/key override lets one session route specific calls — e.g., a verification gate — to a different endpoint); an **extra-body passthrough** (server-specific knobs merged into the request body; the key channel is a chat-template keyword-args map — a generic inference-server field whose contents the gateway forwards verbatim into the model's chat template — carrying a reasoning-effort field with values low / medium / high / none and a thinking-enable boolean); and a **streaming-shape repair** (server-sent events from a non-cloud base URL are intercepted line-buffered and the opening event rewritten to re-insert the message-object type/role fields the local server omits and the client's stream parser silently stalls without — cloud and non-streaming responses pass through untouched).

### 15.2 Multi-tier routing

The main/reasoning tier (thinking on); the small-fast utility tier (naming/titling/token-probe/prompt-hook judgements/key verification — falls back to the main model if unconfigured); and the sentence-embedding tier (recall, hybrid retrieval, tool matching — **fail-open**: an unreachable embedding endpoint degrades to token-overlap rather than failing the session).

### 15.3 Minimal-reasoning behavior and why

Utility calls must stop a reasoning tier from spending its whole budget thinking and returning empty content. The suppression is **endpoint-conditional**: against a vendor cloud endpoint, set the thinking-enable boolean to false through the chat-template keyword-args map; against the local reasoning model that flag instead *leaks* reasoning into the visible text and at a low output cap eats the whole budget, so set the reasoning-effort field to its lowest value instead, keeping reasoning minimal and *extracted out of* the visible content. A single mode knob governs this (minimal everywhere / full / minimal-only-in-subagents); a user-supplied value is never clobbered; a per-request thinking-token budget is intentionally not wired (the endpoint does not forward it). Token-count/utility calls use a minimal shape (1 output token when thinking off, or 2048 with a 1024 thinking budget when reasoning blocks are present).

### 15.4 Retry / fallback / error classification

Backoff: honor an integer retry-after header exactly, else exponential 500 ms × 2^(attempt−1) capped at 32,000 ms + up to 25% jitter; a computed delay over 60 s is surfaced as a countdown. Default max retries 10 (fewer for lightweight calls); a separate consecutive-capacity-overload counter caps at 3 before fallback/bail. **Retries:** connection errors, request/lock timeouts, any 5xx, auth-refresh (clear the cached key), rate-limit except for consumer-subscription accounts, overloaded markers, recoverable context-overflow. **Capacity (overload) is retried only for foreground sources** where a user blocks on the result; background/utility sources **bail immediately** (each retry is 3–10× gateway amplification and the user never sees those fail). After the capacity cap: if a fallback model is configured, throw a **fallback-triggered signal** (model switch) carrying original→fallback; else a terminal "repeated overload." **Context-overflow:** recompute available context as limit − input − a 1,000-token safety buffer, and give up (rather than loop) if what remains is below a 3,000-token output floor; a dedicated classifier recognizes "prompt too long: N > M", parses the gap, and maps it to the distinct prompt-too-long condition that drives compaction. A fast-mode variant and an opt-in unattended/persistent mode (retry capacity near-indefinitely with higher backoff, per-wait cap 5 min, total reset cap 6 h, keep-alive every 30 s) exist. Terminal failure throws a "cannot retry" wrapper carrying the original error and retry context.

### 15.5 Egress / local-only guard

**Purpose:** the harness is forked from a cloud CLI but has no backend of its own; any call to the original vendor's or its telemetry providers' hosts would leak session info. The guard **refuses all such calls**: it blocks by host suffix (exact host or any subdomain) a fixed set — the vendor's cloud API, web-app, chat, and developer domains, a government-cloud onboarding host, and several telemetry / error-reporting / product-analytics / feature-flag provider hosts. Enforcement is **fail-closed and default-on**: two global interceptors installed once at process start (one on the HTTP client, one wrapping the global fetch primitive) resolve the effective URL and reject blocked ones (some call sites throw a dedicated "egress blocked" error, some return a boolean for silent early-return); both log a one-line warning. The only way off is an explicit debug override. A malformed/unparseable URL is treated as not-blocked (the guard blocks only what it can positively identify). *(The concrete list — 10 host suffixes across the categories named above — is fully specified in the implementation, not something to reconstruct; a vendor-neutral rebuild substitutes the equivalent hosts of whatever upstream it forks.)* A managed remote-container profile can additionally stand up a session-scoped auth-injecting proxy — fail-open at every step, with the session token kept heap-only and the process marked non-dumpable.

### 15.6 Token estimation fallback

When the endpoint returns no usage and a token-count probe is unavailable or fails (the probe returns null, never throws): default ~4 bytes/token (char length ÷ 4, tunable to the local tokenizer — the default is inaccurate for local models and drives compaction timing, so the default stays conservative unless opted in); dense structured text ~2 bytes/token (many single-char tokens); images/documents a flat ~2,000 each (so a 1 MB embedded document is not mis-estimated at hundreds of thousands of tokens — the constant matches the micro-compaction image cap). Structured blocks are summed per block (text by length; tool calls by name + stringified input; reasoning by payload; tool results recurse).

---

## 16. Background-process housekeeping

Detached "survive-the-disconnect" monitors are spawned in their own session so they outlive a disconnect — which also makes them escape the harness process tree, where ordinary cleanup cannot reap them. Housekeeping adds deterministic, isolation-safe cleanup under the harness's **own** private config home (never the mainstream tool's), disableable with one switch.

**Tracked:** a session-liveness registry (one file per live session at session-start, carrying a *verified* harness pid + start time, removed at session-end) and a monitor registry (one file per launched monitor, keyed by its process-group id). **Leak-proof launcher:** each monitor is **bounded** (a hard max-lifetime timeout, default 7,200 s, so it self-terminates even if its exit condition and the reaper both never fire), **owned** (registered under the spawning session), and **detached** (new process group so the reaper can later signal the whole tree).

**Supervision:** session-start marks this session alive (verifying the harness pid by walking up to 3 parent processes) and runs one reap pass; session-end removes this session's file and reaps. **Reap policy — deterministic, no clocks:** kill a monitor **only if both** (1) we own it (the launcher registered it) and (2) its session is provably dead (registry file gone, or the recorded pid dead). Liveness is a fact, never a timeout. Kill sequence: signal the process group with a terminate signal, wait ~0.3 s, then a kill signal (falling back to the leader pid); then remove the entry and delete the dead session's scratchpad. Keep the newest 15 shell snapshots. **Untracked orphans are reported, never killed** (ownership cannot be proven). The one place age is used is an opt-in sweep of scratchpad temp directories older than a default 7 days (temp files only, never a process). **Self-match-trap avoidance:** orphan detection filters by parent-is-init + a scratchpad-path pattern rather than a command-line substring that would match the scanning shell; kills are driven purely off recorded process-group ids, so the reaper can never signal its own shell.

---

## 17. Cross-cutting invariants (consolidated)

- **Fail-open where safety is not at stake; fail-closed where durable state is mutated or data leaves the machine.** A judge timeout is indistinguishable from "no," so size every judge budget above the tail latency, and let graph-editing/dispatching/exporting callers treat null as "don't act" while filtering callers treat null as "keep everything."
- **Never report unverified success; make silence impossible.** A send that goes nowhere, a lost write, a skipped deploy, and a never-triggered path must all surface.
- **Exactly one tool-result per tool-use block**, always.
- **The model's tool-use emission — not its declared stop-reason — drives loop continuation.**
- **Prompt-cache byte-stability:** never mutate model-emitted content in place; backfill on clones; warn cache-break detection on every content-shrinking operation.
- **The full transcript is always written to disk untouched**, regardless of what the request carries; summaries point the model to it; older history is never dropped unless recall returned a replacement.
- **Main-thread vs. sub-agent isolation:** process-shared state (collapse store, memoized caches, cache-edit tracking, deletion state) is reset only for main-thread compactions.
- **Verified means verified:** every reinforcement is gated on a real check passing, never self-report; the final authority is mechanical ground truth, never a vote.
- **Eviction = terminal AND notified; liveness is proven, never assumed from a file or a timeout.**
- **No recursion / no loops:** workers and teammates never auto-dispatch; machine-delivered report turns are never judged or dispatched; the Stop gate never re-blocks the same turn into an infinite loop.
- **Addressing isolation:** a nudge/message reaches only the worker/session that earned it; a message cannot approve a permission, change config, or run a slash command.

---

## 18. Consolidated numeric constants (behavioral meaning)

**Context:** summary reserve 20,000; auto-compact buffer 13,000; warning/error buffers 20,000; blocking buffer 3,000; summary-overflow retries 3 (drop 20% of rounds if the gap is unparseable); compaction circuit breaker 3 consecutive failures; externalized-memory keep ≥10,000 tokens AND ≥5 text messages, cap 40,000; idle micro-compact gap 60 min, keep recent 5; server-native tool-clear trigger 180,000 keep 40,000; collapse commit ~90% / block ~95%; virtualization budget 15,000, tail 16, recall cap 8; precision over-fetch 50 (else 12), shortlist 20, keep P ≥ 0.6; image/document estimate 2,000; token estimate 4 (dense 2) bytes/token.

**Turn loop:** turn counter starts 1; output limits 8,000 → 64,000; output-recovery retries 3; structured-output retries 5; queue-drain cap 3; token-budget completion 0.90, diminishing 500 after ≥3 continuations; max parallel tools 10; error ring buffer 100.

**Tool disclosure:** search max_results 5 (hard max 25); shortlist 12; need-threshold 0.5; stub description 200 chars + 8 arg hints; idle eviction 3 turns; embedding timeout 5,000 ms; auto-defer native threshold 10% of the window, char heuristic 2.5 (the chars-per-token ratio used to size deferred-tool schemas against the window when the token-count API is unavailable).

**Judge:** effort low/high/max ≈0.6/1.7/8 s (~94/97/97.5%); timeout ~20 s; unsure band 0.15–0.85; re-ask budget ~30 s; self-heal throttle 60 s; prompt-hook timeout ~30 s; prose-verdict block ≥0.85 (~10 s); Stop-overturn ≤0.15 (~30 s).

**Subagents/guards:** auto-dispatch worker cap 3 (1–10); dispatch "real work" ≥0.7; dispatch pre-filter min 25 chars; gate fail-open after 3 refusals; fanout min 2, concurrency cap 5; runaway hard caps 600 calls / 45 min; runaway failing-repeat 8-in-a-row + ≥4 in-window errors; error flood ≥15 of 25; runaway stuck ≥0.7, ≤3 asks; remote nudge streak 3, cap 2, refusal cap 8, P ≥ 0.6; delegation auto-background 120 s (hint 2 s, cleanup 1 s); fork-child turn cap 200; tool-server readiness 30 s / 0.5 s; result payloads 100,000 / 200,000 chars; exploration plan 8–20 steps, round-one 15, follow-up 10, files floor 3; remote poll 1 s, confirm-idle 5 polls, review timeout 30 min; shell stall watchdog 45 s / 1 KB tail, monitor 16 KB/tick / 5 s; teammate UI mirror 50; background activity ring 5; post-terminal grace 30 s; output file ~5 GB / default read ~8 MB.

**Memory:** semantic dim 1536 / fallback 768; recipe trust 0.5 (nominate 0.3), applies ≥0.7; recall/precision ≥0.6; supersede mint ≥0.9 (supports is the same-value else-branch, no separate threshold); feedback polarity ≥0.7; map noise ≥0.5; turn-grade band ≥0.85 / ≤0.15; start-of-turn top-K 25, seed 5; mid-turn over-fetch 12 (50 precise), keep 4, min conf 0.3; RRF damping 60; fact 12–600 chars / ≥4 words; fresh recipe 0.7, captured fact 0.9; consolidation ≥0.85 conf + ≥3 corroborations; fitness boost ≥50%/≥2, demote ≤40%/≥5; dedupe guard 0.5; board WIP soft 3 / aging 3 days; map budget ~3.5 KB, fetch ~200 / judge ~40; parallel worker cap 5.

**Peering:** message text 4000 chars; frame guard 256 KB; receipt timeout 5,000 ms; mailbox 100/recipient, 14-day expiry; held queue 100; loop guard 60 s / 8 per sender; export judge redact ≥0.5 / block ≥0.7, timeout 45 s; companion clearance 0–4 (default 2); team-memory per-entry 250 KB, PUT batch ~200 KB, debounce 2 s, ≤2 conflict / ≤3 request retries.

**Bridge/housekeeping:** retry base 500 ms / cap 32,000 ms / jitter ≤25%; max retries 10 / capacity cap 3; context safety buffer 1,000 / output floor 3,000; fast-mode short-retry 20 s / cooldown 10–30 min; persistent per-wait 5 min / reset 6 h / heartbeat 30 s; proxy CA fetch 5 s; monitor max lifetime 7,200 s; reaper terminate→kill gap 0.3 s; shell snapshots kept 15; temp sweep 7 days; event buffer 100.

---

## 19. Known gaps and undetermined behavior (flag during rebuild)

- **Strong sender authentication** (kernel peer-credential attestation + process start-time + boot id) is unbuilt (needs a native capability); the nonce reply-address challenge is designed but deliberately not built (it would mislabel all foreign senders unverified). Peer identity is therefore consistency-checked only, and must render unverified.
- **Peer-dispatched background handlers** are not yet restricted to read-only; in a bypass session they inherit the receiver's full permission context.
- **Cross-machine federation over the bus**, role-by-ownership addressing, and node-token companion identities are designed/partial; node-token identities cannot reach the bus on the current node.
- The **cross-model judge** is off by default and **unproven** (benchmarks were capability-saturated); whether it earns its latency cost is open.
- **Remote-nudge efficacy is openly weak** in the source's own notes (one model ignored two judged nudges); the tool-error and leash escalations were the response, and whether they change behavior is model-dependent.
- Context **collapse**, **reactive compaction**, and **snip** implementation modules are feature-gated out of this build and are genuinely not in the checkout; their integration-level behavior is corroborated from call sites, but the internal thresholds (e.g. collapse's ~90%/95%) and the tool-output classifier could not be sourced here and must be taken from their own (excluded) modules.
- Whether **knowledge recall compounds** end-to-end on a live model (vs. in a deterministic sim and on seeded facts), whether request virtualization's flag-on path holds in a live interactive session, and whether re-propose's lost provenance ever matters are deliberately left measurable rather than decided.
- The concrete **egress block-host list** and the exact per-event command-hook timeouts are configuration the rebuild must fill in from the original.
- **Per-model context-window sizes** feeding all context thresholds come from external model configuration, not this system.
- **Remote-session poll constants** (idle believed only after 5 consecutive idle polls, ~1 s poll interval, 30-min review timeout) are confirmed against the remote-session code — stated as fact, not provisional.
- The **re-propose continuity-loss tripwire** (§13.3) is confirmed absent from the client sources (the only continuity code is an unrelated server-side domain-ownership recovery); it is therefore server-side or not-yet-built.
- The **partial-delta streaming default** is uncertain (plumbed, but an internal note disagrees with the live-UI expectation) — confirm before relying on either default.

---

## 20. Further default-off mechanisms and out-of-scope surfaces

Beyond the production pipelines above, the implementation carries several **default-off** mechanisms a full rebuild should be aware of but that are not on any live path:

- **A measurement / A-B research harness** — scaffolding to compare recall strategies offline; distinct from the request-virtualizer and not a production path.
- **Prompt speculation** — predicts the user's likely next prompt and speculatively pre-executes it in a read-only sandboxed fork, injecting the result only if the real prompt matches.
- **A tagged-document rewriter** — a fork that rewrites specially-tagged living documents with newly-learned content.

**Out of scope (named once so the boundary is explicit):** voice input/output; editor / language-server integration and diagnostics; interactive authorization flows; micro-payment rails; telemetry (egress-blocked anyway); rate-limit mocks; settings synchronization, remotely-managed settings, and policy limits (the policy-limit surface is the appended policy block of §3); all terminal-UI rendering; and assorted utilities (notifier, sleep-prevention, record/replay, migrations, native bindings, plugins). These are real but peripheral to the agentic harness this document specifies.

---

*Scope note: every behavior above is specified from an end-to-end read of the live implementation and its measured design rationale. The items in §19 are the only places where observed behavior could not be fully determined from the available sources; everything else is load-bearing and intended to be rebuilt exactly.*
