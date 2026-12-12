# Spec: Jack's SAGE brain — the name and the ownership contract

**Area:** `area::beast` (with `area::config`) · **Issue:** #207 (ruling) · **Status:** spec — a
contract for jack-core to implement against
**Authority:** operator ruling, 2026-10-12 (note 6661 on #207):

> Jack reads **no vendor-shared name** for its brain — `SAGE_API_URL` goes, and any surviving opt-in
> is `JACK_SAGE_URL` through `jack_config::env_first_set`; and the ownership check runs on **every
> path**, including the explicit opt-in, **refusing loudly and naming the address** when the node is
> not provably Jack's own.

> **Addresses in this page are documentation-range only** (`192.0.2.0/24`, `198.51.100.0/24`,
> `203.0.113.0/24`). The operator's real node address is never written here.

---

## 1. The name — Jack's brain reads no vendor-shared variable

`SAGE_API_URL` is **the observed CLI's** variable. Any process an observed-CLI session spawns inherits it,
so a `jack` run from inside such a session silently pointed at **the observed CLI's** brain. That is
exactly what #207 measured and the operator forbids.

**Contract:**

- **`SAGE_API_URL` is removed.** Jack does not read it, for its brain or anything else.
- Jack's **own** opt-in is **`JACK_SAGE_URL`**, resolved through
  **`jack_config::env_first_set`** (the `JACK_*`-first precedence chain) — never a bare
  `std::env::var` of a vendor name.
- With `JACK_SAGE_URL` **unset**, Jack uses its **own** node via `sage_node::ensure()`
  (attach-or-start) — unchanged.

## 2. The ownership contract — "provably Jack's own"

Ownership is decided by **Jack's own sentinel**, never by "something answered".

### 2.1 The sentinel

`<config home>/sage/jack-node.json` — written **only** by Jack, **only** when Jack starts a node. It
records the node Jack started:

```json
{ "addr": "127.0.0.1:19202", "pid": 4821, "ports": { "rest": 19202, "tls": 19203, "cmt_rpc": 19204, "cmt_p2p": 19205 } }
```

| field | meaning |
|---|---|
| `addr` | the `host:port` the node answers on — the address a read is judged against |
| `pid` | the node process Jack started |
| `ports` | the full port set the node bound (all chosen at START; none is a hardcoded constant) |

### 2.2 The test — `node_is_jacks`

A node at address `A` is **provably Jack's own** iff **all three** hold:

1. the sentinel **exists** and parses;
2. the sentinel's `pid` is **alive** (`/proc/<pid>` exists);
3. the sentinel's `addr` **answers** (a connect succeeds).

Anything less is **not** provably Jack's — regardless of who answers, and regardless of **what the
answer looks like**. An empty board and a full board are equally non-evidence of origin.

### 2.3 What Jack does — by case

| sentinel | addr answers | verdict | Jack does |
|---|---|---|---|
| **absent** | — | not provably Jack's | **START its own node** (attach-or-start); the sentinel is written as the node comes up. Never attach to a listener just because one is up. |
| **present**, `pid` **dead** | a listener answers `A` | **foreign brain** | **REFUSE**, loudly, **naming the address `A`**; do not attach. |
| **present**, `pid` **alive** | `A` answers | **Jack's own** | attach. |
| **present**, `pid` **alive** | `A` **silent** | unhealthy | fail loudly, naming the address; do not attach elsewhere. |

### 2.4 Every path, including the opt-in

The check in §2.2 runs on **every** path that reaches a node — the default (`sage_node::ensure()`)
**and** the explicit opt-in (`JACK_SAGE_URL` set). Setting the opt-in **does not** bypass ownership:
a node pointed to by `JACK_SAGE_URL` is used **only** if it is provably Jack's own by §2.2;
otherwise Jack **refuses**, naming the address. (A deliberate external node is still a node Jack must
be able to prove it owns — via a sentinel at Jack's config home naming that address with a live pid.)

---

## 3. Testable statements (for the gate)

Each is stated so a check can be written against it, with documentation-range addresses:

1. **No vendor read** — with `SAGE_API_URL=http://192.0.2.10:19100` set and `JACK_SAGE_URL` unset,
   Jack reads its **own** node; it never connects to `192.0.2.10:19100`. (Grep + a socket assertion.)
2. **Opt-in is Jack's name** — `JACK_SAGE_URL=http://127.0.0.1:19202` is honoured **only** when the
   sentinel at the config home names `127.0.0.1:19202` with a live pid that answers.
3. **Foreign refusal** — a listener at the sentinel's `addr` with the sentinel's `pid` **dead** →
   the read **refuses**, and the refusal text **names the address**.
4. **Non-default never attaches by presence** — sentinel absent, a listener up at some address →
   Jack **starts its own** node; it does not attach to the listener.

---

## 4. Non-coverage

Defines the name rule and the ownership contract only. It does **not** implement the change
(jack-core), does **not** decide external-node governance, and does **not** re-measure the #207
contamination — that is the audit on **#185**. Multi-brain and federated topologies are
`docs/spec/sage/federation.md` (#71), which uses this page's rule and keeps a hub a *peer* rather
than a transport.
