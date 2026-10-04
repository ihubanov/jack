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

## Instrument

`../../tools/wire_capture_proxy.py <listen_port> <upstream_host> <upstream_port> <outdir>` —
forwards to the real gateway and logs `NNN-request.json` + `NNN-response.http` per exchange.

## Controlled run (for reproduction)

```
python3 conformance/tools/wire_capture_proxy.py 8789 172.30.40.9 9510 /tmp/wire &
ANTHROPIC_BASE_URL=http://127.0.0.1:8789 CLAUDE_CONFIG_DIR=/tmp/wire/cfg HOME=/tmp/wire/home \
  node <reference>/dist/cli.mjs -p "Reply with exactly the word: ok" --output-format json
# tool turn: -p "Use the Bash tool to run exactly: echo wire-probe…" --permission-mode bypassPermissions
```

Captured against reference commit `77c04285d2e48c3cc1f7aa08d6bd65918097e9d8` (see `reference.lock`).
