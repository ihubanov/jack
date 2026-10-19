# Spec: Peering socket protocol (wire compatibility)

**Area:** `area::peer` · **Issue:** #9 · **Status:** M0 observation
**Reference under test:** `claude-local` @ `77c0428` (see `docs/spec/core/cli-surface.md` §8)
**Oracle:** (a) the observed CLI's own **peering artifacts** (the `sessions/<pid>.json` registry and
the peering export-log, read-only); (b) a **held reference session** whose UDS inbox is probed
with raw JSON frames; (c) a **synthetic peer** the observed CLI is asked to message.

> Clean-room reference material. Every claim cites an **observation** of the running binary; no
> reference source was read. Fixtures in `conformance/fixtures/peer/`.

---

## 1. The peer inbox (transport)

Each session binds a **unix-domain-socket** inbox, named by its **pid**, under a per-uid dir:

```
/tmp/claude-local-<uid>/<pid>.sock        # a claude-local session; mode 0600 (srw-------)
/run/user/1000/cc-socks/<pid>.sock        # an "official" Claude Code session (peer toKind)
```

The path is recorded in the session's registry entry (see §2). A held session keeps the socket
bound for its lifetime; the file disappears when the process exits.

**Observation:** a session held alive via `--input-format stream-json` binds
`/tmp/claude-local-1000/<pid>.sock`; the same sentence `[uds] inbox bound at …` was recorded in
`config-resolution.md` §9. Fixture `peer/registry.json`.

---

## 2. Discovery — the session registry

Peers are described by `<config-home>/sessions/<pid>.json`, one file per session
(see `session/session-store.md` §8). Fields observed:

| Field | Value |
|---|---|
| `pid` | process id (also the socket name) |
| `sessionId` | session UUID |
| `cwd` | working directory |
| `startedAt` | epoch-ms |
| `kind` | `"interactive"` |
| `entrypoint` | `"cli"` |
| `messagingSocketPath` | `/tmp/claude-local-<uid>/<pid>.sock` |
| `name` / `agentId` | present on established-home entries (the session's display name + a 64-hex agent id) |

**Observation:** fixture `peer/registry.json`. **Note:** presence of a registry entry is **not**
liveness — see §4.

---

## 3. The socket protocol (newline-delimited JSON frames)

The inbox speaks **newline-delimited JSON-RPC-ish frames**: one JSON object per `\n`-terminated
line, with a **`type`** discriminator. Observed exchanges (fixture `peer/socket-probe.log`):

| Sent | Received |
|---|---|
| *(on connect)* | *(no greeting — the server sends nothing until asked)* |
| `{"type":"ping"}` | `{"type":"pong"}` |
| `{"type":"unknown-frame"}` | `{"type":"receipt","status":"error","reason":"unrecognised frame"}` |

So: a `ping` health-check, a generic `receipt` frame carrying `status` (`"error"`) + a `reason`,
and an `unrecognised frame` error for any unknown `type`.

**Type enumeration attempt (observed negative):** 22 candidate type names (`message`, `msg`,
`send`, `deliver`, `peer`, `handshake`, `hello`, `announce`, `list`, `list-peers`, `who`,
`whoami`, `identity`, `register`, `peer-message`, `dm`, `direct`, `envelope`, `frame`, `reply`,
`ack`, `identity/announce`) were each sent as `{"type":<name>}`; **every one** returned
`unrecognised frame`. Only `ping` was recognised.

**Not reproduced:** the **message** frame's `type` and body shape — see §6.

---

## 4. The model-facing bus is NOT the raw socket

The `SendMessage` tool and `ListPeers` operate on a **higher-level teammate bus**, not the raw UDS
frames:

- With a **synthetic** peer entry present (a `sessions/999001.json` pointing at a UDS I bound),
  `ListPeers` reported **"no other sessions"** — a registry file alone does not make a live peer.
- `SendMessage` to that name returned
  `{"success":true, "message":"Message sent to <name>'s inbox", "routing":{"sender":"team-lead","target":"@<name>","summary":…,"content":…}}`
  — it routed to a **teammate name (`@<name>`) inbox**, and my UDS peer received **nothing**.

Where `@<name>` lands: a **file-based team inbox** at
`<config-home>/teams/<team>/inboxes/<name>.json` (observed `teams/default/inboxes/fake-peer.json`),
a **JSON array** of message objects appended on send:

```json
[ { "from": "team-lead", "text": "hello-from-ref", "summary": "hello-from-ref",
    "timestamp": "2026-10-04T08:39:43.633Z", "read": false } ]
```

(The sender defaults to `team-lead` when the sending session has no `--name`.)

**Observation:** fixtures `peer/sendmessage-routing.json`, `peer/team-inbox.json`,
`peer/registry.json`.
**Consequence for Jack:** `SendMessage` is an **agent/teammate-inbox** mechanism (the `jack-agents`
layer, plan §5) — a **file-based inbox**, distinct from the **raw peering transport** (§1–§3, and
its export to *other* sessions via the export-log, §5). The plan groups them (`jack-peer` +
`jack-agents`); they are different layers.

---

## 5. Peering export-log (the message model)

An established config home keeps `<config-home>/peering/export-log.jsonl` — one JSON object per
**exported** peer message (fixture `peer/export-log-shape.json`):

| Field | Meaning (observed) |
|---|---|
| `from` | sender session name (e.g. `KAIv2-t8`) |
| `to` | recipient **socket path** (e.g. `/run/user/1000/cc-socks/304198.sock`) |
| `toKind` | `"official"` (only value observed) |
| `preview` | truncated message text (with a provenance banner appended to peer messages) |
| `digest` | 64-hex (sha-256-length) content digest |
| `bytes` | byte size |
| `redactions` | array (secret-redaction markers; empty in the sample) |
| `at` | epoch-ms |
| `cwd` | sender cwd |

Also present: `<config-home>/peer-inbox/<name>/` directories — the teammate-inbox storage (§4).

**Observation:** read-only inspection of `peering/export-log.jsonl` (659 lines) +
`peer-inbox/`.

---

## 6. Open questions / not reproduced

- **The message frame** (`type` + body) — **now observed** (sender side): see
  `docs/spec/peer/peer-message-frame.md`. The wire frame is
  `{"type":"message","from":…,"text":…,"replyTo":"uds:…","senderBypasses":true}` (type `message`;
  it is rejected as `unrecognised frame` only when the envelope is incomplete). Not reproduced here.
- **Handshake / identity exchange** at connection — **none observed** (the server is silent on
  connect); confirmed on the message path (`peer-message-frame.md` §4).
- **How a live peer is discovered** — a registry entry whose pid is not a running process is
  **pruned**; `ListPeers` returns live peers with their `uds:<path>` address (`peer-message-frame.md` §1).
- **`toKind` values** beyond `"official"`; the **digest algorithm**; **redaction rules**.
- **Delivery semantics** over the socket: a delivered message is acked
  `{"type":"receipt","status":"delivered","reason":"default"}` (`peer-message-frame.md` §3).
- **herdr stream** (`herdr-agent-stream/1`) is a **separate** pane protocol — issue #10, not here.
