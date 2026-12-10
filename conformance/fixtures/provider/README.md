# conformance/fixtures/provider

Evidence for issue **#8** (`docs/spec/provider/wire-format.md`). All of it is **observed** by
placing a logging forward-proxy between the reference and the real local gateway
(`conformance/tools/wire_capture_proxy.py`), then running `-p` turns and recording both
directions byte-for-byte — no reference source was read.

| File | What it is |
|---|---|
| `request-wire.json` | The request endpoint, headers (auth redacted), top-level body keys + field values, system-block shapes |
| `sse-frame-catalog.json` | The SSE event catalog: event names, frame shapes, content-block variants, sequence shapes |
| `sse-text-turn.sse` | Raw SSE body of a plain text turn |
| `sse-tool-turn.sse` | Raw SSE body of a tool-using turn (thinking + tool_use blocks) |
| `sse-cap-inside-thinking.sse` | **Recorded (#313), not a reference capture:** the same gateway/model with the output cap inside the thinking channel — one `thinking` block, no text, `stop_reason=max_tokens`. Recorded by POSTing a Jack-shaped request (`max_tokens: 200`) directly to the gateway; no reference process involved |
| `synthetic-nginx-504.html` | **Synthetic regression fixture, not a capture** (#297): the HTML status-less error page a proxy writes after committing `200`. Pins the parse-path classification. |
| `synthetic-sse-text-mentions-5xx.sse` | **Synthetic regression fixture, not a capture** (#297): a valid text turn whose answer *mentions* `HTTP 500` and `504 Gateway Time-out`. Pins the negative control — nothing in turn content may be retried. |
| `synthetic-openai-markup-in-text.sse` | **Synthetic regression fixture, not a capture** (#398): OpenAI-shaped SSE where a tool call is spelled as **markup in the text channel**, split across two `delta.content` chunks. Pins the recovery — the span becomes a `tool_use` block and no markup survives in text. |
| `synthetic-openai-markup-leak.sse` | **Synthetic regression fixture, not a capture** (#398): the reported leak — a text reply ending in a bare `</parameter>` / `<parameter>` / `</invoke>` tail. Pins the malformed branch — stripped, flagged, dropped with a visible note, retried once. |
| `openai-prompt-cache-shape.response.http` | **Synthetic regression fixture, not a capture** (#661): the OpenAI `usage` shape with a warm prefix — `prompt_tokens_details:{"cached_tokens":…,"created_cache_tokens":0}` inside a `prompt_tokens` that already includes them. The nesting and keys are proven by the captures above (`openai/plain-nonstream` carries `cached_tokens`, `openai/usage-requested` carries both keys at zero); the figures are a live measurement recorded on issue #661, not a byte capture, so this file pins the MAPPING and the no-double-count arithmetic and claims no replay. |

## Instrument

`../../tools/wire_capture_proxy.py <listen_port> <upstream_host> <upstream_port> <outdir>` —
forwards to the real gateway and logs `NNN-request.json` + `NNN-response.http` per exchange.

## Controlled run (for reproduction)

```
python3 conformance/tools/wire_capture_proxy.py 8789 <gateway> 8080 /tmp/wire &
ANTHROPIC_BASE_URL=http://127.0.0.1:8789 CLAUDE_CONFIG_DIR=/tmp/wire/cfg HOME=/tmp/wire/home \
  node <reference>/dist/cli.mjs -p "Reply with exactly the word: ok" --output-format json
# tool turn: -p "Use the Bash tool to run exactly: echo wire-probe…" --permission-mode bypassPermissions
```

Captured against reference commit `77c04285d2e48c3cc1f7aa08d6bd65918097e9d8` (see `reference.lock`).
