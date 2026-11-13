# Spec: MCP sampling — answering `sampling/createMessage` on Jack's own model

**Area:** `area::mcp` · **Issue:** #561 · **Status:** implemented (Jack design, not an observation)
**Protocol revision:** `2025-11-25` (`jack_mcp::PROTOCOL_VERSION`)
**Contract:** `crates/jack-mcp/src/sampling.rs` · **Host:** `crates/jack-cli/src/sampling_host.rs`
**Router:** `crates/jack-mcp/src/stdio.rs` (`answer_request`)

> Clean-room. The reference client was **never observed** answering a `sampling/createMessage`:
> the probe server only exercised the client→server direction, and §7 of
> `docs/spec/mcp/mcp-client.md` records that exchange as *not established*. Everything below is
> therefore either (a) the published MCP specification at `2025-11-25`, or (b) **Jack design**,
> labelled as such. No row here claims an observation it did not make.

---

## 1. Why this exists

A server sometimes needs a model it does not have. Squire solves image-grid captchas by sending
each grid to a vision model, but Jack never sets Squire's environment, so Squire has no vision
endpoint to talk to. The MCP answer to that is **sampling**: the server asks the *client* to run a
model call on its behalf, and the client — which is the one holding a configured model and the
operator's credentials — answers.

Before #561 Jack was a **caller only**. The stdio reader routed frames with an `id` it recognised
to the waiting caller and dropped everything else, so a server→client request arrived with an id
nobody had registered, was silently discarded, and the server waited forever. A hang is the worst
possible failure here: the server cannot distinguish it from a slow model.

## 2. What Jack advertises

`initialize` now advertises `sampling` beside `roots` and `elicitation`:

```json
"capabilities": { "roots": {}, "elicitation": {}, "sampling": {} }
```

The `roots`/`elicitation` keys and the `protocolVersion` are the captured observation
(`conformance/fixtures/mcp/handshake.json`). **`sampling` is Jack's own addition** — the observed
reference client did not advertise it, so there is no capture to match and this page does not
pretend otherwise. The fixture is a capture of the other product's request and is **not** edited.

It is advertised **unconditionally**, even for a transport spawned with no handler installed (a
test probe, or a build without `live-transport`). Advertising is what tells a server it MAY ask;
capability that appeared and disappeared with transport wiring would be cached by a server across
the whole session and produce a stampede of requests it was told would work. A server that asks a
handler-less transport gets a specific error naming that cause (§5) rather than a hang.

## 3. The inbound-request router

The stdio reader now classifies every frame instead of assuming it is a response:

| `method` | `id` | What it is | Action |
|---|---|---|---|
| absent | present | a response to one of **our** requests | route to the waiting caller; an unknown id is dropped (the caller already abandoned it) |
| present | present | a **request from the server** | dispatch, answer on this transport |
| present | absent | a notification | ignored — the other §7 cases stay unestablished |
| absent | absent | malformed | ignored, not fatal |

**`sampling/createMessage` is the only method Jack serves.** Anything else answers JSON-RPC
`-32601` with a message naming the method, so a server asking for `roots/list` or
`elicitation/create` learns Jack does not serve it instead of waiting.

**Design constraints the router respects** (Jack design, not observed):

- **Dispatch is a separate task on the transport's own runtime**, never inline in the read loop. A
  model call takes seconds; the same connection must keep correlating the tool-call responses that
  are already in flight while the server waits.
- **The answer goes back through the same single writer** as every other frame, so there is one
  writer per transport and no interleaving.
