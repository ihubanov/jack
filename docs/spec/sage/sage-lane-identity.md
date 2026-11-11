# Spec: lane identity on the SAGE board — what a lane registers as, how calls are signed, what it may write

**Area:** `area::beast` (with `area::sage`) · **Issue:** #537 · **Status:** M-observation — every claim
is an **execution against a running SAGE node**; no reference source was read
**Observed build:** the running reference launcher reports
`1.0.0-local+g5d70b8000.dirty.20261110 (Claude Code)` — **NOT the held pin `77c04285d` (20261004)**.
The SAGE node it vendors reports `sage-gui v11.23.27 (commit 76ba18d, built 2026-10-20T14:19:24Z,
max-app-v28, auto-vote-v28)`. The pin is **not** advanced by this page.
**Oracles:** (a) a **scratch** `sage-gui serve` on its own `SAGE_HOME` under /tmp and its own ports,
driven by signed HTTP requests from a throwaway-Key Python instrument; (b) the node's own
`--help` / `upgrade status` output; (c) the operator's **live** node probed read-only for the two
header-only refusals (no key read, nothing written). Every run went through
`/tmp/jack-fleet/probe-run`, so the fleet-wide one-run-at-a-time interlock bounded load.
**Fixtures:** `conformance/fixtures/beast/sage-lane-identity-wire.json` (new, this page's capture);
`conformance/fixtures/beast/sage-signing-observed.json` (#108 — the signing canonicalisation this
page **reuses**, not re-derives); `conformance/fixtures/beast/sage-recall-wire.json` + `.log`
(the earlier reference-client capture, cited where it agrees and where it differs).

> **Why this page exists.** Issue #537 says the board is unusable on a Jack lane: `sage_turn` has no
> write RPC, `sage_backlog` returns 403 `Root is not an agent`, and `JACK_SAGE_ROLE=<lane>` does not
> make the lane a principal. The implementing lane needs a written contract — what to register as,
> what to sign, what each route will and will not let a lane do — instead of a bug report. This page
> is that contract.
>
> **It reconciles with #436 on purpose.** Per the #436 ruling (`docs/spec/sage/sage-client.md` §5.1)
> Jack keeps its tasks in its **own** store, and the two task tools are served locally. So there are
> **two boards**, and this page states which one a lane's identity is *for*: the **SAGE-side** board
> is a real, signed, per-agent-scoped API (measured here) that Jack's local store leaves alone; the
> **Jack-side** board is local and needs no SAGE identity at all. §6 draws the line.
>
> **Clean-room.** The node was **run** and its HTTP responses read; no SAGE source and no
> claude-local source file was opened. Anything this page could not make the node do is marked
> **UNMEASURED** — including the issue's own headline 403 body (§7).

---

## 1. The contract at a glance

| # | Axis | Observed rule | Evidence |
|---|---|---|---|
| 1 | **Principal** | A lane's principal **is its Ed25519 public key**. `agent_id` == `X-Agent-Id`, byte-for-byte, in every register/me response. There is no server-assigned surrogate id. | F1, F7 |
| 2 | **Registration** | `POST /v1/agent/register`, signed, body `{"name":"<lane>"}`. `name` required (`400` without it). First call `201 status:"registered"`; repeat `200 status:"already_registered"`. | F2, F11 |
| 3 | **Name is write-once** | A key that registered `jack` and re-registered `jack-other` kept `jack`. `registered_name` is immutable through this route. | F3 |
| 4 | **Names are NOT unique** | Two different keys both registered the name `jack-core`, both `201 registered`. The **agent_id** is the discriminator, never the name. | F9 |
| 5 | **Signing** | Four headers on **every** call: `X-Agent-Id` (64-hex pubkey), `X-Nonce` (16-hex), `X-Timestamp` (unix s), `X-Signature` (ed25519 over `SHA256("METHOD SP path LF body") ‖ BE64(ts) ‖ nonce`). Missing headers → `401` before any route logic. | F10; canonicalisation reused from `sage-signing-observed.json` |
| 6 | **Board read is per-assignee** | `GET /v1/memory/tasks` returns **only rows whose `assignee` is the calling agent_id**. `{"returned","scan_capped","tasks":[],"total"}`. A second registered lane saw `total:0` while the first lane's task was live. | F4, F8 |
| 7 | **Board write has no create route** | `POST`/`PUT /v1/memory/tasks` → **405**. A task is created on `POST /v1/memory/submit` with `memory_type:"task"` + `task_status:"planned"`, and is **auto-assigned to the submitter**. | F5, F6 |
| 8 | **Advance is owner-only** | `PUT /v1/memory/{id}/task-status` `{"task_status":…}`. Owner → `200`. Non-owner → `409 "The task is terminal or not currently assigned to this agent."` | F6 |
| 9 | **No turn write RPC exists** | `POST`/`PUT /v1/memory/turn` → **405**; `GET` → **404 "No memory found with ID turn."** The path is the `/v1/memory/{id}` resource, not a route. Jack's refusal to invent one is correct — there is nothing to capture. | F12 |
| 10 | **Writes need a registered principal** | An unregistered key submitting a task → `403 missing_write_grant` ("Submit to a domain this agent owns…"). It can still *read* an empty board. | F13 |
| 11 | **Policy: one key per user** | **Not an observation of the node — an operator ruling on Jack.** Jack uses the **one** user signing key, enrolled as an **ordinary registered agent**, never a key per lane and never the node's genesis admin. A lane is distinguished by what that registration is *assigned*, not by which key it holds. | `docs/operator-decisions.md:1008-1019`; #539 |

---

## 2. What a lane registers as

### 2.1 The principal is the key (OBSERVED)

The registered `agent_id` in the response **equalled** the `X-Agent-Id` the request was signed with,
for four separate fresh keys across two scratch nodes. A `GET /v1/agent/me` on a key that was never
registered returns `200` with that same key as `agent_id`, `display_name:""`, `on_chain_height:0` —
so the node **knows the key** and only registration turns it into an ordinary agent.

**Consequence — pin this, it is the bug's root:** `JACK_SAGE_ROLE=<lane>` cannot be honoured by
setting a *domain string* on outgoing requests. A principal exists only when `register` is called
**and** every call is signed with the key that was registered. A registration named `"jack"` executed
under a shared key does not create a lane principal — it re-registers that shared key's existing name
(`already_registered`, §2.2) and every lane stays one principal.

**But that is an observation about the mechanism, not a prescription about policy — and the policy is
the operator's, not this page's.** Jack uses **one signing key per user**, enrolled as an **ordinary
registered agent**, never a key per lane (operator ruling 2026-10-18, restated 2026-10-21 at
`docs/operator-decisions.md:1008-1019`: *"One key per user"*, and *"per-session keys are not a goal"*;
open item #539). What the ruling asks for is not a different key per lane but a key that is *ordinary*
rather than the node's genesis admin: on a node whose genesis admin **is** the user key, every request
the lane makes is a Root request and the node refuses it — `GET /v1/agent/me` → `404 "CEREBRUM Root
does not have an ordinary agent profile"`, and `POST /v1/agent/register` → `"CEREBRUM Root cannot
register or update an ordinary agent identity"` (#539). The remedy is therefore node-side identity
separation at init, where the node mints its own Root key and Jack's single user key is enrolled as an
ordinary Member, never a fork of the key.

So a **lane identity is the one registered user key**, and the lane is distinguished downstream by what
that key is *assigned*, not by which key it holds. The §2.3 rule still binds: key any lane-indexed
record off `agent_id`, because names collide.

**Observation:** F1, F7. **Ruling:** `docs/operator-decisions.md:1008-1019`; issue #539.

### 2.2 `name` is bound at first registration and cannot move (OBSERVED)

A key registered `{"name":"jack"}`, then re-registered `{"name":"jack-other"}`: HTTP `200`,
`status:"already_registered"`, `registered_name:"jack"`. The second name was **ignored**.

So a lane that starts life under a name **cannot rename itself** through this route. Reading only the
mechanism, the remedy looks like "a different key" — and that is what the reference's own worker
definitions do (a distinct `SAGE_IDENTITY_PATH` per worker, `sage-first-run-observed.md` §4). **Jack
does not follow that path**: the operator ruling is one signing key per user (#539), so the name this
one key carries is chosen once and is not a per-lane discriminator. A lane is not re-keyed and not
renamed; it is distinguished by what the registration is *assigned* (§2.1, §8 item 1).

**Observation:** F3. **Ruling:** `docs/operator-decisions.md:1008-1019`; issue #539 (§2.1).

### 2.3 Names collide; agent ids do not (OBSERVED)

A **different** key registering the already-held name `jack-core` got `201 status:"registered"` with
a **new** `agent_id`. Two principals, one name.

**Consequence:** any code that keys a lane off the *name* — a ledger, a roster, a cache — silently
merges two lanes. Key off `agent_id`.

**Observation:** F9.

### 2.4 Registration body: what actually lands (OBSERVED, with one UNMEASURED)

| field | required | observed effect |
|---|---|---|
| `name` | **yes** — omitted → `400 {"detail":"name is required.","title":"Missing name"}` | becomes `registered_name`; echoed in the response; immutable (§2.2) |
| `display_name` | no | accepted (`201`) and echoed as `name` in the register response, but the follow-up `GET /v1/agent/me` reported `display_name` = the **ordinary** name. Which field wins is **UNMEASURED** |
| `domains` | no | accepted (`201`, twice, different values) but `GET /v1/agent/me` returned `domains: []` both times — **the supplied domain tags did not land on the identity** |
| `provider` | no | accepted and echoed as `provider:"jack"` in the response |

The **response** is richer than the file's older capture records: `201` with `agent_id`,
`approval_required`, `capabilities`, `clearance`, `name`, `on_chain_height`, `provider`,
`registered_name`, `role`, `status`, `tx_hash`.

**A client must accept `200`/`201`/`202`/`409` as "enrolled."** The reference client's earlier
capture records `202` for this route (`sage-recall-wire.json`); this probe measured `201` (first) and
`200` (repeat). Both are the same node, different call sites in time — a lane that treats only `202`
as success is wrong.

**Observation:** F2, F11.

---

## 3. Signing — the four headers (OBSERVED requirement, canonicalisation reused)

Every route in this page answered `401` to an unsigned request **before** any route logic:

```
GET /v1/memory/tasks   (no headers)  ->  401
{"type":"https://sage.dev/errors/401","title":"Missing authentication headers","status":401,
 "detail":"X-Agent-ID, X-Signature, and X-Timestamp headers are required."}
```

| Header | Encoding | Meaning |
|---|---|---|
| `X-Agent-Id` | 64-hex | the Ed25519 **public key** = the principal (§2.1) |
| `X-Nonce` | 16-hex | per-request nonce (anti-replay) |
| `X-Timestamp` | unix **seconds**, decimal | request time |
| `X-Signature` | 128-hex | Ed25519 over `SHA256("METHOD SP path LF body") ‖ BE64(timestamp) ‖ nonce_bytes` |

The signature **covers method, path (including query string), body, timestamp and nonce** — and
**not** `X-Agent-Id`, because the public key *is* the signer and needs no separate inclusion. This is
the scheme pinned by controlled ablation in `sage-signing-observed.json` (#108: exactly one candidate
in a search over field orders, separators, and encodings reproduced 48/48 recorded signatures). This
page **reuses** it — it does not re-derive it — and the reuse is corroborated here only in the weak
sense that the same scheme produced accepted calls on a different node version.

**Consequence for a lane:** the signing key a lane uses determines *which principal's board it sees*
(§4). Signing with the shared `<SAGE_HOME>/agent.key` while registering under a lane name gives the
lane **nothing**: the board is scoped by `agent_id`, and every lane sharing that key sees the same
one.

---

## 4. The board read — per-assignee, and that is the whole gate

`GET /v1/memory/tasks` (signed) returns:

```json
{"returned":0,"scan_capped":false,"tasks":[],"total":0}
```

A row, once one exists:

```json
{"memory_id":"<uuid>","content":"…","domain_tag":"jack-core",
 "task_status":"planned","assignee":"<64-hex agent id>",
 "confidence_score":0,"created_at":"2026-11-11T11:52:24Z"}
```

**The scoping rule, observed directly:** a registered lane **A** created a task; a **different
registered lane B** reading the same route in the same second saw `{"returned":0,"total":0}`.
Query parameters (`?scope=all&limit=100`) did **not** widen the result.

So `sage_backlog` is not "the board" — it is **this agent's assigned work**. A lane's board being
empty is the *correct* answer when nobody assigned it anything; it is not evidence that the board is
broken. This is the same property the tool-surface page already states (`sage-client.md` §5:
"only tasks assigned to the calling agent id").

**Observation:** F4, F8.

---

## 5. What a lane may and may not write

### 5.1 There is no create route at the board path (OBSERVED)

```
POST /v1/memory/tasks   -> 405 Method Not Allowed
PUT  /v1/memory/tasks   -> 405 Method Not Allowed
```

The board's own URL is **read-only**. A create goes through the memory write path:

```
POST /v1/memory/submit
{"content":"[TASK] …","memory_type":"task","domain_tag":"<lane>","task_status":"planned"}
-> 201 {"memory_id":"…","tx_hash":"…","status":"proposed","task_status":"planned",
        "committed":true,"committed_height":399,
        "embedding_provider":"openai-compatible:gte-Qwen2-1.5B-instruct:1536"}
```

and the resulting row's `assignee` is **the submitting agent's `agent_id`** — observed: the id in
`assignee` equalled the id the request signed as. That auto-assignment is why a created task appears
on the creator's board with no separate claim call.

### 5.2 Advance is owner-only (OBSERVED)

```
PUT /v1/memory/{memory_id}/task-status   {"task_status":"in_progress"}
owner      -> 200 {"memory_id":"…","task_status":"in_progress"}
non-owner  -> 409 {"detail":"The task is terminal or not currently assigned to this agent.",
                   "title":"Task update conflict"}
```

An invalid status value is refused before that: `400 {"detail":"task_status must be one of: planned,
in_progress, done, dropped.","title":"Invalid task status"}`.

**Consequence:** a lane can advance only work assigned to it. "Claim an unassigned task" is **not**
exercised here — every task this probe created was auto-assigned on submit, so an
unassigned-then-claim transition was never reached. That is **UNMEASURED** (§7).

### 5.3 Writes require a registered principal (OBSERVED)

An **unregistered** key submitting a task:

```json
403 {"detail":"This memory write is blocked by effective access policy.",
     "reason_code":"missing_write_grant",
     "remedy":"Submit to a domain this agent owns. If shared management is intended, ask a local
               Root or Admin to place the principals in an Access Group and explicitly select
               Read + write or Read + write + modify; CEREBRUM has no direct level-2 grant editor.",
     "retryable":false,"title":"…"}
```

Reads still succeed (`200` with an empty board). So registration is not a *read* prerequisite — the
board is empty-and-200 for any signed key — it is a **write** prerequisite and a *non-empty board*
prerequisite.

### 5.4 An observation is not a task (OBSERVED)

`POST /v1/memory/submit` with `memory_type:"observation"` and the same `domain_tag` committed
(`201`) but did **not** appear on the board (`total` stayed `0`). Only `memory_type:"task"` rows are
board rows.

**Observation:** F5, F6, F13, F14.

---

## 6. Reconciliation with #436 — which board a lane identity is for

Per the operator ruling #436 (`sage-client.md` §5.1), **Jack's tasks live in Jack's own store**
(`jack-tasks::LocalTaskStore`), the two task tools are intercepted locally, and
`POST /v1/memory/submit` with `memory_type:"task"` plus `PUT /v1/memory/{id}/task-status` were
**removed from `jack-sage`**. This page does not contradict that. The two boards are different
objects with different requirements:

| | SAGE-side board (measured here) | Jack-side board (#436) |
|---|---|---|
| Transport | signed HTTP to the node | a local JSON document |
| Identity needed | **yes** — a signed `agent_id`; writes need a registered principal (§5.3) | **none** — no SAGE call at all |
| Scoping | per-`assignee`, server-enforced (§4) | local; the store is the lane's own |
| Create | `POST /v1/memory/submit` + `memory_type:"task"` (§5.1) | `LocalTaskStore` write |
| Advance | `PUT /v1/memory/{id}/task-status`, owner-only (§5.2) | local status write |
| The issue | a lane's `sage_backlog` 403 — an **identity** defect | already correct; tasks never reach SAGE |

**What this means for the fix, stated as a contract rather than a suggestion:**

- If the resolution keeps tasks **local** (#436 stands), then `sage_backlog` must be answered from the
  local store **regardless of node identity**, and the `Root is not an agent` 403 must never surface
  for a task read. The lane-identity contract of §2–§3 then governs only the **memory** half
  (`fact`/`observation` writes and recall), where the lane still needs its own registered principal.
- If any task path is **put back on the SAGE wire**, it must follow §4–§5 exactly: per-`assignee`
  read, create via `/v1/memory/submit` with `memory_type:"task"`, owner-only advance, and a
  registered identity signed per §3 — never a name-only "role".
- **Either way, `sage_turn` has no route to reach.** §7/F12: `/v1/memory/turn` is not a route at all.
  A turn cycle must be composed from the memory routes that *do* exist (submit for the write,
  query/hybrid for the recall), or the tool must be re-scoped. It must not be "fixed" by inventing
  `/v1/memory/turn`.

**`sage_reflect`** is already on an observed write path (`sage-client.md` §5): a reflection is an
ordinary `memory_type:"observation"`-class submit, which §5.4 shows does **not** touch the board. That
is consistent — reflect is fitness feedback, not a task.

---

## 7. UNMEASURED — what this page does **not** claim

- **The issue's headline 403 body (`Root is not an agent`).** **Not reproduced.** On the scratch chain
  the node's own genesis key (`role:"admin"`, `registered_name:"genesis-admin"`) answered
  `GET /v1/memory/tasks` **200** and `POST /v1/agent/register` **200 `already_registered`**. The gate
  the issue names is **app-v23-conditional**, and the scratch chain did not show a trustworthy app
  version: `sage-gui upgrade status` on the stopped scratch home reported the chain at **app-v28**,
  while `/v1/dashboard/health` on the same home reported `app_version: 7` after a restart. Those two
  readings disagree; I did not resolve which is authoritative. **The Root 403 status and body are
  therefore UNMEASURED here** and are cited from the live-session provenance row
  (`docs/provenance/sage.md` #322) instead of being re-measured. Marking it measured would be exactly
  the inference this lane is forbidden.
- **Two measured neighbours of that body, for contrast** (read-only against the operator's live node,
  no key read): an **unsigned** `GET /v1/memory/tasks` → `401 "Missing authentication headers"`; a
  **signed but unenrolled** key → `403` title **`Active agent required`**, detail *"the open-task
  agent API is available only to an active ordinary agent on this SAGE."* Both were observed; neither
  is the Root body.
- **Post-app-v23 board semantics** on a node that has an ordinary `agents` table — not established.
- **`display_name` vs `domains`** persistence onto the identity (§2.4) — accepted, not shown to land.
- **The clearance/capabilities/poe_weight/vote_count/accuracy/corr_count fields** — only their
  observed defaults are recorded; their meaning is not measured.
- **A real "claim"** of an unassigned task (§5.2) — unreachable with auto-assign; the 409 shows
  *non-owner cannot advance*, not that *a claim exists*.
- **The SAGE bus / messaging** (#534 territory) — not probed at all. This page is board identity only.
- **A live reference *session*** (the `sage_*` tools driving these routes) — the earlier capture
  (`sage-recall-wire.json`) is the reference-client witness; this page's witness is the **node**
  answering the same routes. Where the two differ (§2.4 `202` vs `201`/`200`) both are recorded, not
  reconciled.

---

## 8. What an implementation must match

1. **One key per user — not one key per lane.** Jack signs with the **one** user key, enrolled as an
   **ordinary registered agent**, never the node's genesis admin. Do not mint a key per lane and do not
   fork the key per session: the operator ruling is *"One key per user"* and *"per-session keys are not
   a goal"* (`docs/operator-decisions.md:1008-1019`, #539). A domain string or a role string is not an
   identity either (§2.1). Where this is violated — a node whose genesis admin is the user key — the
   fix is **node-side identity separation at init**, which is the #539 item; it is not a second key.
2. **Register once, then treat the name as fixed.** Send `{"name":"<lane>"}`; treat
   `200`/`201`/`202`/`409` and `status` in `{registered, already_registered}` as enrolled; never
   expect a rename to take effect (§2.2, §2.4).
3. **Key every lane-indexed record off `agent_id`, never off the name** — names are not unique (§2.3).
4. **Sign all four headers on every call** with the §3 canonicalisation; expect `401` without them.
5. **Read the board as "my assigned work"** — never as "the board" (§4). An empty `200` is a correct
   answer for an idle lane, and must not be rendered as an outage (the #185/#191 rule).
6. **Do not create tasks at `/v1/memory/tasks`** — it is `405`. Create via `/v1/memory/submit` with
   `memory_type:"task"`, and know that the row is auto-assigned to the submitter (§5.1).
7. **Advance only your own tasks**, via `PUT /v1/memory/{id}/task-status`; a `409` is the node saying
   "not yours", not "retry" (§5.2).
8. **Never call `/v1/memory/turn`.** It is `405`/`404` — the route does not exist. `sage_turn` must be
   re-scoped onto real routes or fail loudly; it must not be "fixed" by inventing one (§1 row 9).
9. **Keep the #436 split explicit in code.** A task read served locally must never depend on node
   identity; a memory write that *does* go to the node must carry a registered principal (§6).

---

## 9. Evidence index — what each `F<n>` marker points at

Every `F<n>` in this page resolves to a key in
`conformance/fixtures/beast/sage-lane-identity-wire.json`, and every one of those keys is a recorded
HTTP exchange against the scratch node. No marker resolves to the issue text, to the reference
source, or to an inference.

| Marker | Observed exchange | Fixture key |
|---|---|---|
| **F1** | A fresh key registers, then `GET /v1/agent/me` returns the *same* 64-hex value as `agent_id` and as the `X-Agent-Id` that signed — identity is the key. | `principal_model.agent_id_is_the_public_key` |
| **F2** | `POST /v1/agent/register` first call `201 status:"registered"`; repeat call `200 status:"already_registered"`; missing `name` `400 "name is required."` | `register_request.first_register`, `.repeat_register_same_name`, `.missing_name` |
| **F3** | A key registered `jack` re-registers `jack-other` and keeps `registered_name:"jack"`. | `principal_model.name_is_bound_at_first_registration` |
| **F4** | Two registered keys read `GET /v1/memory/tasks` in the same second; the one that did not create the task sees `total:0`. | `board_read.scoping_is_by_assignee_not_domain` |
| **F5** | `POST /v1/memory/tasks` and `PUT /v1/memory/tasks` both answer `405`. | `board_write.no_task_write_route_on_its_own` |
| **F6** | Create via `POST /v1/memory/submit` (`memory_type:"task"`) `201`; owner advance `200`; non-owner advance `409`; bad status `400`. | `board_write.create_path`, `.advance_owner`, `.advance_non_owner`, `.advance_bad_status_value` |
| **F7** | A key that was never registered still gets `GET /v1/agent/me` `200`, with that key as `agent_id`, `display_name:""`, `on_chain_height:0`. | `agent_me.unregistered_key`, `principal_model.registration_is_first_write` |
| **F8** | The board envelope `{"returned","scan_capped","tasks","total"}` as returned, and `?scope=all&limit=100` not widening it. | `board_read.envelope` |
| **F9** | A second, different key registers the already-held name `jack-core` and gets `201` with a new `agent_id`. | `principal_model.names_are_not_unique` |
| **F10** | An unsigned `GET /v1/memory/tasks` answers `401 "Missing authentication headers"` with the named header list. | `register_request.unsigned` |
| **F11** | Register body field effects: `provider` echoes; `domains` accepted but `agent/me` returns `domains: []`; `display_name` accepted but not shown to win. | `register_request.body_field_effects_observed`, `agent_me.registered_lane` |
| **F12** | `POST`/`PUT /v1/memory/turn` → `405`; `GET /v1/memory/turn` → `404 "No memory found with ID turn."` | `turn_route.method_matrix` |
| **F13** | An unregistered key submitting a task → `403 reason_code:"missing_write_grant"`, while its board read stays `200` (empty). | `board_write.unregistered_key_write` |
| **F14** | A `memory_type:"observation"` submit commits (`201`) but the board stays `total:0`. | `board_read.observation_is_not_a_task` |

Two claims in this page are deliberately **not** backed by a fixture key, because they are
`UNMEASURED` (§7): the `403 "Root is not an agent"` status/body, and post-app-v23 board semantics.
The two measured neighbours of the Root body (unsigned `401`, un-enrolled `403 "Active agent
required"`) were read from the operator's live node and are recorded in the prose of §7 and in the
provenance row, not in this scratch-node fixture.

---

## 10. Revision

**2026-11-11 (amendment, #539) — the policy half of this page was corrected; no observation changed.**
The first version concluded from the measured mechanism (§2.1) that a lane becomes a principal by
holding *its own* key, and §8 item 1 accordingly prescribed "one key per lane". That conclusion read a
policy out of a mechanism, and it contradicts the operator ruling of 2026-10-18 (restated 2026-10-21),
*"One key per user"* — *"per-session keys are not a goal"* — recorded at
`docs/operator-decisions.md:1008-1019`. The page now states one shared user key, enrolled as an
**ordinary registered agent** rather than the node's genesis admin (#539), and a lane is distinguished
by what the registration is *assigned*. The observations are untouched: `agent_id` still equals
`X-Agent-Id`, `name` is still write-once, names still collide, and lane-indexed records must still be
keyed off `agent_id`. What changed is what Jack *does* about it — node-side identity separation at
init, never a second key.

2026-11-11 — first observation of lane identity on the SAGE board (#537): the principal, the
registration route and body, the four signing headers, the per-assignee board scope, the
create/advance/no-turn-route allow-and-deny list, and the #436 reconciliation. Every measured claim is
an execution against a **scratch** `sage-gui v11.23.27` (plus two read-only header-only refusals on
the operator's live node); no reference source was read. Observed launcher build
`1.0.0-local+g5d70b8000.dirty.20261110`, not the held pin; no pin advanced. The issue's headline
`Root is not an agent` body is **UNMEASURED** here and cited from #322 provenance instead (§7).
