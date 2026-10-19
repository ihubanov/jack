# Spec: Egress guard — client-level denylist refusal (observed)

**Area:** `area::sandbox` · **Issue:** #95 (feeds the M7 gate #90)
**Reference under test:** `claude-local` @ `77c0428` (see `docs/spec/core/cli-surface.md` §8)
**Companion:** `docs/spec/tools/webfetch.md` (#42) pinned the *WebFetch-tool* case; this page pins
the **shared HTTP-client-level guard** beneath it.

> Clean-room reference material. Every claim cites an **observation** of the running binary; no
> reference source was read. Fixtures in `conformance/fixtures/egress/`.

**Oracle:** run the observed CLI with its **provider** base URL pointed at a denylisted host and at an
allowed host, and read the refusal messages. No reference source read.

---

## 1. The guard is client-level (below any tool)

Pointing the observed CLI's **model** client at a denylisted host (`ANTHROPIC_BASE_URL=https://anthropic.com`)
is refused the same way WebFetch is — proving the block sits at the **HTTP client**, not inside the
WebFetch tool:

```
[local-only] Blocked egress https://anthropic.com (apiPreconnect:HEAD)
...
API Error: [local-only] Blocked outbound call to https://anthropic.com (purpose: inference:anthropic-sdk-client). This fork refuses to connect to Anthropic/Claude hosts. Set CLAUDE_LOCAL_ALLOW_ANTHROPIC=1 to override.
```

So the guard fires on the **inference / model** call, the **startup preconnect**, and **WebFetch**
alike. It carries a **`purpose`/call-site tag** identifying the caller.

**Observation:** fixtures `egress/provider-denylisted.log`, `egress/guard.json`.

---

## 2. It is a *denylist* (refuse-named + fetch-otherwise)

Pointing the provider at an **allowed** host (`ANTHROPIC_BASE_URL=https://example.com`) is **not**
refused — the call actually connects (observed: HTTP `405` with the Example Domain HTML). This is
the same posture `webfetch.md` §3 pinned for the tool: a **denylist** (`anthropic.com` / `statsig` /
`sentry`), not a blanket egress block.

**Observation:** fixture `egress/provider-allowed.log`.

---

## 3. Refusal shapes and purpose tags

Two shapes, both prefixed `[local-only]`:

| Shape | Form | Observed tag |
|---|---|---|
| **Long** (per request) | `[local-only] Blocked outbound call to <url> (purpose: <tag>). This fork refuses to connect to Anthropic/Claude hosts. Set CLAUDE_LOCAL_ALLOW_ANTHROPIC=1 to override.` | `axios:GET` (WebFetch), `inference:anthropic-sdk-client` (model client) |
| **Short** (preconnect) | `[local-only] Blocked egress <url> (<tag>)` | `apiPreconnect:HEAD` |

The long-form sentence is **identical** across call sites — only the `<tag>` differs; the tag is
`<client>:<METHOD-or-phase>`.

**Observation:** fixtures `egress/guard.json` (`known_purpose_tags`), `egress/provider-denylisted.log`.

---

## 4. What is NOT reproduced (do not infer)

- **The denylist's exact match rule** (host vs subdomain vs suffix) and the **full** member set —
  `webfetch.md` §5 lists this open; not re-established here.
- **Every call site** that routes through the guard — only `axios:GET`, `inference:anthropic-sdk-client`,
  and `apiPreconnect:HEAD` were observed. Other clients (MCP HTTP? telemetry?) were not exercised.
- **`CLAUDE_LOCAL_ALLOW_ANTHROPIC=1` actually lifting** the refusal — named in the message, not exercised.
- **Redirect-from-allowed-to-denylisted**, timeouts, non-2xx shapes beyond the observed `405`.

---

## 5. Consequence for Jack (#95)

A `jack` egress guard must be **client-level**: a shared HTTP-client wrapper that, before any
outbound call, refuses a **denylist** (`anthropic.com`/`statsig`/`sentry`) with the **byte-exact**
long-form string (a `purpose=<client>:<method>` tag per call site), emits the short preconnect form,
and **allows other hosts**. It must be **shared** by the model client and the tools — a tool-only
guard (jack-tui's #42 already covers WebFetch) is insufficient, and a blanket netnamespace deny
(`docs/spec/sandbox/escape-proof.md` §6, the Bash-child sandbox) is a **different** mechanism.

**This is exactly what the M7 gate (#90) check 1 and 4 assert**: anthropic.com is blocked *and*
SAGE recall/record still works while it is.
