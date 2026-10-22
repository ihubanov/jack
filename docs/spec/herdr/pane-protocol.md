# Spec: herdr pane protocol — `herdr-agent-stream/1`

**Area:** `area::herdr` · **Issue:** #10 · **Status:** M0 observation
**Reference under test:** `claude-local` @ `77c0428` (see `docs/spec/core/cli-surface.md` §8);
the *interoperating* tool **herdr** 0.8.2 (protocol 20) and **herdr-web**'s reference
implementation of the protocol.
**Oracle:** (a) herdr-web's protocol specification `docs/PROTOCOL.md` and its **reference
implementation** `tools/mock-agent.ts`; (b) **real frames captured** by connecting a client to that
reference implementation; (c) the herdr server's own pane API (`herdr pane list`) to check who
advertises the stream.

> Clean-room reference material. The protocol is pinned from a **prose spec + captured wire
> frames**, not from the observed CLI's source (which we did not read). `herdr-web` is a separate
> project (the *consumer*), not the observed CLI's tree. Fixtures in
> `conformance/fixtures/herdr/`.

---

## 1. What it is

`herdr-agent-stream/1` is how an agent running inside a **herdr pane** exposes a **structured
event stream** (Claude Code `stream-json` messages) so a client (herdr-web) can render
**message-level chat** instead of terminal bytes. It is **not agent-specific**: any agent that can
emit `--output-format stream-json` can implement it. Jack must **serve** it (a crown jewel,
plan §3/§7-M6) for herdr-web to render a Jack pane.

**Provenance:** herdr-web `docs/PROTOCOL.md` (a prose spec) + the frames in
`herdr/agent-stream-frames.log` / `herdr/agent-stream-hitl.log` captured from herdr-web's
reference mock-agent.

---

## 2. Discovery (via herdr pane metadata — no registry)

The agent advertises through **herdr's own pane metadata**:

```bash
"$HERDR_BIN_PATH" pane report-metadata "$HERDR_PANE_ID" \
  --source <agent-id> \
  --token stream_proto=1 \
  --token stream_sock=$XDG_RUNTIME_DIR/<agent>/<session>.sock \
  --token stream_fmt=stream-json \
  --ttl-ms 120000
```

| Token | Required | Value |
|---|---|---|
| `stream_proto` | yes | major version, `"1"` |
| `stream_sock` | yes | absolute path to a listening `AF_UNIX SOCK_STREAM` socket |
| `stream_fmt` | yes | `"stream-json"` |
| `stream_session` | no | the agent's session id |

Constraints: ≤16 tokens/source; key `^[A-Za-z0-9_-]{1,32}$`; `ttl_ms` ≤ 86 400 000. **TTL is the
liveness signal** — re-report before expiry (~45 s suggested); no unregister step. An agent must
re-check the pane still exists on each refresh (a *live but detached* agent is the failure mode).

**Observation (fixture `herdr/pane-metadata.json`):** on the live herdr 0.8.2 server, **no pane
advertised** `stream_proto`/`stream_sock`/`stream_fmt`; a claude pane *did* carry an unrelated
metadata scheme (`{attr_fmt,pane_session,pane_tui,stream_build}`) — **not** the stream advertising
tokens. Board/plan tie-in: the observed CLI producer is not present here (§9).

---

## 3. Transport

**AF_UNIX, SOCK_STREAM. Newline-delimited JSON in both directions** (same idiom as herdr's own
socket API). Socket file mode **`0600`**, created by the agent under a dir it owns
(`$XDG_RUNTIME_DIR` recommended). **One connection = one subscriber; many concurrent subscribers**
allowed (every viewer of a shared session opens one).

**Observation:** the mock-agent's socket was `srw------- 0600` at
`/run/user/1000/herdr-agent-stream/mock-<pid>.sock`; the observed CLI client's own hygiene check
passed: `socket=true symlink=false uid=true mode=600` (`herdr/handshake.log`).

---

## 4. Client → agent frames

