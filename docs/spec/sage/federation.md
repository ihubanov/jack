# Spec: federated brains — the supported topology, and what may cross

**Area:** `area::beast` (with `area::config`) · **Issue:** #71 · **Status:** spec **proposal** — the
operator decides the topology from this page
**Nature:** one half is **measured** (what Jack sends, what the ownership rule admits, what the
node's wire surface accepts); the other half is **design** (which topology is supported). Every
claim is tagged with how it was established. Nothing here is captured from a reference run against
a federated pair — **no peer has ever been engaged from this codebase**, and §8 says so plainly.
**Companions:** `sage-client.md` (the recall surface these fields belong to), `sage-ownership.md`
(the ownership rule §3 must fit), `sage-setup.md` (single-brain setup, whose §6 non-coverage this
page ends), `sage-memory-gate.md` (what is admitted before a memory can be shared at all).

**Authority:** operator requirement, 2026-11-23 (KAI-online):

> *"each user's sandboxed Jack has its own SAGE brain; the brains must be FEDERATED so analyst A's
> committed org-level knowledge is recallable by analyst B, while private memory stays private."*

> **Addresses in this page are documentation-range only** (`127.0.0.1`, `192.0.2.0/24`,
> `198.51.100.0/24`). No operator host is written here.

---

## 1. The problem, stated exactly

One brain per instance is already the model (`sage-ownership.md`: an instance uses only a node it
can *prove* is its own). Federation asks for something the ownership rule did not anticipate: a
second brain that is **not** Jack's own, holding knowledge Jack is allowed to *read across to*.

Two requirements pull in opposite directions and the whole page is about holding both:

| requirement | pressure |
|---|---|
| **org knowledge is shared** | a recall must be able to reach beyond the local node |
| **private memory stays private** | a private record must never be *returned by* a peer, and ideally never leave |

SAGE federates at **domain** granularity (§4). A per-memory "share this" switch does not exist in
v11.25.9 — so the honest design is not "mark some memories shareable", it is **"keep the two
classes in different domains, and make the boundary a place the transport cannot cross."**

## 2. What ships today (measured)

All of the following was read at `c409013e2` and is pinned by the repo's own tests; it is the only
federation machinery that exists.

| thing | state | where |
|---|---|---|
| `scope`, `federated`, `federate_chains` on a recall | **carried to the wire** (#683) | `RecallRequest` (`crates/jack-sage/src/request.rs:70-79`), carried into the body struct (`wire.rs:762-772`) |
| a single carrier both lanes read | `FederationSend` — all-`None` is byte-identical to the pre-#683 body | `wire.rs:471-479`, `insert_into` `:508-520` |
| the opt-in | `JACK_SAGE_FEDERATION` = the configured scope; **unset = local** | `wire.rs:425,443`, `federation_scope_from` `:430` |
| the pre-check | `GET /v1/dashboard/health`, `chain.peers`; `0` peers ⇒ degrade | `resolve_federation` `wire.rs:2261-2284` |
| the degrade | one `--debug` note, recall still runs **local**, never an error | `federation_degrade` `wire.rs:537` |
| the node's own refusals | `Federation disabled`, `federation transport is disabled` | `wire.rs:452-458` |
| pinned remote admission (#691) | a `https://` node is admissible iff it proves a **pinned** identity | `owns_url` → `node_verdict` (`sage_node.rs:2930-2953`), `RemoteVerdict::Pinned` (`remote.rs:95-97,135`) |

**Two consequences follow, and they are the load-bearing ones.**

**(a) The default is off, and *off* means byte-identical.** With `JACK_SAGE_FEDERATION` unset the
body carries no federation key at all — not an empty one. The existing test
`federation_off_sends_nothing_new_even_when_the_caller_asks` (`wire.rs:8295`) proves the arm is
unconditional: a caller asking for `federated` still gets a local body.

**(b) A federated recall is only sent by a node that says it has peers.** `resolve_federation`
refuses to send the ask when `chain.peers` is `0`, and degrades instead. So "federation on" never
means "a remote hop is attempted"; it means "attempt one if this node has somewhere to go".

## 3. Fit against the ownership rule

The ownership rule (`sage-ownership.md` §2.2/§2.4) decided a node is Jack's own iff the local
sentinel parses, its pid is alive, and its address answers. #691 widened the *admission* without
weakening the rule: an `https://` URL is admitted on a **pinned identity** instead, and every
refusal arm names the address and the mismatch (`remote.rs:144-175`).

Both halves are structural, not policy — and **neither can be satisfied by a hub**:

- the local arm compares against `<config home>/sage/jack-node.json` and probes `/proc/<pid>`, which
  only exist on the machine Jack runs on;
- the pinned arm requires the operator to have *pinned* that node's key locally.

From this exactly one shape follows:

> **Each instance's transport target is its own node. A hub is a peer OF that node — never the
> transport.** `JACK_SAGE_URL` must never point at the hub.

Pointing `JACK_SAGE_URL` at a hub is not merely discouraged: an unpinned one is refused by name, and
a pinned one becomes the **only** brain Jack can reach, which loses every local record. A hub reachable
only as a peer keeps both.

Under #691 a hub *can* also be pinned and used as a read-only transport — that is a shape the rule now
permits and this page treats as a **variant**, not the default (§5B).

## 4. The privacy unit is a domain, not a memory

This is the part the requirement does not state and the design has to.

Jack writes into **sub-domains of one base**: `facts_domain()`, `tasks_domain()`,
`observations_domain()` are `"<base>.<leaf>"` (`wire.rs:154-176`), and the base is
`JACK_SAGE_DOMAIN` when set, else the companion's home domain `jack.agents` (`split_base_domain`
`wire.rs:143-150`). SAGE's access model is domain-prefix based (that is *why* the split is by
sub-domain, per the comment at `wire.rs:139-142`).

Therefore:

- **`JACK_SAGE_DOMAIN` is the privacy switch that exists today.** Two bases — one enrolled org base
  and one private base — give two classes of knowledge without any per-memory gesture.
- The switch is **process-wide**: a running session writes all its facts into the one configured
  base. A user does not choose per fact. (A per-memory gesture is #71's third open question and
  remains unimplemented — §7.)
- Re-filing a committed memory *is* possible node-side (`domain_tag` is governance-reassignable;
  the **canonical/admission** domain is what is immutable), so a mis-filed memory is recoverable in
  principle. What is *not* recoverable is **exposure**: a peer that already read a record keeps it.

That asymmetry gives the disclosure default: **private base by default**, because exposure is
forward-only — not because filing is frozen.

## 5. Supported topology

### 5A. Recommended — pairwise, per-user brains, hub as peer

```
   analyst A                     org hub (a SAGE node)                    analyst B
   ┌──────────┐   peer link   ┌──────────────────────┐   peer link   ┌──────────┐
   │ A's node │◄─────────────►│ enrolled, org domain │◄─────────────►│ B's node │
   │ org base │               │ only                 │               │ org base │
   │ priv base│               └──────────────────────┘               │ priv base│
   └──────────┘                                                      └──────────┘
        ▲  Jack A's transport (local, sentinel-proven)                     ▲
```

- Each instance keeps its **own** node as transport, with a private base and an enrolled org base.
- Each node is **enrolled** to the hub as a peer. Enrollment is the handshake, not the policy —
  `sage-fed-enroll-v1` / `-sig-v1` / `-ack-v1` / `-p2p-v1` exist in the node; the RFC's *policy*
  half does not (measured, §8).
- A peer is a **separate listener**. `/fed/*` on the memory port answers `404` — so the transport
  Jack already speaks to is *not* the federation surface, and no existing call changes meaning.

**Why not one shared ledger:** a shared/merged chain is not a SAGE topology. "Shared chain" in the
docs means a shared *domain namespace*, which is a different object. The unit is the pairwise link.

**Why a hub at all:** N pairwise treaties with no common point means every instance must know every
other. A hub is one place to enroll and one place to revoke. It is a convenience and a single point
of failure, accepted as such (§6).

### 5B. Variant — hub also pinned as transport

Enroll the hub *and* pin it, so `JACK_SAGE_URL` points at it. Admitted under #691. Trades local
records for one address to manage. Choose it only where a device holds no knowledge of its own.

## 6. How a private memory is guaranteed never to cross

Four fences, each of which fails closed, and only one of which is behavioural — stated weakest
first so the residual risk is visible:

1. **Not written at all** — a private base is a base no enrollment names. Nothing to leak.
2. **Off by default** — `JACK_SAGE_FEDERATION` unset ⇒ no federation key on the body at all
   (test `federation_off_sends_nothing_new_even_when_the_caller_asks`).
3. **No peers, no ask** — `chain.peers == 0` ⇒ the ask is withheld and the recall degrades to local
   (test `federation_on_with_the_listener_absent_degrades_to_local`).
4. **Scoped recall** — a **federated** recall carries a non-empty `domain_tag`, so the node's fan-out
   can only return rows from the scoped subtree.

**Fence 4 is the one with a hole today, and it is measurable.** The body sets
`domain_tag: request.domain.clone().unwrap_or_default()` (`wire.rs:2029`) and `resolve_federation`
never injects a domain. So a federated recall with **no explicit domain** goes out
`domain_tag: ""`, which is the *unscoped* search — and unscoped means private rows are eligible.
The same hole has a second edge in the local direction: unscoped is deliberate for local recall
(`wire.rs:2024-2028`, sibling sub-domains) and cannot simply be made mandatory everywhere.

Consequence: **private-ness rests on fences 1-3 plus caller discipline until #71's follow-up lands**
(§7, gap G1). A deployment that runs federation on and recalls without a domain has fences 1-3 and
is not *provably* private.

## 7. Open gaps

| id | gap | class |
|---|---|---|
| **G1** | a federated recall with no explicit domain is unscoped, so private rows are eligible | **blocking for private-by-default**; fix is to scope the federated arm to the org base |
| **G2** | no per-memory share gesture; the privacy switch is process-wide (`JACK_SAGE_DOMAIN`) | design; a per-memory gesture is #71's third question |
| **G3** | no cross-node retraction. Revocation is a state machine with **local and remote** legs and no measured retraction — a peer that already replicated keeps the record | **sharpest**; offboarding is forward-only |

G3 is not a bug in Jack: it follows from replication. Any offboarding runbook must say it out loud.

## 8. Failure modes

| failure | blast radius | basis |
|---|---|---|
| **Hub down** | org knowledge only; the local brain keeps answering. The recall degrades with one stated reason and still returns local rows | measured strings (`federation_degrade`, the two degrade tests) |
| **A user leaves** | forward-only: their prior contributions stay at peers, their local copies stay with them; nothing is pulled back | structural (§7 G3) |
| **A poisoned shared memory** | admission controls only — `rejected_domain_scope`, `rejected_write_access`, a bad classification; no bulk derived-withdrawal while lineage is app-v30 and the node is app-v29 | measured (issue findings) |
| **Federation left on by some instances and off at one** | that one is simply local; uniform behaviour needs a fleet setting, not a per-device one | design |

## 9. What is **not** verified

Read this before quoting anything here.

- **No peer link has ever been established from this codebase**, at any version. Every federation
  path is exercised against a stubbed peer in unit tests, never a real node pair.
- `chain.peers: 0` on every read so far; `/fed/*` `404` on the memory port is a live measurement of
  the *absence*, which is exactly why the topology is a proposal.
- **The domain fence (§6.4) is inferred from the write/recall code and the node's prefix access
  model, not observed.** No federated recall was ever run to see private rows stay back.
- **Whether a domain reassignment requires a governance vote is unverified.** A vote mechanism and a
  domain-reassign path both exist; that one requires the other was never shown.
- Enrollment strings (`sage-fed-enroll-*`) are presence in the binary, not an exercised flow.
- Which ports a peer listener uses, and whether enrollment is TLS-only, is **unknown** here.

## 10. The decision owed

1. **A or B?** (§5) — recommended: A.
2. **Is private-by-default confirmed?** Recommended yes, on the forward-only exposure argument (§4).
3. **Does the org base live at the hub or per user?** A is per-user with the hub holding enrolled
   knowledge; B implies a shared base, which weakens fence 1.

## 11. Conformance

`conformance/gates/sage-federation-privacy/` — fences 2, 3 and 4 and the ownership shape, plus the
spec/gate coherence pair: G1 and G3 must still be named on this page while they are open, so the
page cannot quietly drift ahead of the code. Its `--self-test` perturbs each check and requires RED.

## 12. The guide agent (#89) describes this page

The federation guide walks a user through exactly this: confirm the local node first, then enroll
(host or guest), then the access grants — with **this page named as the thing it describes**, so a
change here is a change the guide owes. The guide's own contract is #89; it does not invent a
topology of its own, and its "what stays local" copy comes from §6, not from prose written twice.
