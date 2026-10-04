# Provenance — peer

Observation-backed provenance for the **peer** area (spec: `docs/spec/peer/`). Append-only; add a row for each behavior. Part of the split index at `docs/provenance.md`.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-04 | Peer inbox = UDS `/tmp/claude-local-<uid>/<pid>.sock` (0600); official peers use `/run/user/1000/cc-socks/<pid>.sock`; path recorded in `sessions/<pid>.json` | held a session alive, read registry + probed the socket | `docs/spec/peer/peering.md` §1,§2 | `peer/registry.json`, `peer/addressing.json` |
| 2026-10-04 | Peering socket protocol = newline-delimited JSON with a `type` field: `{"type":"ping"}`→`{"type":"pong"}`; unknown type→`{"type":"receipt","status":"error","reason":"unrecognised frame"}`; no greeting on connect | raw UDS probes of a live inbox | §3 | `peer/socket-probe.log`, `peer/peering-socket.json` |
| 2026-10-04 | `SendMessage`/`ListPeers` use a file-based teammate inbox `<config-home>/teams/<team>/inboxes/<name>.json` (JSON array {from,text,summary,timestamp,read}), NOT the raw UDS socket; `ListPeers` ignores a synthetic registry entry (no liveness) | ran a -p turn messaging a synthetic peer; verified the inbox file | §4 | `peer/sendmessage-routing.json`, `peer/team-inbox.json` |
| 2026-10-04 | `peering/export-log.jsonl` = one object per exported peer message with `from,to,toKind,preview,digest,bytes,redactions,at,cwd` | read-only inspection of an established config home | §5 | `peer/export-log-shape.json` |