| Frame | Shape | Notes |
|---|---|---|
| `hello` | `{"type":"hello","proto":1,"client":"…","from_seq":0}` | **first frame, required**; `from_seq` requests replay of `seq > from_seq` then live; omit for live-only |
| `say` | `{"type":"say","author":"alice","text":"…"}` | attributed message; `author` is **advisory** (client authenticates the human) |
| `ping` | `{"type":"ping"}` | agent replies `{"type":"pong"}` |
| `interrupt` | `{"type":"interrupt","author":"alice"}` | aborts the in-flight turn |
| `permission_reply` | `{"type":"permission_reply","request_id":"p_7f3","decision":"allow","author":"alice"}` | HITL (§7) |
| `question_reply` | `{"type":"question_reply","request_id":"q_2b1","declined":false,"author":"alice","answers":{"q1":["Postgres"]}}` | HITL (§7); answer values always **arrays** |

Any client frame MAY carry a client-generated `id`; the agent echoes it as `ref` on any `error`
for that frame.

**Observation:** `herdr/agent-stream-frames.log` — `hello{from_seq:0}`; `ping` → `pong`;
`say{author:"alice",…}` accepted.

---

## 5. Agent → client frames

| Frame | Shape | Notes |
|---|---|---|
| `ready` | `{"type":"ready","proto":1,"agent":"…","session":"…","seq":N,"replay":true,"participants":[…],"pending":[…]}` | first agent frame; `seq` is a **high-water mark**, not a frame position |
| `frame` | `{"type":"frame","seq":N,"ts":…,"author":"alice","msg":{ /* SDKMessage */ }}` | the payload; `msg` is one whole `stream-json` message |
| `participants` | `{"type":"participants","list":["alice","bob"]}` | presence; advisory |
| `error` | `{"type":"error","code":"busy","ref":"c17","message":"…"}` | not seq'd; `code` open string (`busy` is the v1 one) |
| `bye` | `{"type":"bye","reason":"…"}` | session ended |

**Captured `frame` payloads** (`herdr/agent-stream-frames.log`) — the three renderable block kinds
plus turn boundaries:

```
frame seq1  msg system/init
frame seq2  msg assistant/text
frame seq3  msg user/text            author="alice"
frame seq4  msg assistant/thinking
frame seq5  msg assistant/tool_use    {id,name,input}
frame seq6  msg user/tool_result      {tool_use_id,content}
frame seq7  msg assistant/text        + message.usage {input_tokens,output_tokens}
frame seq8  msg result/success        {duration_ms, usage}   ← closes the turn
```

`usage` rides on `msg.message.usage`; a closing `result` frame lets a client distinguish "still
thinking" from "done and quiet". Agents may `participants`-broadcast on a new `say` author.

---

## 6. Sequence numbers & replay

`seq` is **monotonically increasing and gapless per connection** — this is what makes
reconnect-and-replay work. `from_seq` chooses the replay window; `ready.seq` is the **high-water
mark** and **must not** advance a client's replay cursor.

**Observation** (`herdr/agent-stream-hitl.log`):
- client `from_seq=0` → `ready(seq=8)` then replayed **seq 1..8** (all held frames);
- client `from_seq=6` → replayed only **seq 7,8** (frames with `seq > 6`).

The observed CLI client's own conformance run confirms: `ready.seq is HIGH-WATER, not a frame
position`; `replay monotonic, no duplicates`; `incremental replay honours from_seq+1`
(`herdr/handshake.log`).

---

## 7. Human-in-the-loop: permission & question

Two structured round-trips, both the same three-frame pattern — `*_request` (seq'd, buffered,
replayable) → `*_reply` (client, not seq'd) → `*_resolved` (seq'd — dismisses the prompt for
**every** viewer):

```jsonc
// permission
{"type":"permission_request","request_id":"p_1","tool":"Bash","input":{"command":"rm -rf build/"},
 "reason":"writes outside the sandbox","timeout_ms":120000,"seq":9,"ts":…}
{"type":"permission_reply","request_id":"p_1","decision":"allow","author":"alice"}
{"type":"permission_resolved","request_id":"p_1","decision":"allow","by":"alice","seq":10}

