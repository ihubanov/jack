# conformance/fixtures/peer

Evidence for issue **#9** (`docs/spec/peer/peering.md`). Observed by holding a reference session
alive, probing its unix-socket inbox with raw JSON frames, standing up a synthetic peer, and
reading the session registry + peering export-log + team inbox — no reference source was read.

| File | What it is |
|---|---|
| `socket-probe.log` | Raw frames against a live session's inbox: connect (no greeting), `{"type":"ping"}`→`{"type":"pong"}`, unknown type→`receipt/error` |
| `peering-socket-traffic.log` | Same protocol, annotated (the probe client's send/recv bytes + the candidate-type sweep) |
| `peering-socket.json` | The socket protocol as structured metadata (framing, observed frames, closed-set note) |
| `registry.json` | The `sessions/<pid>.json` discovery entry + the socket path/mode |
| `addressing.json` | Registry fields, both socket dirs (local + official), and the export-log fields |
| `sendmessage-routing.json` | `SendMessage`/`ListPeers` behaviour: routes to a teammate `@name` inbox, NOT the raw UDS |
| `team-inbox.json` | The file-based teammate inbox: `<config-home>/teams/<team>/inboxes/<name>.json` + message shape |
| `export-log-shape.json` | The `peering/export-log.jsonl` message model (from/to/toKind/preview/digest/bytes/redactions/at/cwd) |
| `foreign-wire-probe.log` | #749: one operator-approved inert delivery probe to an official-runtime (`cc-socks`) inbox — the bytes were accepted and **no receipt came back** at any point. No message was sent to any other foreign session |

## Note on capture

These captures were produced by **two concurrent probes of the same live sessions** (the same
`/tmp/claude-local-1000/<pid>.sock` inboxes) writing into this one directory — the artifacts are
consistent and complementary; `socket-probe.log`/`peering-socket-traffic.log` are two recordings of
the same protocol, and `team-inbox.json`'s file-inbox finding was independently verified against
`<config-home>/teams/default/inboxes/fake-peer.json`.

## Controlled run (for reproduction)

```
# hold a session alive with a bound UDS inbox
( printf '{"type":"user","message":{"role":"user","content":[{"type":"text","text":"hi"}]}}\n'; sleep 70 ) | \
  CLAUDE_CONFIG_DIR=/tmp/jpeer2/cfg HOME=/tmp/jpeer2/home \
  node <reference>/dist/cli.mjs -p --input-format stream-json --output-format stream-json --verbose
# read its messagingSocketPath from /tmp/jpeer2/cfg/sessions/<pid>.json, then connect a UDS client
```

Captured against reference commit `77c04285d2e48c3cc1f7aa08d6bd65918097e9d8` (see `reference.lock`).
