# Spec: Peer message frame — the sender side (observed)

**Area:** `area::peer` · **Issues:** #83 (peer spec), #85 (jack-peer impl)
**Reference under test:** `claude-local` @ `77c0428` (see `docs/spec/core/cli-surface.md` §8)
**Companion:** `docs/spec/peer/peering.md` (#9) — transport, registry, `ping`, teammate inbox.
This page **resolves the open item** `peering.md` §6 / `peering-socket.json` left as
*not-reproduced*: the **message** frame's `type` and body.

> Clean-room reference material. Every claim cites an **observation** of the running binary;
> no reference source was read. Fixtures: `conformance/fixtures/peer/`.

**Oracle:** two **live** reference sessions (A = sender, B = target) sharing one
`CLAUDE_CONFIG_DIR`, with a `socat -v` UNIX-socket relay moved in front of B's inbox so the
exact bytes A writes are logged. A fake registry entry alone is **insufficient** — the
observed CLI prunes dead-pid registrations and `ListPeers` reports no live peer (§1), so the
capture needs two real processes.

---

## 1. Discovery and addressing

With a second live session present, `ListPeers` returns it and **the address to use**:

```
1 session(s). Address one with SendMessage using its address field.
  <name>  ->  send to: uds:/tmp/claude-local-1000/<pid>.sock  <cwd>
```

- The deliverable address is the **`uds:<socket-path>`** form (the recipient's inbox path
  from `sessions/<pid>.json`).
- A **bare name** is *not* the wire address: `SendMessage` to `"<name>"` routes to that
  session's **file teammate inbox** (`teams/<team>/inboxes/<name>.json`, `peering.md` §4) and
  writes **nothing** to the socket. Only `to: "uds:<path>"` reaches the socket.
- **Liveness is PID-based.** A registry entry is listed iff its `pid` **is a running process**.
  Isolated with two synthetic entries at once: a *running* pid with **no** socket was listed; a
  *dead* pid with a **live** socket (a listener answering `ping`) was **not** listed, and the
  listener received **no** connection. So a live socket without a running pid is not a peer, and
  discovery does **not** ping/connect the socket to decide liveness. (A dead-pid entry is also
  pruned from the registry dir.)

**Observation:** fixtures `peer/message-frame.json` (`addressing`), `peer/liveness.json` /
`peer/liveness.log` (the PID-vs-socket isolation), plus §3–§4 of `peering.md`.

---

## 2. The message frame

A peer message on the wire is one newline-terminated JSON object with `type: "message"`:

```json
{"type":"message","from":"peerC-yj","text":"HELLO-FROM-A-PROBE","replyTo":"uds:/tmp/claude-local-1000/1129353.sock","senderBypasses":true}
```

| Field | Value (observed) |
|---|---|
| `type` | `"message"` |
| `from` | sender **session name** — derived from the sender's **cwd basename + a 2-char suffix** when the session has no `--name` (observed `peerC-yj` for cwd `/tmp/peerC`) |
| `text` | the message body |
| `replyTo` | `uds:<sender socket path>` — where a reply should be addressed |
| `senderBypasses` | boolean (observed `true`; meaning not further established) |

**Important:** `peering.md` §3's type-sweep tried `{"type":"message"}` **alone** and got
`unrecognised frame`. The type **is** `message` — it is rejected when the envelope fields are
missing. The `unrecognised frame` error names the frame, **not** the missing field.

**Observation:** fixture `peer/message-frame.log` (raw relay bytes, both directions),
`peer/message-frame.json`.

---

## 3. The acknowledgement (receipt)

A delivered message is acked with the **same `receipt` frame** already seen for errors, now
with a success status:

```json
{"type":"receipt","status":"delivered","reason":"default"}
```

| Status | Reason | When |
|---|---|---|
| `delivered` | `default` | the message was accepted |
| `error` | `unrecognised frame` | an unknown/incomplete frame (`peering.md` §3) |

**Observation:** fixture `peer/message-frame.log`.

---

## 4. Handshake

**None observed.** The sender connects and immediately writes the message frame; the inbox
sends **no** greeting on connect (the first bytes on the wire are the message frame). This
confirms `peering.md` §3's "no greeting" note for the message path too.

**Observation:** fixture `peer/message-frame.log` — the relay log's first record is the
`message` frame, with no prior server→client bytes.

---

## 5. Not reproduced (do not infer)

- **`senderBypasses` semantics** — only the value `true` was seen.
- **Reply flow** — `replyTo` names the sender's socket, but a recipient's reply frame was not
  captured (only the ack was).
- **Non-`delivered` success statuses**, retries, and any delivery guarantee beyond the single
  `receipt`.
- **The `from` name derivation** for a session **with** `--name` (only the no-name, cwd-derived
  form was observed), and the exact suffix rule.
- **`toKind`/cross-provider (`official`) frames** — the `peering.md` §5 export-log path.
