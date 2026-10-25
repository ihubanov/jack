# Spec: System prompt / identity block

**Area:** `area::core` (with `area::session`) · **Issue:** #129 · **Status:** M8 fix
**Reference under test:** `claude-local` @ `77c0428` (see `docs/spec/core/cli-surface.md` §8)
**Oracle:** `conformance/tools/capture_gateway.py` — a minimal Anthropic-Messages capture gateway.
Pointing a client's `ANTHROPIC_BASE_URL` at it records the exact request body it sends (the
`system` block included) and returns a minimal SSE turn so the client completes.

> Clean-room reference material. Every claim cites an **observation** of the running binary; no
> reference source was read. Fixtures in `conformance/fixtures/provider/`.

---

## 1. What the observed CLI sends

The observed CLI sends a **non-empty `system`** on every turn: a **list of text blocks** — 4 in the
captured environment. The blocks are, in order:

| # | shape | content (observed) |
|---|---|---|
| 0 | `text`, 100 chars | a billing/attribution header (`x-anthropic-billing-header: …`) |
| 1 | `text`, 62 chars | the **identity** line — `"You are a Claude agent, built on Anthropic's Claude Agent SDK."` |
| 2 | `text`, 11692 chars, `cache_control: {type: ephemeral, scope: global}` | the main system prompt |
| 3 | `text`, 24826 chars | session-specific guidance |

**Observation:** re-captured 2026-10-12 by running the observed CLI with
`ANTHROPIC_BASE_URL=http://127.0.0.1:8788` against `capture_gateway.py`; block shapes corroborated
by fixture `provider/request-wire.json` (`system_block_count: 4`, lengths 94 / 62 / 11692 / 15249).

The identity is a **block of its own** (block 1); the model is told *who it is* before the
behavioural prompt.

---

## 2. What Jack sends

Jack sends a **non-null `system` block naming Jack**, on every turn.

* **Content** — the constant `jack_core::JACK_SYSTEM_PROMPT`:

  > You are Jack — a local-first coding agent with your own design, living in the terminal.
  >
  > Your long-term memory is your built-in SAGE brain: recall, remember, reflect, and a kanban of
  > open work. Within a session you also carry dynamic memory that keeps the task and its facts
  > current, and a hunch judge that weighs what matters now. You run on the user's own models,
  > reached through their own gateway, on their own machine.
  >
  > This is the authoritative description of what you are and how you work: when someone asks,
  > answer from it.
  >
  > You work on real codebases with real tools: you read files, run commands, and change things
  > that matter. Talk like a colleague, not a manual. Be direct, show your work, and say so when
  > you're unsure rather than guessing confidently.

  **Rewritten by #146.** The first version of this constant (#129) named the vendors in a negation
  — *"You are not Claude and you are not made by Anthropic"* — which put two vendor traces into
  the one string Jack sends every turn, and recited internal project vocabulary ("clean-room,
  from-scratch") that tells a model nothing about how to behave. #146 replaces it
  with a positive statement of who Jack is and how it works: **no vendor names, no negations, no
  project history**. A negative instruction keeps the negated entity in context and models latch
  onto the named thing rather than dropping it — see §5.

  **Extended by #312 (operator requirement, 2026-10-25).** The one-line "jack of all trades"
  opener said nothing about what Jack *is*, so a model asked "what are you?" filled the gap from
  its surroundings — help text that advertised compatibility no-ops, and a launcher environment
  full of vendor-named variables — and described Jack as a reimplementation of another CLI. The
  constant now opens with a positive self-description: local-first with its own design, its
  long-term memory is the built-in SAGE brain (recall, remember, reflect, kanban), dynamic
  per-session memory, the hunch judge, and the user's own models — and the text itself is named
  the authoritative answer. The same paragraph ships as the `self_description` section
  immediately after the §2.1 identity line in the assembled prompt
  (`crates/jack-core/src/prompt.rs`, `Side::Static`, above the cache boundary).

* **Where it is set** — `AgentConfig::default().system` is `Some(JACK_SYSTEM_PROMPT)`, so every
  agent the CLI builds (the `-p` turn and the interactive session both use `..Default::default()`)
  carries it. Setting `system: None` sends no block; `Some(..)` overrides it.

* **Wire shape** — the `anthropic-wire` adapter encodes the string as a **one-element list of text
  blocks**, matching the observed CLI's `system` shape (§1):

  ```json
  "system": [ { "type": "text", "text": "You are Jack — a local-first coding agent …" } ]
  ```

  **Observation:** fixture `provider/129-jack-system.json` — the request body captured from a Jack
  `-p` turn through `capture_gateway.py`.

---

## 3. The defect this fixes

Before this change Jack sent **no `system` block at all**. Asked who it was, it answered
*"I'm Claude Code, a command-line AI assistant made by Anthropic …"*.

That sentence is **the model's default, not a string in Jack**: a bare `curl` to the same gateway
with no system prompt reproduces it. The defect is the **vacuum** — Jack shipped no identity and
inherited whatever the upstream model believed it was. (Searching the tree for the sentence finds
nothing; that is expected and is not evidence of absence.)

**Observation:** the pre-fix request body (no `system` key) is kept as the negative-control
fixture `provider/129-jack-no-system.json`.

---

## 4. Gate

* The assertion (`conformance/gates/system-prompt/`): the captured body carries a non-null
  `system` block whose text names Jack.
* It **passes** on `provider/129-jack-system.json` (the post-fix capture).
* The **negative control** `provider/129-jack-no-system.json` (today's pre-fix capture) must make
  the same assertion **FAIL** — proving it distinguishes.
* The in-crate test `crates/jack-core/tests/system_prompt.rs` exercises the real encode path and
  carries the same negative control.

---

## 5. Non-coverage

Jack controls what it **sends**. It cannot guarantee what any given model replies. This gate
proves the system block leaves Jack; it does **not** prove a model honours it. Do not claim
"Jack no longer says it is Claude" on the strength of this gate — the honest claim is "Jack now
sends an identity, and here is the wire capture".

---

## 6. Not reproduced / open questions

* **Override surface — semantics not matched.** The observed CLI exposes `--system-prompt` and
  `--append-system-prompt` (`docs/spec/core/cli-surface.md` §3). **Jack now ships both** (#163); the
  former "does not implement either flag" claim is stale. The two flags differ in how they compose
  with the assembler (`jack_core::prompt::assemble`):
  * `--system-prompt` **replaces** the assembled prompt — it is pinned verbatim and the conditional
    sections do not survive (#155 S1).
  * `--append-system-prompt` is applied **after** assembly, so the conditional sections the
    assembler emits (e.g. the `# Environment` model-identity trailer, P-13) are preserved and the
    appended text lands after them (#249).
  What remains **not reproduced**: how the observed CLI itself composes these flags — whether it
  appends below its own conditional sections, and whether it pins them the same way. Only the
  *presence* of the flags is observed, not their composition.
* **Block count.** The observed CLI sends **4** system blocks (billing header + identity + prompt +
  session guidance) with `cache_control`; Jack sends **1** and emits no `cache_control`. Whether
  Jack should adopt the multi-block structure is not decided here.
* **Not established:** whether any specific model reply changes. The gate is about the request.
