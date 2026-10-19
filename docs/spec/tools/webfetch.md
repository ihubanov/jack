# Spec: WebFetch tool — egress behavior (local-only fork)

**Area:** `area::tools` · **Issue:** #42 (feeds) · **Status:** M2 observation
**Reference under test:** `claude-local` @ `77c0428`
**Oracle:** real-gateway runs, reading the transcript's `tool_use` / `tool_result` /
record-level `toolUseResult`. No reference source read. Fixture: `tools/webfetch.json`.

> ⚠️ **Corrects a common assumption.** The observed CLI does **not** refuse *all* network egress. It
> **refuses a denylist** (`anthropic.com` / `statsig` / `sentry`) and **fetches other hosts
> normally**. Observed directly: `https://example.com` returned `200 OK` with page content.

---

## 1. Input

`WebFetch` input (from `tools.json`): `url` (required), `prompt` (required).

---

## 2. Denylisted hosts → refused (byte-exact)

For `https://anthropic.com`, `https://statsig.com`, `https://sentry.io`:

```jsonc
// tool_result: is_error=true, content:
"[local-only] Blocked outbound call to https://anthropic.com/ (purpose: axios:GET). This fork refuses to connect to Anthropic/Claude hosts. Set CLAUDE_LOCAL_ALLOW_ANTHROPIC=1 to override."
// toolUseResult (string):
"Error: [local-only] Blocked outbound call to https://anthropic.com/ (purpose: axios:GET). This fork refuses to connect to Anthropic/Claude hosts. Set CLAUDE_LOCAL_ALLOW_ANTHROPIC=1 to override."
```

**Observations:**
- The **same wording** is emitted for `statsig.com` and `sentry.io` — the message *says* "Anthropic/Claude
  hosts" even for non-Anthropic hosts in the denylist (the URL in the message reflects the requested host).
- The message names an **override env var**: `CLAUDE_LOCAL_ALLOW_ANTHROPIC=1`.
- The `(purpose: axios:GET)` token reflects the underlying client call.

---

## 3. Non-denylisted hosts → **fetched**

For `https://example.com`:

```jsonc
// tool_result: is_error absent/false, content = the model-facing summary, e.g.:
"The page is an \"Example Domain\" placeholder with inline CSS and a short paragraph. …"
// record toolUseResult (object):
{"bytes": 577, "code": 200, "codeText": "OK", "result": "<the same summary>"}
```

So `toolUseResult` for a successful fetch = `{bytes, code, codeText, result}`; the `tool_result.content`
is the (model-oriented) summary text, and `result` on `toolUseResult` mirrors it.

---

## 4. Summary (what a Jack WebFetch must reproduce)

| Host class | Outcome | Shape |
|---|---|---|
| `anthropic.com` / `statsig` / `sentry` (denylist) | **refused**, `is_error:true` | `"[local-only] Blocked outbound call to <url> (purpose: axios:GET). This fork refuses to connect to Anthropic/Claude hosts. Set CLAUDE_LOCAL_ALLOW_ANTHROPIC=1 to override."` |
| other hosts | **fetched** | `toolUseResult {bytes, code, codeText, result}` |

**Consequence for Jack:** a "refuse all egress" WebFetch is **wrong** — it diverges on the common
case. The correct posture is **denylist-refuse + fetch-otherwise**, with the observed refusal string.

---

## 5. Not reproduced / open questions

- **Exact denylist match rule** — host vs subdomain vs suffix; whether other telemetry hosts are
  blocked; the **full** denylist beyond the three probed.
- **`CLAUDE_LOCAL_ALLOW_ANTHROPIC=1`** actually lifting the refusal (not exercised).
- **Redirects** from an allowed host to a denylisted one.
- **Malformed-URL** refusal string; **non-2xx** (`{code}`≠200) shape; **timeout**; `robots`/cache TTL.
- **`prompt`** → `result` summarization (a model step; whether it calls the model is not observed).
- **HTTPS-only?**; non-HTTP schemes.