// question
{"type":"question_request","request_id":"q_2","timeout_ms":300000,"seq":11,
 "questions":[{"id":"q1","header":"Storage","question":"…","multiSelect":false,
               "options":[{"label":"…","description":"…"}]}]}
{"type":"question_reply","request_id":"q_2","declined":false,"author":"alice","answers":{"q1":["Postgres"]}}
{"type":"question_resolved","request_id":"q_2","by":"alice","declined":false,"seq":12}
```

**Observation:** `herdr/agent-stream-hitl.log` (both round-trips captured in full).

Rules (spec + captured): **first reply wins** (late replies ignored, not errors);
**timeout is agent-side** (`*_resolved{by:"timeout"}`; clients never synthesize a decision);
replay may deliver an already-resolved request (apply in order); `answers` keyed by a synthesized
per-question `id` (not text); answer values always **arrays**. `decision` is `allow`|`deny` in v1;
clients tolerate unknown decision strings (treat as deny).

---

## 8. Versioning & scope

`stream_proto` is the **major** only; a client understanding major `1` ignores unknown frame
`type`s and unknown keys. Breaking changes bump the major (new token value). This protocol is a
**projection** of a session, not a replacement for the terminal: input still works via
`pane.send_input`, `terminal session observe` still streams raw bytes, and clients should always be
able to fall back to the terminal.

---

## 9. Not reproduced / open questions

- **The observed CLI PRODUCER (the producer serving the stream): NOT reproduced.** A reference run
  with `HERDR_ENV=1 HERDR_PANE_ID=<pane> XDG_RUNTIME_DIR=/run/user/1000` created **no** socket
  under `herdr-agent-stream/` and emitted no stream/advertise lines; no live pane advertises
  `stream_proto`. So the running reference entrypoint does **not** implement the producer here.
  The protocol's wire behaviour is pinned from herdr-web's **reference implementation** + spec, and
  the real frames captured from it — not from a real observed-CLI producer.
- **Discovery via `pane.get` against a live producer** — skipped (no advertising pane); the
  captured run used a direct `--sock` connection (`herdr/handshake.log` marks `a. discovery` as
  **skip**).
- **HITL timeout path** — the *request/reply/resolved* round-trips are captured; the agent-side
  `by:"timeout"` resolution is spec-only (not exercised).
- **`error` frame** — shape is spec-only (no refusal was raised in the captures).
- **herdr's own socket API (protocol 20)** — out of scope; `herdr api schema` describes herdr's
  own surface, not `herdr-agent-stream/1`.

---

## 10. Producer contract — what a renderer actually reads (#87/#88)

The §1–§9 contract is pinned from herdr-web's prose spec + mock producer. This section pins the
**minimum a producer must emit**, and the **exact fields the renderer reads**, from the *consumer's*
authoritative code — herdr-web-jack `src/server/agent-stream.ts` (client) and `src/web/app.js`
(renderer) — plus the mock producer (`tools/mock-agent.ts`). It is the checklist for a Jack
producer; nothing here needs a new shape beyond the §4–§5 vocabulary.

### 10.1 `frame.msg` identity — the `stream-json` message verbatim, yes

`msg` is one whole Claude Code `stream-json` message — i.e. **byte-for-byte the `-p --verbose
--output-format stream-json` shape** (`docs/spec/provider/wire-format.md`, #32). The renderer reads
exactly these fields and nothing more:

| Read by `app.js` | Meaning |
|---|---|
| `msg.type` | `system` \| `assistant` \| `user` \| `result` |
| `msg.subtype`, `msg.model` | system-message detail |
| `msg.message.role` | `assistant` \| `user` (fallback: `msg.type`) |
| `msg.message.content[]` | blocks: `text` / `thinking` / `tool_use` / `tool_result` / `image` |
| `msg.message.usage` | `{input_tokens, output_tokens}` — summed per turn |
| `msg.duration_ms` | on the closing `result` |

A `frame` whose `msg.type === "result"` **closes the turn** (`turnEnd(msg.usage, …)`). So a Jack
producer can bridge `UiEvent` → `stream-json` → `frame` with **no re-shaping**; the only
requirement is that the emitted `stream-json` matches #32.

### 10.2 Handshake — `hello` is the literal first client frame

The client writes `hello` **immediately on connect** and then reads; it never waits for a server
greeting and there are no pre-`hello` server bytes. A producer MUST therefore accept `hello` as the
first frame on each connection, then send `ready` and begin emitting `frame`s. (Multi-subscriber:
each connection gets its own `hello` → its own `ready` + replay.)

### 10.3 Socket path & discovery

The producer creates the socket where **it** chooses, mode `0600`, and advertises the **absolute
path** in the `stream_sock` token; the client connects to that exact path after `lstat` checks —
**is a socket, owned by the client's uid, not a symlink** (`agent-stream.ts::safeSocket`).
`$XDG_RUNTIME_DIR/<agent>/<session>.sock` is the *recommended* convention (§1), not a rule: the
mock used `$XDG_RUNTIME_DIR/herdr-agent-stream/mock-<pid>.sock`. The `<agent>` directory is the
producer's choice — the token is the contract, the path is not.

### 10.4 Minimum frames a Jack producer must emit

Emit at minimum (all shapes per §4–§5):

- `ready` — `{type:"ready", proto:1, agent, session, seq, replay, participants:[…]}` (`seq` = high-water, §6).
- seq'd `frame` — `{type:"frame", seq, ts, author?, msg}` for each `stream-json` message.
- a closing `frame` whose `msg.type === "result"` — ends the turn (drives the live indicator).
- `bye` — `{type:"bye", reason}` on shutdown, then unlink the socket.

**Advisory / the renderer tolerates absence:** `participants`, `error`, and the HITL
`permission_request`/`question_request` + `*_resolved` (only needed if the producer asks humans).

### 10.5 `participants` timing

Advisory. The mock broadcasts `participants` when a **new `say` author** appears
(`mock-agent.ts:174`); the renderer **ignores it entirely** (`app.js` returns early on
`type === "participants"`). A lone Jack session need not emit it — or may send `["<its author>"]`.
Nothing depends on it.

### 10.6 Subscribe before snapshot — `ready.seq` must not predate the subscription

§6 makes `seq` gapless **per connection**, which constrains *when* a producer may take the
high-water mark, not only what it writes:

- The connection's subscriber MUST be registered **before or atomically with** the snapshot that
  fixes `ready.seq`. Snapshot-then-subscribe leaves a window in which a frame is numbered and
  written to nobody; the client cannot detect the gap and cannot replay past it, because it never
  learned the frame existed.
- `ready.seq = H` is a promise: *every* frame with `seq > H` will be delivered live on this
  connection, and every frame `≤ H` is available for replay. A producer that cannot hold that
  promise across its own subscription window MUST NOT advance past it.

**Producer contract:** hold the registry write lock across (attach subscriber → read high-water →
enqueue `ready`). Releasing the lock in order to *send* `ready` reopens the window; number and
enqueue inside it, send outside it.

**Basis — derived, not observed.** §9 records that the observed CLI serves none of this, so there
is no producer there to capture. This is a producer-contract requirement under §10, derived from
§6's invariant plus a measured defect in Jack's own producer:
`server::tests::hello_gets_ready_then_live_frames` hung for 23.5 min at `ad3f1efd` because the
subscriber was attached after the snapshot — the frames under test had already been numbered and
dropped, so nothing but the timeout terminalled the test. The fix changed lock discipline only;
the wire frames are unchanged, which is why this is a contract clause rather than a new capture.

> **Observation basis:** consumer source read (herdr-web-jack, a *separate* project — the
> interoperating client, not the observed CLI's tree); mock-producer emit; the frame
> payloads in `herdr/agent-stream-frames.log`. The observed CLI itself serves none of this (§9).
> §10.6 alone is a producer-contract derivation, per its own basis note.

