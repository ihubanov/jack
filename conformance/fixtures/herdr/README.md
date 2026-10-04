# conformance/fixtures/herdr

Evidence for issue **#10** (`docs/spec/herdr/pane-protocol.md`). The protocol `herdr-agent-stream/1`
is pinned from **herdr-web's prose spec + reference implementation** and **real frames captured**
by connecting a client to it — no `claude-local` source read. (herdr-web is a separate project, the
*consumer*, not the reference tree.)

| File | What it is |
|---|---|
| `agent-stream-frames.log` | Real frames: `hello`→`ready`+replay, `ping`→`pong`, `say`→attributed user frame + the full assistant turn + closing `result` |
| `agent-stream-hitl.log` | Real frames: full-replay (`from_seq=0`) vs incremental replay (`from_seq=6`), and the permission & question round-trips |
| `handshake.log` | The reference client's own cross-implementation conformance run (8 ok, 2 skipped) against the reference producer |
| `pane-metadata.json` | Discovery: the `stream_*` advertising tokens, and the observed live state (no pane advertises; reference producer absent) |

## Producer / consumer

- **Producer (reference implementation):** `herdr-web/tools/mock-agent.ts` — binds
  `$XDG_RUNTIME_DIR/herdr-agent-stream/mock-<pid>.sock` (0600) and serves `stream-json` frames.
- **Consumer:** `herdr-web/src/server/agent-stream.ts` (+ `tools/handshake.ts` conformance probe).
- **Reference claude-local producer:** NOT reproduced (see spec §9).

## Controlled runs (for reproduction)

```
# producer
cd <herdr-web>; XDG_RUNTIME_DIR=/run/user/1000 bun tools/mock-agent.ts w9:p9
# capture frames (client): connect the socket, send hello{from_seq:0}, ping, say, …
# reference client conformance:
bun tools/handshake.ts --sock /run/user/1000/herdr-agent-stream/mock-<pid>.sock
```

Captured against reference commit `77c04285d2e48c3cc1f7aa08d6bd65918097e9d8` and herdr 0.8.2
(protocol 20).
