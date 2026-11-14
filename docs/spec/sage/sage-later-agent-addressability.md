# Spec: what "addressable" means for an agent added later — and what one key per user forbids

**Area:** `area::beast` (with `area::sage`, `area::peer`) · **Issue:** #260 (§148 §5.2) · **Status:**
RULED — the per-agent-principal reading is **non-coverage**; the contract below is what Jack owes
**Nature:** **Jack's own design**, reconciled to observation. The mechanism claims are OBSERVED in
`sage-lane-identity.md`; the Jack-side rules are this page's contract. No reference source was read.
**Companion pages:** `sage-setup.md` (§3 onboarding, §5 the gate), `sage-lane-identity.md` (§2 identity,
§4 board scope, §6 the two boards), `sage-client.md` §5.1 (#436).

> **Why this page exists.** §5.2 says *"a second agent added afterwards can be addressed by the first
> without re-running setup"*. Read as *a distinct SAGE principal per agent*, that is impossible under
> the operator ruling and is #262's DECLARED-CONTRADICTED shape. This page states the achievable
> reading, names the axis that carries each guarantee, and records what is **not** achievable so a
> later reader never mistakes "the session joined" for "the agents are distinct" (`sage-setup.md` §3.1).

---

## 1. The contract at a glance

| # | Axis | What is achievable under the ruling | Evidence |
|---|---|---|---|
| 1 | **SAGE principal** | **One** principal per user. A later agent joins it; it cannot get its own. | `crates/jack-sage/src/wire.rs:427`; `docs/operator-decisions.md:1030` |
| 2 | **SAGE-side board** | Scope is per-`assignee`, but every Jack session *is* the same assignee — so it does not separate sessions. | `sage-lane-identity.md` §4 (OBSERVED) |
| 3 | **Jack-side board** | Served **locally**; no SAGE identity involved. Addressability here is a **local** concern — and today the store has **no** per-lane partition. | `crates/jack-cli/src/sage.rs:644-648` |
| 4 | **Peer bus** | Genuinely **per-session** addressable: keyed by **pid**, named by `--name`. | `crates/jack-peer/src/registry.rs:47`; `crates/jack-cli/src/peer.rs:266` |

**The rule:** *addressability* is a property of axis 4 and (once partitioned) axis 3. It is **never** a
property of axis 1. Keying anything off a per-agent SAGE identity is the #262 error.

---

## 2. What is not achievable — state it, do not soften it

- **No second SAGE principal for a later agent.** `agent_id` **is** the signing key
  (`crates/jack-sage/src/wire.rs:427`), there is one key per user
  (`docs/operator-decisions.md:1030`), so every session of a user is the same principal. A distinct
  principal for a later agent is **impossible** — that is #262's contradicted shape, not a gap in #260.
- **`JACK_SAGE_ROLE=<lane>` cannot create a lane principal.** A role string is not an identity
  (`sage-lane-identity.md` §2.1). Do not re-attempt this as the §5.2 fix.
- **The SAGE-side board cannot separate two Jack sessions**, because its scope is per-`assignee` and
  both sessions are one assignee.
- **The registered name is not a fallback discriminator.** Names are write-once (§2.2, OBSERVED) and
  **not unique** (§2.3, OBSERVED). Never key a record off the name.

**Consequence — pin this:** *"a later-joined agent has its own identity"* is **not** a Jack obligation.
It is non-coverage, in the same sense `sage-setup.md` §5 already records for assertion 4.

---

## 3. The name is the user's, and a lane must be told when it is not its own

Under one key per user the first-ever registration names the **whole user**. Later lanes share that
name, and because the name is write-once the node keeps it. So a lane launched as `jack-dev` on a key
that already holds `jack` is accepted **as `jack`**.

Until #260 this was **silent**: `classify_register` mapped every `200/201/202/409` to `Registered`
(`crates/jack-sage/src/wire.rs:3534`) without comparing the name the node echoed against the one asked
for, and `registered_name` had **no reader** under `crates/`. "Registered as jack-dev" and "silently
still jack" were the same output — and the first is false. That is the collision §3.1 forbids.

**The rule now:** an accepted enrollment whose echoed `registered_name` differs from the requested name
is `Enrollment::NameMismatch { requested, registered }` (`crates/jack-sage/src/wire.rs:3482`), computed
by `registered_name_body` (`:3630`) and surfaced once by `enrollment_warning`
(`crates/jack-cli/src/sage.rs:727`). It is deliberately **not** `Rejected`: nothing was refused and
writes work. It is permanent, so the pre-activation grace arm must not swallow it
(`crates/jack-cli/src/sage.rs:711`) — the same reasoning that puts Root before grace.

**Failure to warn is attested by controls, not by tone:** a matching name stays silent, a body with no
`registered_name` stays silent (an absent field is not a mismatch), and an empty name is absent.

---

## 4. What "addressable" must mean, per #148 §4

§4 defines communication by four steps. Each is graded on a **named axis**, and the axis is the point:

| §4 step | Axis that can carry it | Achievable today? |
|---|---|---|
| 1. A creates a task for B | local store, **with a target field** | **NO** — `create()` stamps no owner (`crates/jack-tasks/src/lib.rs:506-550`) |
| 2. B sees it in its own backlog, nobody else does | local store, partitioned | **NO** — `list()` filters only by `domain` (`:481-496`) |
| 3. B moves it to done | local store, ownership-checked | **NO** — `advance()` matches on `memory_id` alone (`:558`) |
| 4. A can tell | shared document | **YES** — one shared board; A reads the status change |

**Stated plainly:** step 4 works *because* there is no partition, which is exactly why steps 2 and 3
fail. A single shared board is not a degraded form of "B's own backlog"; it is a different contract.

The implementable deliverable is therefore a **Jack-side schema change**, not a SAGE enrollment: a lane
field on the local rows, a lane filter on `list()`, and an owner check on `advance()`. That mints no
key, so it needs **no** operator ruling — it is Jack's own design. **It is not implemented here**; this
page records the design so the follow-on does not have to rediscover it.

---

## 5. The peer bus — the axis that *is* per-session

A later Jack is addressable **as a process**, today, with no setup re-run:

- each session writes `<config-home>/sessions/<pid>.json` with `messagingSocketPath` and, with
  `--name <n>`, a display `name` (`crates/jack-peer/src/registry.rs:22-50`);
- `ListPeers` keeps only entries whose **pid is running** (`:97`), so a dead session is not addressable
  and a live one is;
- `SendMessage to:"uds:<messagingSocketPath>"` routes to it.

**`agentId` is deliberately `None`** in that entry (`crates/jack-cli/src/peer.rs:266`): the peer registry
carries **no** SAGE identity, by design. That is the clean proof that per-session addressability neither
needs nor may borrow a SAGE principal.

---

## 6. What ships for §5.2, and its non-coverage

`crates/jack-cli/tests/sage_later_agent.rs` drives the shipped `jack` and measures the same-identity
reading: a later session attaches to the same node, signs the same `X-Agent-Id`, renders the same task,
and prints a one-line join notice — no setup re-run, no second key, no config edit. Its negative control
proves the stand-in keys the board on the agent header.

**Declared non-coverage (unchanged):** §4 steps 1-3 are not driven; "A creates a task for B" is not
expressible on the local store as it stands; the real bundled node is not exercised; and the
`NameMismatch` body is exercised against the fixture shape, not against every node version — a version
that omits `registered_name` stays silent by the conservative rule in §3.

---

## 7. What an implementation must match

1. **Never mint a second key** to make a later agent "addressable". One key per user
   (`docs/operator-decisions.md:1030`).
2. **Treat "a later agent" as a later session of the one identity** for anything SAGE-shaped.
3. **Never key off the registered name** — write-once and non-unique. Use `agent_id` for a SAGE id and
   pid for a session.
4. **Tell a lane when it is not the name it asked for.** Silence there is a false success.
5. **Do not claim §4 steps 1-3.** Add the partition before asserting it.
6. **Say which axis a claim is on**, in every row and every test name.

---

## 8. Revision

2026-11-11 — first writing (#260). Records the achievable reading of #148 §5.2 under the operator
ruling of 2026-10-21 (`docs/operator-decisions.md:1030`); states that a distinct SAGE principal for a
later agent is **not** achievable and is #262's contradicted shape; names the peer bus as the
per-session axis; specifies the `NameMismatch` honesty rule now implemented; and records that the local
task store carries **no** per-lane partition, so #148 §4 steps 1-3 are unmet. No new requirement is
introduced beyond #148 §4-§5 and the ruling.
