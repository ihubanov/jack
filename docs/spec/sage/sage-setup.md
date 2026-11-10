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

The wipe command must **actually empty the brain** (gate §5), not merely hide it. Since #436 the
task board is Jack's own store, so `sage wipe --yes` empties it too and re-arms the one-time SAGE
task migration (`LocalTaskStore::reset`).

### 2.2 The embedding tier — probed, not asked (#226)

Recall has two modes: semantic (an embedder is behind the node) and **keyword-only** (token
overlap). The second mode is a valid state, but only if the product **says** it is in it — a report
that always claims `semantic_only` makes a degraded brain indistinguishable from a working one (the
#217 defect class). The contract:

1. **The installer probes; the user is not asked.** If an OpenAI-compatible base is named
   (`JACK_EMBED_URL`) and its `/v1/models` answers, the install records the **base URL** and the
   **model it serves** in `<prefix>/etc/jack/embed-managed.json` — next to the judge's managed
   config, and never baked into the artifact (`ops/sage-bundle-gate.sh` rejects a baked endpoint).
   `install.sh:238-282` writes it; an existing record is the user's and is kept.
2. **No reachable endpoint ⇒ no record, and a loud line.** The install says recall will be
   KEYWORD-ONLY rather than guessing an endpoint.
3. **The runtime adopts the record only when the env is unset.** `HttpSageConfig::from_env`
   (`crates/jack-sage/src/wire.rs:486-503`) fills the embed URL from the record; the env still wins.
   An absent, unreadable, or URL-less record means *no embedder* — tested by
   `the_install_record_is_adopted_only_when_it_names_a_url`.
4. **The envelope reports the mode it actually ran in.** `semantic_degraded` / `recall_mode` are
   derived from whether an embedder is configured (`wire.rs:541-543`), not hardcoded.

**Status (2026-10-22): DONE for the probe + record + report halves.** **REMAINING — jack-spec, next
wave:** the reranker reuse half of #226 (`SAGE_RERANK_*`: reuse an engine/model already present
instead of fetching 635 MB, and a configured fallback for the `managed` refusal). It needs a
consumer on the spawn side (`crates/jack-cli/src/sage_node.rs` sets six env vars and none of the
`SAGE_RERANK_*`), which is a design decision this page does not pre-empt.

---

## 3. Onboarding an agent added later

A role or session that appears **after** setup joins the **same** brain **without re-running setup**.

**Contract:**

- Jack **mints the new agent's identity**, **registers it**, and makes it **addressable** by the
  others — as one command, or automatically on first start with a line saying it happened.
- No **manual key copying** and no **config edit** is part of onboarding. If either is required, the
  onboarding is not finished.

### 3.1 One signing key per user is the property that must hold

The fleet has already been burned by identity: sessions that share one identity **contend on a
signing fence**, and the board cannot tell them apart — so *"it works"* and *"they all collide"* look
identical until you look closely.

**Contract (operator ruling, 2026-10-21 — "One key per user"):** a user has **one** signing key. Jack
mints it once under its own data root (`crates/jack-cli/src/sage_node.rs:1828`) unless
`SAGE_AGENT_KEY` already names a key (`crates/jack-cli/src/sage.rs:920`), and never overwrites an
existing key (`jack_sage::ensure_agent_key`, `crates/jack-sage/src/wire.rs:1025`). Concurrent sessions
therefore sign with the same key — cryptographically indistinguishable at the wire — and they contend
for it. Sessions are distinguished by their **minted registration** (the agent name), never by the
signing key: sharing the key is the design, and the fence serializes the writes it would otherwise
race.

**An inherited `SAGE_AGENT_KEY` is only the key of an install that owns it (#523).** The env follows
the shell, not `$HOME`, so a scratch-`HOME` (isolated, #509) run can inherit the operator's
`~/.jack/sage/agents/jack/agent.key`. That principal was never admitted by the fresh node — whose
genesis seeded a DIFFERENT companion — so `register` creates it `pending_review` and the first write
is refused `principal_pending_review`. An isolated install therefore honours `SAGE_AGENT_KEY` only
when the file is under **its own** SAGE data root; otherwise it signs as its own companion and names
both paths once (`sage_node.rs:1003-1041`). A normal install keeps the shipped env precedence.

The defence is shipped, not promised: at most **one write in flight per process**
(`crates/jack-sage/src/wire.rs:674-677`; the lock is taken at `:936-939`), and across processes the
**fence** is handled by an identical-call held-retry at 2/4/6 s
(`crates/jack-sage/src/wire.rs:687`, retry loop `:949-960`). §5 asserts this contract, not distinct
per-agent key paths.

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
- **one key per user** — after setup the user has exactly **one** signing key under Jack's data root,
  minted once and never overwritten; concurrent sessions resolve to that same key and contend on its
  fence (operator ruling, 2026-10-21: "One key per user"). The gate does **not** assert distinct
  per-agent key paths — that shape contradicts the ruling.

Each assertion is pinned as a tracked `pending` conformance case
(`conformance/fixtures/sage/sage-setup-*.meta.json`): listed and counted by the runner today and
flipping from counted to verified only when a test runs the behaviour — never asserted as a false
PASS. As of `3433aa1b` (2026-10-20) none is implemented or exercised: #147, which the cases named as
their activation dependency, closed on 2026-10-20 (node lifecycle landed; its per-session identity
requirement was superseded by #238). The four cases are routed to jack-core as #259 (zero
questions), #260 (later agent joins), #261 (wipe empties) and #262 (one key per user). Assertion 4's
old "distinct identities" shape was **DECLARED-CONTRADICTED** against #238 and is now **RULED**: on
2026-10-21 the operator confirmed one key per user (recorded in `docs/operator-decisions.md` via
!547). The shipped design is therefore correct, and "distinct per-agent identities" is **non-coverage**
of Jack — not an obligation owed by #147. #238 stays closed and unchanged.

**Platform scope (2026-10-28, #357).** Assertion 1's shipped test is measured GREEN on linux and
**RED on darwin** at `crates/jack-cli/tests/sage_setup.rs:192:5` — setup *completes*, but the
`node_alive_seen` check fails because its liveness probe reads `/proc/{node_pid}` (`:145`), a path
darwin does not have. The darwin cure is owned by #357 S2/S5; the measurement and its CI job ids are
declared in `docs/provenance/sage/259-zero-question-setup-test.md`. Nothing above is weakened: this
scopes a measurement, it does not relax the contract.

---

## 6. Non-coverage

Setup and onboarding **only**. This page does not cover multi-machine or federated brains, and it
does not change what agents do once they can talk (that is `sage-client.md`).
