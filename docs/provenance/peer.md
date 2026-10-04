# Provenance — peer

Observation-backed provenance for the **peer** area (spec: `docs/spec/peer/`). Append-only; add a row for each behavior. Part of the split index at `docs/provenance.md`.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-04 | Peer inbox = UDS `/tmp/claude-local-<uid>/<pid>.sock` (0600); official peers use `/run/user/1000/cc-socks/<pid>.sock`; path recorded in `sessions/<pid>.json` | held a session alive, read registry + probed the socket | `docs/spec/peer/peering.md` §1,§2 | `peer/registry.json`, `peer/addressing.json` |
| 2026-10-04 | Peering socket protocol = newline-delimited JSON with a `type` field: `{"type":"ping"}`→`{"type":"pong"}`; unknown type→`{"type":"receipt","status":"error","reason":"unrecognised frame"}`; no greeting on connect | raw UDS probes of a live inbox | §3 | `peer/socket-probe.log`, `peer/peering-socket.json` |
| 2026-10-04 | `SendMessage`/`ListPeers` use a file-based teammate inbox `<config-home>/teams/<team>/inboxes/<name>.json` (JSON array {from,text,summary,timestamp,read}), NOT the raw UDS socket; `ListPeers` ignores a synthetic registry entry (no liveness) | ran a -p turn messaging a synthetic peer; verified the inbox file | §4 | `peer/sendmessage-routing.json`, `peer/team-inbox.json` |
| 2026-10-04 | `peering/export-log.jsonl` = one object per exported peer message with `from,to,toKind,preview,digest,bytes,redactions,at,cwd` | read-only inspection of an established config home | §5 | `peer/export-log-shape.json` |

| 2026-10-05 | Peer **message frame**, sender side (#83/#85): one newline-terminated JSON object `{"type":"message","from":<sender-name>,"text":<body>,"replyTo":"uds:<sender-sock>","senderBypasses":true}`; ack = `{"type":"receipt","status":"delivered","reason":"default"}`; **no handshake** (connect → write immediately, no greeting); wire address = the `uds:<path>` form from `ListPeers` (a bare name routes to the file teammate inbox, not the socket); discovery requires a **live** process (a dead-pid registry entry is pruned and its socket is never contacted) — resolves `peering.md` §6 | two **live** reference sessions under one config home + a `socat -v` UDS relay in front of the target's inbox, logging the exact bytes both ways; no reference source read | `docs/spec/peer/peer-message-frame.md` §1–§4 | `peer/message-frame.log`, `peer/message-frame.json` |

