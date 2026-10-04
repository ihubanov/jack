# Producer contract — what a renderer actually reads (#87/#88)

Capture of the **consumer's** contract for `herdr-agent-stream/1`, so a Jack producer knows the
minimum it must emit. Source (read-only, and a *separate* project — the interoperating client, not
the `claude-local` reference tree):

- `herdr-web-jack/src/server/agent-stream.ts` — the client (connect, hello, seq/replay, sends).
- `herdr-web-jack/src/web/app.js` — the renderer (which fields it reads).
- `herdr-web-jack/tools/mock-agent.ts` — the producer reference (frame/ready/participants emit).

## Client duties (agent-stream.ts)

| Step | Behaviour |
|---|---|
| `connect` | writes `hello` **immediately** as the first frame: `{"type":"hello","proto":1,"client":…,"from_seq":N}` — never waits for a server greeting |
| on each line | JSON per `\n`; advances replay cursor on **every** seq'd frame **except** `ready` (high-water); drops `seq <= seen`; `bye` closes |
| socket check (`safeSocket`) | `lstat`: must be a socket, owned by the client uid, **not** a symlink |
| sends | `say`, `permission_reply`, `question_reply`, `interrupt` |

## Renderer reads (app.js)

| `frame`/msg field | Use |
|---|---|
| `f.type === "ready"` | `f.seq` = replay high-water (`replayThrough`) |
| `f.type === "participants"` | **ignored** (returns) |
| `f.type === "error"` | shows `f.code` / `f.message` |
| `f.type === "permission_request"` / `"question_request"` | render HITL prompt (unless replay) |
| `permission_resolved` / `question_resolved` | dismiss prompt |
| `f.msg.type` | `system` \| `assistant` \| `user` \| `result` |
| `f.msg.subtype`, `f.msg.model` | system detail |
| `f.msg.message.role` | assistant/user (fallback `f.msg.type`) |
| `f.msg.message.content[]` | blocks: `text`, `thinking`, `tool_use`, `tool_result`, `image` |
| `f.msg.message.usage` | `{input_tokens,output_tokens}` |
| `f.msg.type === "result"` | closes the turn: `turnEnd(f.msg.usage, f.msg.duration_ms)` |

## Minimum a Jack producer must emit

1. `ready` `{type,proto:1,agent,session,seq,replay,participants:[…]}`
2. seq'd `frame{seq,ts,author?,msg}` for each `stream-json` message
3. a closing `frame` with `msg.type:"result"` (`{usage,duration_ms}`) — ends the turn
4. `bye{reason}` on shutdown, then unlink the socket

Advisory (client tolerates absence): `participants`, `error`, HITL frames.

## `participants` timing

`mock-agent.ts:174` broadcasts `participants` when a **new `say` author** appears; `app.js` ignores
it. A lone Jack session need not emit it (or may send `["<author>"]`).

## Conclusion

`frame.msg` is the `-p --verbose --output-format stream-json` message **verbatim** (spec #32), so a
producer bridges its own event model → stream-json → `frame` with **no re-shaping**.
