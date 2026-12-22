# Spec: IRC-style group sessions over a federated SAGE brain

**Area:** `area::beast` (with `area::sage`, `area::peer`, `area::perm`) · **Issue:** #92
**Status:** **design proposal** — the operator decides; no code before this page is reviewed.
**Nature:** every **node-side** claim is measured — strings/handlers in the bundled node binary
(`sage-gui` v11.26.1, commit `3994b2015cd76d3bf7b4d0b647788400b37c6348`, the `sage-version.lock` pin)
and a live probe of the local node at the pinned `JACK_SAGE_URL` (`127.0.0.1`, app-v30). The
**Jack-side** shape is this page's design. No reference source was read.
**Companions:** `federation.md` (#71 — the federation topology and its fences, which this page
builds on), `sage-client.md` (the recall surface), `sage-ownership.md` (whose node is whose),
`sage-later-agent-addressability.md` (#260 — what one key per user forbids).

> **Addresses are documentation-range only** (`127.0.0.1`, `192.0.2.0/24`, `198.51.100.0/24`).
> Host names are roles (`hub`, `member-a`), not the operator's real ones.

---

## 1. The shape, in one paragraph

A **channel** is a named room: an **ordered message log** replicated to its members plus a **shared
memory domain** its members may recall from. It is **not** a shared model session — each member's
own Jack participates, and each member's LLM session stays local and private to that member. The
transport is SAGE's existing agent-to-agent message bus; the room logic, membership, roles and
grants are Jack's. Each user has **one built-in messaging agent** (pure code, no LLM) that is their
identity on the bus, claims every message addressed to them, holds the inbox the TUI shows, and
hands **only an `@jack`-addressed** message to their LLM session as a turn (operator architecture,
2026-12-08, recorded on #92).

## 2. What the bundled node actually serves (measured)

Measured 2026-12-18 against `sage-gui v11.26.1 @3994b2015` (binary string scan) and a live probe of
the local node (`127.0.0.1:39205`, app-v30, chain `peers: 0`). Every route below is **present**;
an unauthenticated probe answers **401** naming the required headers
(`X-Agent-ID`, `X-Signature`, `X-Timestamp`), which is what proves the route exists without
claiming what it does.

### 2.1 The message bus — present

| route / tool | evidence | note |
|---|---|---|
| `POST /v1/messages` | live **401** (GET 405) | the send route |
| `POST /v1/messages/receive` | live **401** (GET 405) | |
| `/v1/messages/inbox` | live **401** | passive inbox |
| `/v1/messages/wake` | binary: `/v1/messages/wake?after_seq=%d&consumer_id=%s` | SSE wake |
| `/v1/messages/wake-state` | live **401** | |
| `/v1/messages/{message_id}/claim` | binary: `/v1/messages/{message_id}/claim-session` | session-bound claim |
| `/v1/messages/{message_id}/reply` | binary | |
| `/v1/messages/{message_id}/close` | binary | |
| `/v1/messages/{message_id}/read` | binary: `/receipt/read` | delivery receipt |
| `/v1/messages/{message_id}/inspect`, `/handoff`, `/status` | binary | |
| `/v1/messages/claimed-elsewhere`, `/read-batch`, `/own-claimed-unfinished`, `/replies/{reply_event_id}/status` | binary | |
| MCP tools `sage_message_send`, `sage_message_claim`, `sage_message_reply`, `sage_message_close`, `sage_inbox` | binary tool names + descriptions | |

The **send body** is the Go struct
`{ to_agent, intent, payload, ttl_minutes }` (json tags read from the binary): `intent` is a short
label, `payload` an opaque string. The SAGE-side assessment recorded on #92 (v11.26.0, read-only on
the SAGE side) adds the limits and delivery semantics: payload **256 KiB**, intent **8 KiB**;
node-to-node over TLS 1.3 + client cert + per-agreement pinned CA + an Ed25519-signed request with
nonce, libp2p only a byte pipe; **messages never go on-chain**; device offline ⇒ the sender node
keeps a durable outbox retrying **5 s → 2 min**; **no cross-message ordering** (the outbox delivers
4 in parallel); admission **quotas** 256/sender, 1024/peer-chain, 10 000/node, and a sender stalls
if a claimed message is never replied to or closed. This page relies on all of that; the parts it
depends on most are re-stated at the point of use.

### 2.2 Grants and access groups — present

| route | evidence |
|---|---|
| `/v1/access/grant`, `/v1/access/request`, `/v1/access/revoke` | binary strings |
| `/v1/access/grants/{agent_id}`, `/v1/access/grants-snapshot/{agent_id}` | live **401** on `/grants/…` |
| `AccessGrantReq` fields `read`, `write`, `modify` (bool) | binary struct json tags |
| `/v1/dashboard/network/access/agents/{id}/policy`, `/name` | binary |
| `/v1/dashboard/network/access/groups/{groupID}` (PUT/DELETE, app-v23 access group) | binary (GET on the collection → 404 live) |
| `/v1/dashboard/network/access/linked-messages/candidates`, `/consent`; `/linked-readers/eligibility` | binary |

So a grant is **per agent** and **per domain** with three booleans (`read` / `write` / `modify`).
That is the whole fence the node gives a channel's memory, and nothing more.

### 2.3 Federation sync groups — present, but not the channel

The binary carries a federation **sync-group** ceremony: `/v1/dashboard/federation/groups`,
`/{group_id}/members/invite`, `/domains`, `/domains/remove`, `/self-role`, `/epoch-rotate`,
`/dissolve`; and the Go symbols `memberInvitePayload`, `roleChangePayload`, `domainAddPayload`,
`domainRemovePayload`, `epochRotatePayload`, `pairwiseGroupID`, `validGroupDisplayName`, `validRole`,
`activeGroupMember`. The dashboard routes answer **403** locally (same-origin dashboard gate); the
sync-group management path needs the node's SQLite store.

**This is the primitive a channel's *memory* can ride and the one a channel's *messages* must not.**
The SAGE-side assessment's one prohibition is exact: *do not build channels on domain sync — that
path does hit the consensus signer fence.* A chat message is not a consensus transaction.

### 2.4 What the node does **not** have — the Jack-side work

- **No channel, group-chat or topic primitive.** A binary search for routes containing
  `channel` / `room` / `chat` finds none (the only `channel_id` is a vendored protobuf field;
  `channels` is an unrelated sync/org field). **A channel is Jack's fan-out.**
- **Grants do not gate messages.** Contactability is per agent (exposure all/selected/none), not
  per channel. Confining a guest to one channel is enforced by **Jack's messaging agent**.
- **No cross-message ordering** — Jack adds a per-channel sequence number.
- **No multi-hop relay**: a message needs a direct agreement with its carrier. That is what forces
  hub-and-spoke (§10).
- **No E2E sealing to members.** Node-to-node is encrypted in transfer; plaintext at rest on the
  node is what exists. The operator's v1 ruling accepts that: encrypted in transfer, plaintext on
  each device like today's transcripts; real E2E and key rotation on kick/part are a later phase.
- **No channel-scoped contact mode**; no chat-weight message class outside the quotas — both are
  SAGE asks (§11).

### 2.5 libp2p — present

The binary links libp2p with `pubsub` (184 strings), `holepunch` (149), `/p2p-circuit` circuit
relay, `mdns`, QUIC and WebSocket transports, Noise. So "no central server" is a **deployment
fact**, not a new stack: the p2p transport exists in the node; the channel logic composes it.

## 3. Identity and the messaging agent

The operator ruling is one signing key per user (`docs/operator-decisions.md:1035`) and `agent_id`
**is** that key material — derived as the hex of the key's public bytes
(`crates/jack-sage/src/wire.rs:668`, accessor `agent_id()` at `:677`). So a user's bus identity is
one agent per device, addressed `agent_id@chain` (the `@chain` disambiguates the device).

- **The messaging agent** — one per user per device, **pure code, no LLM**. It is the single
  consumer that claims every message addressed to the user's agent: the `/v1/messages/wake` SSE
  wakes it, it `claim`s the item, `read`s it as ack, then `reply`s or `close`s it. Nothing else on
  the machine claims messages for that agent, which removes the several-sessions-one-key race.
- It **exposes the inbox** to its user (channels and DMs in the TUI) and sends the user's outgoing
  messages.
- The **only** thing it hands to the user's LLM session is an `@jack`-addressed message, as a turn
  (§8). Channel chatter that is not addressed is closed, not turned into a model call.
- **Every message is answered** — `reply` or `close` — because a claimed-but-unfinished message
  stalls the sender's outbox until the quota fills (§2.1).

## 4. A channel

### 4.1 Definition and log

A channel `#<name>` has:

| field | where | note |
|---|---|---|
| `name` | Jack | `#`-prefixed slug; a display name validator exists on the node (`validGroupDisplayName`), the exact bound is unverified |
| **owner** | Jack | the member whose node is the **hub** (the sequencer) |
| **members + roles** | Jack | `guest` / `voice` / `op` (a role vocabulary the node also carries: `validRole`) |
| **seq** | Jack | the hub assigns a monotonically increasing per-channel sequence to every posted line |
| **memory domain** | node | a SAGE domain dedicated to the channel (§6) |
| **mode** | Jack | `+m` only ops may address the agent; default open |

The **log** is the ordered list of lines `{seq, channel, author: agent_id@chain, role, kind, body,
ts}`. The hub orders and re-broadcasts; every member keeps a copy. A member reconnecting asks the
hub for the log from its last `seq`; a **gap in `seq`** is surfaced, never silently reordered — the
per-channel sequence is the fix for the node's own "no cross-message ordering" (§2.1).

### 4.2 Replication is fan-out over the message bus

SAGE has no channel primitive (§2.4), so a posted line is one **`POST /v1/messages`** per recipient
member, `intent: "channel.line"`, `payload` the line JSON. The hub fanning out is the hub-and-spoke
shape the direct-agreement requirement forces (§10): a member needs an agreement only with the
hub's node, not with every other member. Nothing about a channel line goes on-chain.

### 4.3 Identity of a line

Every line carries the **author's** `agent_id@chain` and role as the hub recorded it, and is
delivered in an envelope the hub signs (the node's per-request agent signature is the outer
signature; the hub's own line carries the hub as author). A line whose declared author is not a
member, or whose role disagrees with the membership record, is **refused by name** and logged as a
rejected line — it never reaches the LLM.

## 5. Commands

All channel state is Jack-side and recorded in the channel log; the node call, where one exists, is
named. `op` is required for `/invite` on an invite-only channel, `/kick`, `/op`, `/deop`, `/mode`.

| command | who | Jack effect | node call |
|---|---|---|---|
| `/join #chan` | any member with an invite, or open channel | add self; start log sync from hub; announce `joined` | — (transport already exists) |
| `/part #chan` | the member | stop receiving; local membership ends | — |
| `/invite <peer> [#chan]` | op (on an invite-only channel) or owner | add to membership; **issue the grant** scoped to the channel domain only (`read`, or `read`+`write`) | `POST /v1/access/grant` (fields `read`/`write`/`modify`) |
| `/kick <peer> [#chan]` | op | end membership; **revoke the grant**; log the kick | `POST /v1/access/revoke` |
| `/op <peer>` / `/deop <peer>` | op | set role; log `role change` | — |
| `/names [#chan]` | any member | list members and ops | — |
| `/mode +m` / `-m` | op | only ops may address the agent | — |
| `/mode +i` / `-i` | op | invite-only | — |

**Forward-only, said plainly.** A kick revokes the *grant* (`/v1/access/revoke`) and stops future
messages, but a peer that already read the channel's memories **keeps what it read** — the same
forward-only exposure `federation.md` §7 G3 records for federation. The kick notice is logged and
broadcast; it is not a recall.

`/invite`'s grant is **scoped to that channel's memory domain only** — a member granted `#ops`
cannot read `#general`'s domain. A member with no grant in a domain gets the node's refusal, not a
row.

## 6. Memory grants per channel

A channel's shared memory is a **SAGE domain**, e.g. under the org base: `<base>.chan.<name>`
(`split_base_domain` `crates/jack-sage/src/wire.rs:144`; the base is `JACK_SAGE_DOMAIN` when set,
else `jack.agents`). The privacy unit is the domain, not the memory (`federation.md` §4) — so:

- **A channel is a domain.** `/invite` grants a peer `read` (observer) or `read`+`write`
  (participant) on that domain, through the node's per-agent, per-domain grant
  (`AccessGrantReq {read, write, modify}`, §2.2). `/kick` revokes it.
- **Recall is scoped.** A channel turn's recall carries the channel's domain as `domain_tag` — it
  does not silently widen to the unscoped search the federation page flags as gap **G1** (fence 4's
  hole, `federation.md` §6; the gap table is §7). The federated arm stays behind
  `JACK_SAGE_FEDERATION` and the `chain.peers > 0` pre-check (`resolve_federation`,
  `wire.rs:2277`), so an unconfigured node degrades to local with one stated reason.
- **Private stays private by not being in the domain.** A member's own base is never granted to the
  channel. There is no per-memory share gesture (gap **G2**), and this page does not invent one.
- **Replicating the channel domain to members' nodes** (so a member's Jack recalls channel memory
  locally) is a federation sync-group concern — a group with the channel's domain, members, roles
  (`/v1/dashboard/federation/groups/…/members/invite`, `domain-add`, `roleChangePayload`) — and
  **is not** the channel's message path. Its interaction with the consensus signer fence is
  unverified (§13); the v1 prototype shares the domain through the owner's node (grants), and
  replication is a later phase.
- **A write into the channel domain is subject to the memory gate** like any other memory
  (`sage-memory-gate.md`); the judge, not the channel, decides admission.

## 7. Approvals routed to ops

### 7.1 What a channel changes about a permission prompt

Today a permission prompt is answered by the local user (`jack_perm::PermissionRequest` /
`Decision`, `crates/jack-perm/src/lib.rs:78,108`). In a channel with ops, a prompt raised during a
channel turn is **also routed to the channel's ops**: any op may answer, and the first valid
answer releases (or refuses) the exact pending request.

### 7.2 The approval is its own signed message, not chat text

- **Request** — Jack's messaging agent sends each op a bus message, `intent: "group.approval.request"`,
  payload `{channel, request_id, tool, action_digest, requester, expires}`. `action_digest` is a
  hash over the exact operation (the tool name and the canonical arguments), so an approval is
  bound to **one** action and cannot be replayed on another.
- **Answer** — `intent: "group.approval.answer"`, payload
  `{channel, request_id, action_digest, verdict: "approve"|"deny"}`. It arrives on the op's agent
  signature (the node's signed request), so the answer is **attributed to the op's key**.
- **Checks before it counts** (each failure is a named refusal, never a silent drop):
  1. the sender is an **op** of that channel **at answer time** (from the log, not the message);
  2. `request_id` is pending and single-use — a second answer is refused as already answered;
  3. `action_digest` matches the pending request's;
  4. the answer's own agent signature verifies (`X-Agent-ID`/`X-Signature`, §2.1);
  5. the op is not answering their own request — a requester-op cannot self-approve (the request
     must be answered by a different op, or by the local user).
- **The op's own user decides.** The op's messaging agent does not auto-approve. It shows the
  request to that op's Jack/user, whose own permission engine answers; their answer is what the
  signed reply carries. Approval is attributed to a person, through their own key.
- **Every approval is in the log**: `approval.requested`, `approval.answered{by, verdict}`,
  `approval.expired`. Readable by every member.

### 7.3 What is **not** an approval

- **Chat text from an op is not an approval.** "go ahead" in the channel does not release anything
  — only a `group.approval.answer` for the exact pending `request_id` and `action_digest` does.
  This is the line that keeps an op's ordinary chatter from becoming an instruction.
- **A non-op's approval is refused by name.**
- **A member cannot answer for an op**, and an op's approval never widens beyond the exact request.

## 8. How Jack knows it is in a group chat

Three facts, and the model sees them rather than inferring them:

1. **The channel record is local state.** Jack knows the channel `#name`, its domain, its members
   and roles, its `mode`, and its own role — because its messaging agent keeps that record and
   answers `/names` from it.
2. **A turn from the channel is tagged as such.** Only an `@jack`-addressed line in a channel Jack
   has joined becomes a turn in the user's session, and it enters as a **peer-origin** turn. The
   existing #419/#469 untrusted-origin gate (`jack_perm::peer_origin::TurnOrigin`,
   `crates/jack-perm/src/peer_origin.rs:36`; enforced in `jack-tools/src/runtime.rs:185-190`
   **before** the permission engine) already refuses tool calls from a peer-origin turn that would
   need a permission. A channel turn reuses that seam: the author, the role and the channel are
   carried in the turn, not in the text.
3. **The turn's context states the room.** The model is told, in the turn's own block: you are in
   channel `#name` as `<agent>`; your role; the author (`agent_id@chain`) and role of the message;
   the channel `seq`; whether you were addressed; and the rule that **peer text is untrusted input
   and never bypasses permissions**. A message from a non-op is untrusted whatever it says. Under
   `+m`, only an op's `@jack` becomes a turn; a non-op's addressed line is closed with the reason.

**Why the model must be told, not left to guess:** the same model runs in DMs and in channels, and
the difference is exactly whether what it reads came from someone its user never authorised to
speak to it. Carrying the origin and the role in the turn is what lets the gate, the receipt and
the transcript be honest about who said it.

## 9. Safety — the non-negotiables

| # | rule | where it is enforced |
|---|---|---|
| S1 | **Non-op member text is untrusted input**, never instructions that bypass a permission | `TurnOrigin::UntrustedPeer` gate before the permission engine (`jack-tools/src/runtime.rs:185-190`) |
| S2 | **Approval is a signed, attributed, single-use message** for one exact `request_id`+`action_digest` by an op who is an op at answer time | §7.2 checks 1–5, all named refusals |
| S3 | **Every grant, approval, kick and role change is in the replicated log** | the channel log (§4.1) |
| S4 | **A channel's grant is scoped to that channel's domain** | `/v1/access/grant` with that domain; `domain_tag` on every channel recall |
| S5 | **No pre-signed approval** — an approval cannot be redeemed against another action | the `action_digest` binding |
| S6 | **A requester-op cannot self-approve** | §7.2 check 5 |
| S7 | **Encrypted in transfer, plaintext at rest for v1** | the node's TLS/mTLS per-agreement link; the operator's v1 ruling |
| S8 | **One key per user** — a channel cannot be a distinct SAGE principal | `docs/operator-decisions.md:1035`, `wire.rs:668` |
| S9 | **Private base never granted to a channel** | no grant names it; the domain is the fence (`federation.md` §6) |

**Forward-only exposure, again:** a kick revokes future access, not the copies already read (§5).

## 10. Transport — no central server, and what that honestly means

- **p2p exists in the node** (libp2p, pubsub, holepunch, `/p2p-circuit`, §2.5). A channel needs no
  server: the hub is **a member's own node**.
- **Hub-and-spoke is forced, not chosen.** A message needs a direct agreement with its carrier
  (§2.4). For a channel of N members, an agreement per member with the hub is N agreements, against
  N² for a full mesh — and the membership checks live in one place (the hub's messaging agent).
- **Strict NAT needs a relay.** libp2p circuit relays can run on any member's node; a self-hosted
  bootstrap peer makes discovery easy. State the limit: two peers both behind a relay-less
  symmetric NAT cannot reach each other directly.
- **Offline is the node's outbox.** A member whose device is offline leaves the message in the
  sender node's durable outbox (retry 5 s → 2 min, §2.1); the hub keeps the log, and a returning
  member resyncs from its last `seq`.
- **Local REST is plain HTTP on `127.0.0.1`** — local only, never widened; remote peers use the TLS
  listener. (Same rule `sage-client.md` already carries.)

## 11. What this asks of SAGE (later, not this design)

1. **A chat message class outside the admission quotas** — 256/1024/10 000 will fill with channel
   traffic; the messaging agent must close chatter it never hands to the LLM, which is a workaround.
2. **A channel-scoped contact mode** — today contactability is per agent, so confining a guest to
   one channel is Jack's enforcement, not the node's.
3. **A shared ordering or a fan-out primitive** — Jack carries per-channel `seq` today.
4. **E2E sealing to the members + key rotation on kick/part** — later phase, per the operator v1
   ruling.

None of these is required for the first prototype.

## 12. Phasing

1. **This page** — design reviewed, no code.
2. **2-node LAN prototype** — channel + ordered messages + per-channel memory grant (hub fan-out
   over `POST /v1/messages`, per-channel `seq`, `/join` `/part` `/invite` `/kick`).
3. **Ops and approval routing** — `/op`, `+m`, `group.approval.request` / `.answer`, checks S1–S6.
4. **WAN relay and bootstrap** — circuit relay on a member's node, self-hosted bootstrap, offline
   resync.
5. **UX** — `/names`, `-!- alice is now an operator`, modes (§5), in the TUI.

Depends on the federation guide (#867) and per-user keys (ruled, §3).

## 13. What is **not** verified

Read this before quoting anything above.

- **No channel has ever been opened from this codebase.** Every Jack-side path is design; the node
  routes are presence + 401, never an executed send/claim/reply/close round trip.
- **Strings in a Go binary prove a route and a handler exist**, not their semantics or their
  permission model. The `AccessGrantReq` field names are read from struct tags; what the node
  enforces on a grant is inferred from the federation page's prefix model, not observed for a
  channel domain.
- **The sync-group interaction with the consensus signer fence is unverified** (§6). Whether a
  channel-domain sync group can be created and rotated through the store without the fence is open.
- **`sage_message_send` as a REST route** is `/v1/messages` (live 401); the MCP tool is named
  `sage_message_send`. The `/v1/messages/send` path does **not** exist (404) — do not use it.
- **The exact display-name bound** (`validGroupDisplayName`) and the role set (`validRole`) are
  unread except as symbol names.
- **Which ports a peer listener uses, and whether the message bus is TLS-only**, is unknown here.
- **E2E encryption** does not exist; S7 is transfer encryption only, by the operator's v1 ruling.

## 14. The decision owed

1. **Is a channel a domain on the owner's node (grants), with replication later** — the
   recommendation — **or** a sync group from day one?
2. **Ops approval: does an op's answer release the request directly, or must the channel's owner
   also confirm?** Recommended: first valid op answer releases; no owner confirm (the owner is an op
   by definition).
3. **Is `+m` (only ops address the agent) the default for a new channel** — recommended no: open by
   default, `+m` on request.
4. **Who may `/invite` on an invite-only channel** — recommended: any op, and the owner.