- The handler runs on tokio's **blocking pool** (`spawn_blocking`). It performs a synchronous
  provider call — both shipped decoders answer `Poll::Ready` from an already-open reader — and it
  must never `block_on`, because the transport already owns a runtime (#392) and nesting one
  inside it panics.

## 4. Who answers, and why `jack-mcp` cannot

`jack-mcp` depends only on `jack-tools`, serde, tokio and thiserror. Giving it a `jack-provider`
edge would invert the layering and risk a cycle, so it defines the **seam** and the **wire shapes**
and nothing else. The precedent is the tool-side judge (`JudgeTransport` in `jack-dynmem`): a trait
in the low crate, implemented by whoever holds the model.

- **Trait:** `jack_mcp::SamplingHandler::sample(&self, SamplingRequest) -> Result<SamplingResult, SamplingError>`.
- **Installation:** `jack_mcp::install(Arc<dyn SamplingHandler>)` — a process-wide `OnceLock`,
  mirroring the debug-sink seam one crate over. **First wins and never fatal**: a second install is
  a no-op, and no install at all is a normal state.
- **Resolution:** a transport resolves its handler **once, at spawn**
  (`StdioTransport::spawn` → `sampling::installed()`), and `spawn_with_handler` allows an explicit
  one. Because it is resolved at spawn, the session installs **before any server connects** — in
  both entry paths (`turn::prepare` and the interactive runner) — or a server connected earlier
  could never ask.
- **Implementation:** `jack-cli::sampling_host::ProviderSamplingHandler`, which owns the session's
  provider `Arc`, the resolved model, the budget and the `--debug` sink.

## 5. What the client decides, in order

The order matters: a refusal must not spend the session's allowance, and it must say **why**.

1. **A URL-only image is refused before any model is involved.** Jack will not fetch a third-party
   host from inside its adapter — that is egress the operator never approved, and a server could
   use it to probe the network on Jack's behalf. Only inline base64 images are carried.
2. **The vision gate** (§6). Runs *before* the budget is charged.
3. **The budget** (§7).
4. **The call:** one non-streaming provider turn on the session's own adapter and model.
5. **One `--debug` line**, whether it answered or failed (§8).

Refusals are `SamplingError::Refused` and fail the request with a specific message the server can
read; a failed model call is `SamplingError::Failed`. Both map to a JSON-RPC `error` on the
server's own `id`, so the server is never left waiting — including when the handler panics, which
is reported rather than swallowed.

## 6. The vision probe — `jack_mcp::vision_support`

**The issue's instruction to "use the per-model vision probe from #555" names something that did
not exist when this work started.** A search of this branch *and* `origin/main` for
`vision_probe`/`supports_vision`/`sees_images` returned nothing, and both #555 MRs were drafts
that defined no probe. So #561 ships the probe itself rather than claiming a dependency it does
not have.

`docs/spec/tools/websearch.md` §10.3 rule 1 forbids answering "can the configured model see
images?" from a hardcoded name list: a model table rots the moment the operator repoints the
gateway, and it can silently claim a capability that is not there. **There is no name table.**
`vision_support_with(model, override_value, key, probe)` resolves, in order:

| Order | Input | Result |
|---|---|---|
| 1 | `JACK_SAMPLING_VISION` = `yes`/`images`/`true`/`on` | `Images` |
| 2 | `JACK_SAMPLING_VISION` = `no`/`text`/`false`/`off` | `TextOnly` |
| 3 | no model configured | `Unknown(why)` |
| 4 | otherwise | the probe's answer: `Images`, `TextOnly`, or `Unknown(why)` |

**An unrecognised override value is never read as "yes"** — `auto`, empty and garbage all fall
through to the probe.

The shipped probe is `jack_cli::sampling_host::RedSquareProbe`: **one** image-only request
carrying a solid red square, plus a no-image control, cached per `(model, endpoint)` so it is
resolved once per session rather than once per captcha round. The control is the point — a model
that reads the word "colour" out of the text and answers anyway is scored as *not* seeing images,
so a blind model cannot pass by guessing. It needs room to answer: at a small `max_tokens` a
reasoning model spends the allowance in its scratchpad and returns null content, so the probe asks
for its own budget instead of inheriting a tight one.

**A failed probe is never read as "yes".** No provider, a network failure, or an unreadable answer
all produce `Unknown`, and `Unknown` refuses the request — the same fail-closed rule as a measured
`TextOnly`.

**What each answer does:**

- `Images` — image blocks are forwarded to the model as real image blocks.
- `TextOnly` — an image-bearing request is **refused**, naming that the model is text-only.
- `Unknown` — **refused**, naming that ability is not established and pointing at
  `JACK_SAMPLING_VISION`.

An image is **never dropped and never silently downgraded to text**. A captcha grid answered blind
is a wrong answer the server cannot detect, which is worse than a refusal it can fall back on.

## 7. Budget

`JACK_SAMPLING_BUDGET` is the session cap on **answered** requests; default
`DEFAULT_SAMPLING_BUDGET = 200`. A count, not a token total, because a sampling answer's cost is
`max_tokens`-bounded and a count is what an operator can reason about.

- An unreadable value (`abc`, `-3`) and an explicit `0` both fall back to the default: "the limit
  did not parse" must never mean "no limit", and a zero cap would silently disable sampling.
- The budget is charged for every answer **actually attempted**, so a request that then fails on
  the wire still spends it — the request did reach the model.
- A spent budget **refuses** rather than silently continuing, because a server in a retry loop can
  otherwise bill a model indefinitely.
- The server's `maxTokens` is honoured only up to `MAX_SAMPLING_TOKENS = 4096`; absent, it defaults
  to `DEFAULT_SAMPLING_TOKENS = 256`. A server must not be able to talk the client into a large
  generation on the operator's account.

## 8. Logging

One `--debug` line per request through `jack_provider::debug::log` (the session's
`<config-home>/debug/jack-<pid>.txt`): the running count, the image count, the model, the stop
reason and the answer's character count — or the failure.

**The line carries no prompt text and no image bytes.** The debug file is readable by anyone with
the account, and a captcha screenshot is a credential-shaped artifact.

## 9. What is NOT honoured

`modelPreferences`, `stopSequences`, `temperature` and `metadata` are parsed but **not applied**.

`modelPreferences` is the significant one: it is the server's *hint* about which model it wants,
and Jack answers on **the operator's configured model, always**. The operator pays for the session,
and a server choosing its own model is a cost and a trust decision the operator never made.
Likewise no tools are offered on a sampling turn: the contract does not grant a server the ability
to drive Jack's tool set, and volunteering it would be a privilege escalation.

## 10. Non-coverage

- **The live captcha-grid run is unverified.** The issue's done-bar is a real Squire captcha solved
  through Jack's sampling path. That needs a live captcha and a live Squire, so this page records
  the contract and its unit coverage, not a solved grid. Squire's client-side fallback is Squire's
  side of the change.
- **Sampling over SSE/HTTP transports** — the router lives in the stdio transport, which is the one
  Squire uses. The remote transports are unchanged.
- **`roots/list` and `elicitation/create`** are answered `-32601`, not implemented.
- **The probe is one image and one control.** It does not establish everything a vision endpoint
  might support (multiple images, unusual MIME types, non-base64 sources); those remain
  unestablished rather than assumed.
