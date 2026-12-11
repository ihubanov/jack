# Record: provider quirks — probe log

**Area:** `area::provider` · **Issue:** #36 (spike) · **Status:** M1-prep observation
**Reference under test:** `claude-local` @ `77c0428` (see `docs/spec/core/cli-surface.md` §8)
**Oracle:** a **direct probe of the local gateway** (`ANTHROPIC_BASE_URL`) — NOT via the observed CLI
CLI — sending a byte-identical Anthropic Messages request twice and comparing the transports.

> This page is a **dated probe record** for the plan-§3 provider landmines. Each entry states the
> quirk, the probe, and the honest outcome (reproduced / not reproduced). No reference source was
> read. Fixture: `conformance/fixtures/provider/quirk-no-tool-use-in-stream.json`.

---

## 2026-10-04 — vLLM "no tool_use in stream"

**Quirk (plan §3):** *"vLLM streaming can return `end_turn` + text with **no `tool_use`**, while
non-streaming returns the tool call for a byte-identical request (worst on empty-`{}`-arg tools)."*

**Probe:** one request body — model `nvidia/DeepSeek-V4.1-Flash-NVFP4`, system *"call the `noop`
tool and nothing else"*, user *"go"*, one tool **`noop` with an empty `{}` input schema** — sent
once `stream:true` and once `stream:false` to `ANTHROPIC_BASE_URL`, then compared.

**Outcome:**

| Transport | Result |
|---|---|
| `stream:true` | **has `tool_use` block**; `message_delta.stop_reason = "tool_use"` |
| `stream:false` | content blocks `[thinking, tool_use]`; `stop_reason = "tool_use"` |

**Verdict: NOT REPRODUCED.** Both transports returned the tool call for the empty-`{}` tool; **no
divergence** was observed. The quirk is **not reproducible in this environment/model on 2026-10-04**.

**Consequence for Jack.** The provider-quirk adapter (`Quirks::no_stream_toolcalls` + jack-core's
#24 non-stream retry / `StreamedToolCallLost` stop) remains a **defensive backstop sourced from the
plan**, not from an observed reference behavior here. It is harmless and cheap; it must **not** be
presented as reproducing an observed reference behavior. If the gateway/model changes, re-run this
probe — a reproduced case becomes a real fixture and a real bug to handle.

---

## Other plan §3 landmines — open

- **"Narrate-and-stop"** (the model describes a tool action then stops without calling it) — not
  exercised here.
- **Underscore-prefixed shell functions dropped in some snapshot paths** (bash tool) — not exercised.
