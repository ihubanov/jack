---
name: team
description: Work as one named session in a team — coordinate through the teammate bus.
---

# Team — coordinating inside a session group

A **team** is a set of named sessions that work on one task together. Each session has a **name**
(the identity a workspace manager and the board address it by) and can send a message to another
member over the shared bus.

## Sending to a teammate

Use the **`SendMessage`** tool with the teammate's name or address as the target and your message as
the text. The teammate receives it as an inbound message attributed to the **sender**, so it can tell
a peer's message from something the user typed — and it can reply along the same channel.

```
to:   "<teammate name, or a uds: address>"
text: "<what you need from them>"
```

## Working as a member

- Keep your own **name** stable for the session's life — it is how others find and address you.
- Address one teammate at a time; a message that names no target is not a broadcast.
- When you are the one coordinating, hand each teammate one **self-contained** piece of work and
  collect the results; do not rely on a teammate seeing work you did not send it.

## When not to use it

The bus is for **sessions in the team**, not for subagents inside your own session and not for other
machines. Work that belongs to one session should stay in that session.
