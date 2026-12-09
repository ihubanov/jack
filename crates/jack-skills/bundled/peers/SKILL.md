---
name: peers
description: Talk to the operator's other Jack sessions on this machine — find one and message it.
---

# Peers — other Jack sessions on this machine

Jack sessions running on the same machine discover each other. Each running session publishes a
registry entry under the session's config home (`sessions/<pid>.json`) that carries its **name** and
its **messaging socket path**; the socket is a unix domain socket the session serves for its
lifetime.

## Listing peers

Read the registry to see who is running: every `sessions/<pid>.json` whose process is still alive is
a peer. The `name` field is how a workspace manager and the task board address that session; the
`messagingSocketPath` is where a message goes. A dead pid with a live socket file is **not** a peer,
and a live pid with no socket is listed but not yet addressable.

## Messaging a peer

Use the **`SendMessage`** tool, addressing the peer by its socket:

```
to:   "uds:<the peer's messagingSocketPath>"
text: "<your message>"
```

Jack resolves the `uds:<path>` address to the peer's socket and delivers the message frame. The peer
receives it as an inbound session message and may reply to the socket path your own session
advertises — so leave your own inbox bound if you expect an answer.

## When not to use it

Peer messaging is for **another session on this machine**, not for a teammate inside one session and
not for a subagent. If the target is part of your own task, do that work directly.
