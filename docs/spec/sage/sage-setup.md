# Spec: Jack's SAGE brain — first-run setup, governance, and agent onboarding

**Area:** `area::beast` (with `area::config`) · **Issue:** #148 · **Status:** spec — a contract for
the installer and the session bootstrap to implement against
**Nature:** **Jack's own design**, not reference behavior. The observed CLI wires its brain from its
own launcher; Jack bundles its own brain (#147) under its own data root, and this page pins the
**setup and onboarding contract** that bundling owes. Nothing here is captured from a reference run —
it is the operator's design request, stated as a testable contract.
**Companion pages:** `sage-ownership.md` (the name and ownership check this setup relies on),
`sage-client.md` (the tool surface an onboarded agent then uses).

**Authority:** operator request, 2026-10-12 (issue #148):

> *"we need to find a way to guide the user with simple and short steps on the initial setup of SAGE
> and its governance, so agents can indeed communicate inside this SAGE brain, plus onboarding any
> new agents that might be installed after."*

> **Addresses in this page are documentation-range only** (`127.0.0.1`, `192.0.2.0/24`). The
> operator's real node address is never written here.

---

## 1. The design rule — two flows, both short

There are exactly **two** flows, and each must be short enough that a user reaches a working brain
without reading documentation. If a flow needs a page of prose, the flow is wrong.

| flow | when | the user's job |
|---|---|---|
| **first run** | a fresh install, brain never set up | type `jack` — that is all |
| **onboarding an agent added later** | a new role/session appears after setup | nothing, or one command |

Everything a first run does is **defaulted**. Anything that cannot be defaulted is asked **once**,
and the answer is recorded so it is never asked again.

---

## 2. First run — the common case asks **zero** questions

A user who installs Jack and types `jack` reaches a working brain with **no input beyond `jack`**.

**Contract — on first run Jack, unattended:**

1. starts its own node under **its own data root** (the bundling contract, #147), using the
   ownership sentinel and attach-or-start from `sage-ownership.md` §2;
2. **mints this session's agent identity** and registers it on the local node;
3. prints **one line** saying what it did and **where the data lives**.

The number of questions asked in the common case is **zero**. That is asserted by the gate (§5), not
described.

### 2.1 Governance defaults — what the user decides, and nothing more

Governance exposes only the three decisions the user genuinely owns. Each has a default that is
correct for a private, local brain, so a user who answers nothing still gets one:

| decision | default | rationale |
|---|---|---|
| who can read/write this brain | **this machine's Jack sessions, nobody else** | a brain is a private store; sharing is opt-in |
| whether anything leaves the machine | **no** | no egress unless the user turns it on |
| where the data lives, and how to wipe it | **one command, and stated up front** | a memory you cannot reset is a memory people will not trust |

The wipe command must **actually empty the brain** (gate §5), not merely hide it.

---

## 3. Onboarding an agent added later

A role or session that appears **after** setup joins the **same** brain **without re-running setup**.

**Contract:**

- Jack **mints the new agent's identity**, **registers it**, and makes it **addressable** by the
  others — as one command, or automatically on first start with a line saying it happened.
- No **manual key copying** and no **config edit** is part of onboarding. If either is required, the
  onboarding is not finished.

### 3.1 Distinct identity is the property that must hold

Each agent's identity is **distinct**. This is the property the fleet has already been burned
missing: sessions that share one identity **contend on a signing fence**, and the board cannot tell
them apart — so *"it works"* and *"they all collide"* look identical until you look closely.

**Contract:** each agent has its **own** key path. Two agents sharing one key path is a **bug**, not a
supported configuration. The gate asserts the key paths **differ** (§5).

---

## 4. What "agents can communicate" must mean

Stated concretely, so "it works" is measurable. Agent **A** and agent **B** are two Jack sessions on
one brain:

1. **A** creates a task for **B**;
2. **B** sees that task in **its own** backlog, and **no other agent** sees it as its own;
3. **B** moves the task to done;
4. **A** can tell that **B** did so.

If any step needs manual key copying or a config edit, communication is not finished (§3).

---

## 5. The gate — measured, not described

A fresh machine state (no existing data root) must satisfy every line. Each is an **assertion**, not
a description:

- **zero questions** — a fresh state reaches a working brain with no user input beyond `jack`, and the
  count of questions asked is **asserted to be zero**;
- **later agent joins** — a second agent added afterwards can be addressed by the first **without
  re-running setup**;
- **wipe empties** — the wipe command empties the brain, shown by a recall returning **nothing** where
  it previously returned something;
- **distinct identities** — each agent's key path **differs** from the others' (asserted directly,
  because sharing one is the failure that looks like success).

Each assertion is pinned as a tracked `pending` conformance case
(`conformance/fixtures/sage/sage-setup-*.meta.json`): listed and counted by the runner today and
flipping from counted to verified only when a test runs the behaviour — never asserted as a false
PASS. As of `3433aa1b` (2026-10-20) none is implemented or exercised: #147, which the cases named as
their activation dependency, closed on 2026-10-20 (node lifecycle landed; its per-session identity
requirement was superseded by #238). The four cases are routed to jack-core as #259 (zero
questions), #260 (later agent joins), #261 (wipe empties) and #262 (distinct identities). Assertion
4 conflicts with #238's recorded "one key per user" ruling, so #262 is **DECLARED-CONTRADICTED**,
not missing work: it needs an operator revision of this assertion or a reopening of #238 before it
can be implemented.

---

## 6. Non-coverage

Setup and onboarding **only**. This page does not cover multi-machine or federated brains, and it
does not change what agents do once they can talk (that is `sage-client.md`).
