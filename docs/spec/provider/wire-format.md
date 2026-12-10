# Spec: Wire format + provider quirks (Anthropic Messages SSE)

**Area:** `area::provider` · **Issue:** #8 · **Status:** M0 observation
**Reference under test:** `claude-local` @ `77c0428` (see `docs/spec/core/cli-surface.md` §8)
**Oracle:** a logging **forward-proxy** between the observed CLI and the real local gateway
(`conformance/tools/wire_capture_proxy.py`) records both directions byte-for-byte — the request
(headers + body) and the raw SSE response stream.

> Clean-room reference material. Every claim cites an **observation** of the running binary; no
> reference source was read. Fixtures in `conformance/fixtures/provider/`.

---

## 1. Endpoint and headers

The model call is a single streaming HTTP request:

| | |
|---|---|
| Method / path | `POST /v1/messages?beta=true` |
| Content-Type | `application/json` |

Headers observed (auth redacted):

| Header | Value (observed) |
|---|---|
| `user-agent` | `claude-cli/1.0.0-local+g77c04285d.20261004 (external, cli)` |
| `anthropic-version` | `2023-06-01` |
| `anthropic-beta` | `interleaved-thinking-2025-05-14,context-management-2025-06-27,prompt-caching-scope-2026-01-05,effort-2025-11-24` |
| `x-app` | `cli` |
| `x-claude-code-session-id` | the session UUID |
| `anthropic-dangerous-direct-browser-access` | `true` |
| `x-stainless-*` | SDK metadata (`lang: js`, `package-version: 0.39.0`, `os`, `arch`, `runtime: node`, `timeout: 600000`, `retry-count: 0`) |
| `authorization` / `x-api-key` | present (redacted) |

**Observation:** fixture `provider/request-wire.json`.

---

## 2. Request body

Top-level keys (order as serialized): `model`, `messages`, `system`, `tools`, `metadata`,
`max_tokens`, `thinking`, `context_management`, `reasoning_effort`, `chat_template_kwargs`,
`output_config`, `stream`.

Field values observed in the capture:

| Field | Value |
|---|---|
| `model` | `nvidia/DeepSeek-V4.1-Flash-NVFP4` (from `ANTHROPIC_MODEL`) |
| `stream` | `true` |
| `max_tokens` | `32000` |
| `thinking` | `{"type":"adaptive"}` |
| `context_management` | `{"edits":[{"type":"clear_thinking_20251015","keep":"all"}]}` |
| `reasoning_effort` | `"high"` |
| `chat_template_kwargs` | `{"reasoning_effort":"low"}` |
| `output_config` | `{"effort":"high"}` |
| `metadata.user_id` | a JSON string `{"device_id":…,"account_uuid":"","session_id":…}` |

