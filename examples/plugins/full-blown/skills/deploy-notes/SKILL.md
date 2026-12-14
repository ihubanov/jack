---
name: deploy-notes
description: How this tree records and looks up deployment notes, and where they live.
---

# Deploy notes

Deploy notes belong in SAGE under the `deploy` domain, one memory per deploy: what changed, what
the check was, and what to watch. Nothing goes in a file — a note in a file is invisible to recall
next session, which is the only moment it matters.

## Writing

Recall the domain first so a repeat deploy is an update rather than a twin:

    sage_recall("deploy notes", domain: "deploy")

Then write, naming the domain explicitly:

    sage_turn(topic: "deploy", observation: "…")

## What NOT to store

- The commit list — it is in git, and recall is shorter than a log.
- Anything with a credential in it; keys go in the environment and the note names the variable.
