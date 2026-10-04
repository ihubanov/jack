# conformance/fixtures/tools

Evidence for issue **#4** (`docs/spec/tools/tool-set.md`). Captured by pointing the reference
entrypoint at a **local capture gateway** at `ANTHROPIC_BASE_URL` and running one `-p` turn; the
`POST /v1/messages` body carries the tool-definition array. No reference source read.

| File | What it is |
|---|---|
| `tools.json` | The exact `tools` array (name, description, `input_schema`) — authoritative for the pinned commit |
| `request-shape.json` | Request metadata: endpoint path, top-level keys, model, stream, max_tokens, system block count, tool names |

Issue **#35** (`docs/spec/tools/bash-tool.md`) adds the **Bash tool execution behavior** captured
by running real-gateway turns and reading the transcript:

| File | What it is |
|---|---|
| `bash-tool.json` | Bash input schema + observed behavior: cwd/shell, success `toolUseResult` object, stderr-merged-into-stdout, non-zero-exit error form, and the (partially characterized) directory-containment block |

## Capture instrument

`../../tools/capture_gateway.py` — a minimal Anthropic-Messages gateway that logs each request
body and returns a minimal SSE turn. Re-capture:

```
python3 conformance/tools/capture_gateway.py /tmp/capture &
ANTHROPIC_BASE_URL=http://127.0.0.1:8788 node <reference>/dist/cli.mjs -p hi
# then the body of /tmp/capture/req-*.json -> tools.json
```

Captured against reference commit `77c04285d2e48c3cc1f7aa08d6bd65918097e9d8`.
The tool set reflects the capturing environment's default configuration (plugins/MCP influence it).
