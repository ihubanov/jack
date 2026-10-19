# Spec: vision/document bridge + egress guard

**Area:** `area::bridge` · **Issue:** #92 · **Status:** M7 observation
**Reference under test:** `claude-local` @ `77c0428` (`1.0.0-local+g77c04285d.20261004`; see
`docs/spec/core/cli-surface.md` §8).
**Oracle:** **real-gateway runs through the logging forward-proxy** — the observed CLI is pointed at the
proxy and the requests it actually sends (after each `Read`) are inspected byte-for-byte. No
reference source read.

> Clean-room. The bridges are **send-site behavior**: what the observed CLI does to an image/document
> between `Read` returning and the model API call. Fixtures in `conformance/fixtures/beast/`
> (`document-bridge.json`, `vision-bridge.json`) and `conformance/fixtures/tools/webfetch.json`.

---

## 1. Document bridge — PDF → extracted text (reproduced)

Reading a PDF against a **text-only** model: the observed CLI **extracts the PDF text and injects it
as a sibling TEXT block at the API send site**, so the model receives text — the binary PDF is
never sent to the model.

Observed request, after the `Read` `tool_result` (`beast/document-bridge.json`):

```
tool_result block : {"type":"tool_result","content":"PDF file read: <path> (595 bytes)"}
injected text      : "[Attached PDF — extracted text (the local model cannot read PDF binaries
                      directly):]\n\nJACK DOC PROBE 12345\n\x0c"
```

- The `Read` **tool_result sent to the model** is a short `"<fmt> file read: <path> (<N> bytes)"`
  string — *not* the content.
- A **sibling text block** carries the extracted content behind the banner
  `[Attached PDF — extracted text (the local model cannot read PDF binaries directly):]`.
- The **transcript** `toolUseResult` keeps the binary: `{"type":"pdf","file":{"filePath":…,"base64":<raw pdf>}}`
  — i.e. the document is retained for history but **stripped from the wire**.

**Consequence for Jack:** the document bridge = detection of a document `Read`, extraction to text,
and injection at the send site as a banner-prefixed text block; the binary stays in the transcript.

---

## 2. Vision bridge — image, gated by `BEAST_SAGE_VISION_OFF` (partially reproduced)

The launcher banner states the semantics (`beast/startup-banner.txt`):

> *vision bridge OFF — decided by `BEAST_SAGE_VISION_OFF=1`. Images go to `<model>` as-is; if this
> endpoint refuses images, they are replaced with a 'vision is off' note from then on. To use the
> bridge, unset `BEAST_SAGE_VISION_OFF`.*

**Observed — default (`BEAST_SAGE_VISION_OFF=1`), `beast/vision-bridge.json` run A:** the PNG is sent
to the model **as-is** as a base64 image content block:

```jsonc
// tool_result block sent to the model
[{"type":"image","source":{"type":"base64","data":"<png base64>","media_type":"image/png"}}]
// transcript toolUseResult
{"type":"image","file":{"base64":"<png base64>","type":"image/png","originalSize":78}}
```

The text-only gateway model received the image block but could not interpret it (reported
"blank/white").

**Observed — bridge enabled (`env -u BEAST_SAGE_VISION_OFF`), run B:** the run engaged the **`hunch`**
vision-caption service — `$HOME/.cache/hunch/provision.log` appeared (`provisioning on
127.0.0.1:<base-port> (<model>, ref v1.6.2)` + a git fetch of `github.com/ihubanov/hunch`). It then
failed because the provisioning pointed at the base-URL override.

**Consequence for Jack:** the vision bridge is a **gated strip-and-replace**: with the flag set
(default) images are forwarded raw; unsetting it routes images through a caption service whose
result replaces them at the send site. The **exact strip** is not reproduced here (§4).

---

## 3. Detection & the send-site strip rule (what is pinned)

Both bridges are the **same shape**: `Read` returns a short `"<fmt> file read: <path> (<N> bytes)"`
tool_result, and a **sibling block** is injected/replaced at the API send site based on the media
type and the model's capability. Pinned:

| Input | Default behavior | Where strip happens |
|---|---|---|
| document (PDF) | extracted → **banner-prefixed text block**; binary not sent | send site (after `Read`) |
| image, vision OFF (default) | **forwarded as-is** (`image` base64 block) | none (raw) |
| image, vision ON | routed to `hunch` caption; result replaces the image | send site / bridge |

### 3.1 Exact shapes the model sees

| Block | Type | Exact content |
|---|---|---|
| PDF `Read` tool_result (sent) | `tool_result` | `"PDF file read: <path> (<N> bytes)"` |
| extracted-text sibling | `text` | `"[Attached PDF — extracted text (the local model cannot read PDF binaries directly):]\n\n<extracted>\f"` |
| image `Read`, vision OFF | `image` | `{"type":"image","source":{"type":"base64","data":"<b64>","media_type":"image/png"}}` |
| image `Read`, vision ON | (replaced) | caption text (strip not reproduced — §5) |

Transcript-only (never sent to the model): PDF → `{"type":"pdf","file":{"filePath":…,"base64":…}}`;
image → `{"type":"image","file":{"base64":…,"type":…,"originalSize":…}}`.

**Open questions (explicit — NOT observed, do not infer):** the **rule** by which the observed CLI
decides a document/image is "unreadable by this model" (we see the *effect*, not the decision log);
the full set of media types the document bridge handles; and the image→caption strip when vision is
ON (§5).

---

## 4. Egress guard — denylist at the client, not a wall (reproduced, tools area)

> Consolidated from `docs/spec/tools/webfetch.md` (§2–§5); the egress guard is exercised through the
> `WebFetch` tool.

The observed CLI does **not** refuse *all* egress. It **refuses a denylist** and fetches other hosts
normally. For `anthropic.com` / `statsig` / `sentry`:

```
tool_result: is_error=true, content:
"[local-only] Blocked outbound call to https://anthropic.com/ (purpose: axios:GET).
 This fork refuses to connect to Anthropic/Claude hosts.
 Set CLAUDE_LOCAL_ALLOW_ANTHROPIC=1 to override."
```

- **Block point:** the underlying HTTP client (`axios:GET` in the message) — i.e. the guard sits on
  the **outbound-call site**, not on the model or the tool dispatcher.
- **Override:** `CLAUDE_LOCAL_ALLOW_ANTHROPIC=1`.
- Non-denylisted hosts (e.g. `https://example.com`) return `200` with content — **fetched**, not
  blocked.

**Consequence for Jack:** a "refuse all egress" guard is **wrong** — it diverges on the common case.
The correct posture is **denylist-refuse + fetch-otherwise**, with the observed refusal string and
override env.

---

## 5. Not reproduced / open questions

- **The image → caption strip** (vision ON) — the hunch round-trip is not captured end-to-end (needs
  a working hunch endpoint; it failed at provisioning here). See §2.
- **`hunch` protocol** — the caption service's own API/framing is not captured.
- **Exact denylist match rule** — host vs subdomain vs suffix; the **full** denylist beyond the
  three probed `anthropic.com`/`statsig`/`sentry` (webfetch.md §5).
- **The exact point** where a document/PDF is detected as "unreadable by this model" vs forwarded —
  inferred from the observed strip, not from a captured decision log.

---

## 6. Fixtures

`beast/document-bridge.json` (PDF strip), `beast/vision-bridge.json` (image default + vision-on
engagement), `beast/startup-banner.txt` (the gate), `tools/webfetch.json` (egress denylist).
