---
name: sage-federation
description: Federate your SAGE brain with someone else's — host a federation, join one as a guest, or narrow what a peer or agent may read and write — with the user clicking every grant.
---

# Federating a brain

Federation connects **your** brain to **someone else's**, pairwise. It is not a shared server and not
a hub: each user keeps their own brain, and a federation is one agreed connection between two of
them. An org hub is a peer, never the transport — pointing the node at a hub loses every local
record, because the ownership rule admits neither a local sentinel nor a pinned identity for another
machine (`docs/spec/sage/federation.md` §2, §4).

Start from the node's **actual** state, not from a description of it. A tour that opens on
"you will click here" while your node is already federated teaches the wrong thing.

## The one rule: the user decides

You drive a browser; the user drives the decisions.

- **Never type a secret** for them — the passphrase, a pairing code, a token.
- **Never approve a join or a grant** on their behalf. Every accepted peer and every access level is
  their click. A guided tour that quietly clicks for them hides what was consented to.
- Drive with the **presenter**: **guided** by default (spotlight, arrow, one caption per step; the
  user clicks), **demo** only if they say "do it while I watch". Say which mode you are using the
  first time — the difference is the whole contract.

## Which path

Ask which of the three they want, then take only that one:

| Want | Route |
|---|---|
| **Host** — let a peer join them | create the join route, then hand it over |
| **Guest** — join someone else | enter the host's route, then confirm |
| **Narrow** — change who may read or write | the per-agent access page |

The pages are the node's own dashboard: `/dashboard/network/join/host`,
`/dashboard/network/join/guest`, `/dashboard/network/access/agents`, and `/dashboard/federation/…`
for the connections list. `/dashboard/governance/proposals` where the node uses governance. The
`/brain` view and `/links` (the connections page) are the slash commands for the same surface.

## What is actually shared

Before anything is clicked, say which of these the user is choosing between — weakest first
(`docs/spec/sage/federation.md` §6):

1. **nothing** — the default; unconnected and unshared.
2. **a recall** — a peer's query can be answered from their side, results returned.
3. **a holder** — their rows may be read as reference.
4. **a writer** — their agent may write rows into their own domain.

Privacy is a **domain** question, not a per-memory gesture: a federated recall should carry an
explicit domain (gap G1 — unscoped otherwise). And offboarding is **forward-only** — revoking a peer
stops future traffic but does not retract rows already exchanged (gap G3). Say both out loud.

## Afterwards

Verify through the node API that the connection is listed and that the agent has the intended
access, then summarise what changed in one or two lines. If a grant did not take, say so plainly
rather than declaring the walkthrough finished.

Close the temporary browser when the tour ends — it is a throwaway profile, not the user's own
window.