**Jack:** the shipped default output cap equals the observed `32000`
(`AgentConfig::DEFAULT_MAX_TOKENS`), so a reasoning model has room for its hidden thinking plus
the answer. A `4096` cap was consumed entirely by thinking (#313 follow-up).

**`system`** is a **list of text blocks** (4 in this capture; lengths 94 / 62 / 11692 / 15249
chars) — not a plain string. **`messages`** is the Anthropic messages array; the first user
message's `content` is itself a **list of text blocks** (3 in this capture).

**`tools`** is the tool-definition array (see `tools/tool-set.md`). Its **count is
environment-dependent** (plugins/MCP change it): 29 with the fleet's plugins present; **27** in
this clean scratch environment.

**Observation:** fixture `provider/request-wire.json`.

---

## 3. Response — Anthropic Messages **SSE**

The response is a Server-Sent Events stream; each frame is `event: <name>` + `data: <json>` +
blank line. Event names are **snake_case**.

| Event | data shape |
|---|---|
| `message_start` | `{type, message:{id, type:"message", role:"assistant", content:[], model, stop_reason:null, stop_sequence:null, usage:{input_tokens, output_tokens}}}` |
| `content_block_start` | `{type, content_block:{…}, index}` |
| `content_block_delta` | `{type, delta:{…}, index}` |
| `content_block_stop` | `{type, index}` |
| `message_delta` | `{type, delta:{stop_reason}, usage:{input_tokens, output_tokens, cache_creation_input_tokens, cache_read_input_tokens}}` |
| `message_stop` | `{type}` |

**Observation:** fixture `provider/sse-frame-catalog.json`.

**The `usage` split (#680).** The two frames state the prompt size two different ways, and the
difference is not cosmetic:

- `message_start.usage.input_tokens` is the **total** prompt.
- `message_delta.usage.input_tokens` is the **uncached remainder**, and the cache counts beside it
  are the rest of the same prompt.

The identity `message_delta.input_tokens + cache_read_input_tokens + cache_creation_input_tokens ==
message_start.input_tokens` holds in every captured fixture — `sse-text-turn.sse` 24290 + 2560 +
0 = 26850, `sse-tool-turn.sse` 108 + 26752 + 0 = 26860, `sse-cap-inside-thinking.sse` 97 + 768 + 0
= 865 — and on the live gateway (91 + 1152 = 1243). Jack reports the **total** as `input_tokens`
with the cache as a breakdown *inside* it, never added to it, so a warm turn's prompt cost is not
double-counted. A reader that took the `message_delta` figure as the prompt size would understate
every cached turn by the cache's whole share.

**Observation:** `provider/sse-text-turn.sse`, `provider/sse-tool-turn.sse`,
`provider/sse-cap-inside-thinking.sse`.

### 3.1 Content-block variants

| Block | `content_block_start` | `content_block_delta` |
|---|---|---|
| text | `{type:"text", text:""}` | `{type:"text_delta", text:"<chunk>"}` |
| thinking | `{type:"thinking", thinking:""}` | `{type:"thinking_delta", thinking:"<chunk>"}` |
| tool_use | `{type:"tool_use", id, name, input:{}}` | `{type:"input_json_delta", partial_json:"<fragment>"}` |

**Observation:** `provider/sse-tool-turn.sse` (thinking deltas + `input_json_delta` fragments
spelling `{"command": "echo wire-probe", "description": "Echo wire-probe"}`).

### 3.2 Tool-call markup in the **text** channel (#398)

A model behind the gateway can spell its tool call in the `text` channel instead of the
structured `tool_use` block — observed on `nvidia/DeepSeek-V4.1-Flash-NVFP4` in the J2 dogfood
lane (2026-10-30), where an assistant text block ended with, verbatim:

```text
kledger </parameter> <parameter name="name">kledger</parameter> </invoke>
```

and, in a well-formed variant, a full wrapper:

```text
<function_calls>
<invoke name="bash"><parameter name="cmd">ls</parameter></invoke>
</function_calls>
```

Text is opaque at the decoder, so without a rule such a span is stored in the transcript as if it
were received input — and on resume is re-read as content, which is the reported defect. **Jack's
contract (its own design; no reference behaviour was observed):**

| Shape in the assembled text block | Jack behaviour |
|---|---|
| a well-formed `<invoke name="…">` with `<parameter name="…">` children (optionally inside a `<function_calls>` wrapper, optionally namespace-prefixed `antml:`, or by the DSML namespace in either bar spelling — `｜DSML｜` or `\|DSML\|`, case-folded, spaces either side allowed) | **parsed into a `tool_use` block** and executed; the span contributes **no** text |
| recognised markup present but unparseable (stray/close tags, a truncated open tag, an `<invoke>` without `name`, a `<parameter>` outside an `<invoke>`) | the markup is **stripped** from the text, the turn is flagged malformed, dropped with a visible note, and retried **once**. An **open** tag with no matching close owns everything after it — a truncated `<invoke>` ends the block, a truncated outer `<parameter>` runs to its close or the block's end — so the span's body is never kept as prose |
| anything else containing `<` or `>` (ordinary prose, unknown tags) | untouched — only the tag vocabulary above is recognised |

The scan runs on the **assembled** block, so a span split across streamed `text_delta` chunks is
seen intact. A fragment is **never** stored as text in any branch.

**Fixtures** (synthetic regression fixtures, not captures):
`provider/synthetic-openai-markup-in-text.sse` (recovered call, split across deltas) and
`provider/synthetic-openai-markup-leak.sse` (the reported tail). Replayed at the
`openai-compat` decoder seam (`openai::tests`) and at the loop seam (`agent::tests`).

---

## 4. Sequence shapes

**Text turn** (fixture `provider/sse-text-turn.sse`):

```
message_start → content_block_start(text,0) → content_block_delta(text_delta)…
→ content_block_stop(0) → message_delta(stop_reason=end_turn) → message_stop
```

**Tool turn** (fixture `provider/sse-tool-turn.sse`):

```
message_start
→ content_block_start(thinking,0) → thinking_delta… → content_block_stop(0)
→ content_block_start(tool_use,1) → input_json_delta… → content_block_stop(1)
→ message_delta(stop_reason=tool_use) → message_stop
```

`index` is **per content block**; thinking and tool_use occupy separate indexes in the same
assistant message.

---

## 5. Provider quirks — what was (and was not) observed

**Observed (this environment):** the gateway streamed the tool call **correctly** — a `tool_use`
content block with `input_json_delta` argument fragments, and `message_delta` with
`stop_reason: "tool_use"`. The turn then executed the tool and continued (2 turns).

**NOT reproduced here:** the plan §3 landmine *"vLLM streaming can return `end_turn` + text with
no `tool_use`, while non-streaming returns the tool call for a byte-identical request (worst on
empty-`{}`-arg tools)."* No such divergence appeared in these two turns. **Consequence for Jack:**
the **provider-quirk adapter layer** (plan §5) is still required by the plan, but its trigger was
not observable in this environment — recorded as **not reproduced**, with the plan cited as the
source of the requirement. A dedicated re-probe (empty-`{}`-arg tool, `--no-stream` comparison)
is the follow-up.

**Not reproduced** (other quirk candidates): "narrate-and-stop" (model describes a tool action
then stops without calling it), and underscore-prefixed shell-function dropping — neither was
exercised here.

---

## 6. Open questions / not reproduced

- **Non-streaming wire** (`stream:false`) — request/response shape not captured; the plan's
  `--no-stream` escape hatch implies a non-stream path exists.
- **The vLLM no-tool-in-stream quirk** — required by the plan; not triggered here (see §5).
- **Error responses** (HTTP 4xx/5xx, SSE `error` events, overloaded/retry) — not observed.
- **`cache_control` / prompt-caching markers** on system/tool blocks — the `prompt-caching-scope`
  beta is requested, but block-level cache markers were not inspected.
- **Exactly which beta headers are essential** vs advisory; and how each maps to request fields
  (`interleaved-thinking`↔`thinking`, `effort`↔`reasoning_effort`/`output_config`).
- **`count_tokens`** endpoint, and any non-`/v1/messages` calls.
- **Provider-quirk matrix across models** — only the one local gateway model was observed.
