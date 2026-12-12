# Spec: beast/SAGE client contract (recall, record, fitness, curator, hooks)

**Area:** `area::beast` · **Issue:** #91 · **Status:** M7 observation
**Reference under test:** the beast/SAGE layer of a **running** `claude-local` session.
**Oracle:** **live invocation** of the beast client in a running session — the `sage_*` tool
surface, its request schemas and its actual responses — plus the launcher banner
(`beast/startup-banner.txt`) and the M0 `remember_fact` capture (`beast/remember-fact.json`).

> Clean-room. The beast/SAGE **client only exists at runtime**, inside a wired session; every claim
> here is from RUNNING it (invoking the tools and reading the responses), never from the observed CLI
> source tree. Companion: `docs/spec/sage/sage-bridges.md` (#11 — the *bridges*: banner,
> toggles, PDF/vision). The recall fields this page lists that ask for a peer (`scope`,
> `federated`, `federate_chains`) are carried by `docs/spec/sage/federation.md` (#71), which says
> what may cross and what must not.
> This page pins the **client contract** `jack-beast` (#93) must reproduce.

---

## 1. The client surface

The beast layer exposes SAGE as a **tool surface** (the `sage_*` tools). Each call is a
request/response round-trip to the SAGE substrate; the tool `input_schema`s ARE the client's
request shapes. Observed tools and their request fields:

| Tool | Request fields | Purpose |
|---|---|---|
| `sage_recall` | `query`(req), `domain`, `top_k`, `min_confidence`, `scope`(`local`\|`auto`\|`federated`), `federated`, `federate_chains[]` | semantic recall |
| `sage_remember` | `content`(req), `type`(`fact`\|`observation`\|`inference`\|`task`), `confidence`, `domain`, `tags[]`, `replaces_memory_id`, `replacement_reason` | record (staged→commit) |
| `sage_reflect` | `task_summary`(req), `dos`, `donts`, `domain` | fitness feedback |
| `sage_turn` | `topic`(req), `observation`, `domain` | per-turn recall+store |
| `sage_backlog` | `domain`, `limit`, `offset` | open tasks |
| `sage_task` | `content`, `domain`, `memory_id`, `status`(`planned`\|`in_progress`\|`done`\|`dropped`), `idempotency_key`, `link_to[]` | create/update task |

**Division of labour (for the implementer):** this is the **client** contract. The beast layer
*issues* these; the SAGE node *serves* them. `jack-beast` (#93) reproduces the client side.

---

## 2. Recall — request + response

### 2.1 Request — `sage_recall`

| Field | Type | Required | Notes |
|---|---|---|---|
| `query` | string | **yes** | the semantic query |
| `top_k` | integer | no | max results to return |
| `min_confidence` | number | no | caller-side floor (the node also applies its own — §2.2) |
| `domain` | string | no | restrict to one domain tag |
| `scope` | enum `local`\|`auto`\|`federated` | no | default `local` |
| `federated` | boolean | no | also query connected SAGEs |
| `federate_chains` | string[] | no | exact remote chain ids |

### 2.2 Response envelope (captured live, `beast/sage-recall-envelope.json`)

| Key | Type | Meaning |
|---|---|---|
| `memories` | array of record (§2.3) | the ranked results |
| `total_count` | integer | number **returned** |
| `confidence_floor` | number | the node's floor; records below it are **withheld** |
| `hidden_by_confidence_floor` | integer | matched-but-withheld count |
| `filter_note` | string | human note when records were withheld |
| `recall_mode` | enum (`semantic_only`\|`keyword_only`\|`hybrid`\|…) | the lane that served the call; `hybrid` is the reranker-ordered fused lane (#436 S1b) |
| `semantic_degraded` | boolean | true if embedding recall degraded (e.g. keyword fallback) |
| `rerank_note` | string (client-synthesised, absent when silent) | why the answer is RRF-ordered rather than reranker-ordered: the sidecar log showed the node cancelled its rerank at its budget, made no call, or could not be read (#451). A finished rerank adds nothing. |

### 2.3 Memory record

| Key | Type |
|---|---|
| `memory_id` | uuid string |
| `content` | string |
| `confidence` | float |
| `type` | enum `fact`\|`observation`\|`inference`\|`task` |
| `domain` | string |
| `status` | enum `committed`\|`proposed`\|`deprecated` |
| `created_at` | RFC3339 |
| `content_hash` | 64-hex |
| `submitting_agent` | 64-hex agent id |
| `corroboration_count` | integer |
| `challenge_count` | integer |
| `source_kind` | string (`local_native`\|…) |
| `foreign` | boolean |
| `classification` | integer |
| `trust` | string |
| `evidence_counts_available` | boolean |

**Consequence for Jack:** recall returns a **ranked memory list plus the node's confidence floor and
the count it hid** — a client that ignores `confidence_floor` will present a misleading "nothing
found" when the node actually withheld matches.

**Open questions (explicit — NOT observed, do not infer):** no per-memory **similarity score** is
present in a record — ranking is conveyed by **array position only**, and the ordering rule itself is
not observed; the full `recall_mode` enum; how a caller's `min_confidence` interacts with the node's
`confidence_floor`; the full `status` and `source_kind` enumerations.

### 2.4 Required dependency — the embedding endpoint (do not omit)

Recall is **two round-trips**: the query is **vectorised before it is searched**. The first call is
`POST /v1/embed` (captured — `beast/sage-recall-wire.json`); the resulting **1536-dim** vector
(`gte-Qwen2-1.5B-instruct`, `openai-compatible`) is what the recall call then carries. Jack posts
`POST /v1/memory/hybrid` by default — the fused lane, and the only one the node's cross-encoder
reranker orders (#436 S1b) — and falls open to the observed `POST /v1/memory/query` on a node that
does not serve hybrid. So recall **requires a reachable embedding provider**, configured by env
(observed):

| Env | Value (observed; host redacted) |
|---|---|
| `SAGE_EMBEDDING_BASE_URL` | `http://<embed-host>:9501` |
| `SAGE_EMBEDDING_MODEL` | `Alibaba-NLP/gte-Qwen2-1.5B-instruct` |
| `SAGE_EMBEDDING_DIMENSION` | `1536` |
| `SAGE_EMBEDDING_PROVIDER` | `openai-compatible` |
| `BEAST_SAGE_EMBED_URL` | `http://<embed-host>:9501/v1/embeddings` |

**Consequences — pin these, they bite:**
- Jack ships recall that **silently cannot work wherever this endpoint is absent** unless it (a) reads
  its own embed-endpoint env, and (b) **fails loudly** when it is unset/unreachable (the #106 rule —
  never a placeholder the code actually uses).
- **The egress guard must EXPLICITLY allow this endpoint — today it is permitted only by omission.**
  Observed (jack-tui, real check against `jack_sandbox::egress::check` @ `e10e8d9`): the guard returns
  `Allowed` for the embed URLs via a **default fall-through — there is no allow branch**, so
  "permitted" is currently the *absence of a deny*. A later denylist tightening would silently break
  recall and present as a **SAGE outage, not an egress-policy change**. Jack must add an **explicit
  allow entry at the SAGE call site**, not rely on the denylist not covering it.
- The **M7 gate must account for it**: a recall check that passes only because the embed endpoint
  happened to be up is a pass on an incidental, not on the capability. Declare it a **dependency**.

### 2.5 Signing — required (not implicit in the fixture)

Every recall call is **signed** (captured — `beast/sage-recall-wire.log`); a client that omits these is
not accepted. Pinned here as a **requirement of the wire**, not an artifact of the capture, so a
transport implements them rather than discovering them via a `401`:

| Header | Meaning |
|---|---|
| `X-Agent-Id` | the calling agent's id |
| `X-Nonce` | per-request nonce (anti-replay) |
| `X-Timestamp` | request time |
| `X-Signature` | signature over the request (the agent's key) |

### 2.6 Contract — an empty store is NOT a failure

Two outcomes must stay **distinct**; an implementation that collapses them is wrong:

- **Empty store** (valid query, zero matches) → a **successful** result: `200`, `results: []` — "no
  memories found", not an error.
- **Failure to reach the node or the embedder** → a **loud, declared error** (non-zero; **INVALID** at
  the gate), **never** a `200` with an empty list. Collapsing "the node is down" and "nothing is
  stored" into one empty result hides an outage as an absence — and a **naive reading of §2.1 would
  let it pass**, so the distinction is stated here as a contract, not left to inference.

---

## 3. Record — request + staged commit

### 3.1 Request — `sage_remember`

| Field | Type | Required | Notes |
|---|---|---|---|
| `content` | string | **yes** | the fact/text to record |
| `type` | enum `fact`\|`observation`\|`inference`\|`task` | no | memory tier |
| `confidence` | number | no | |
| `domain` | string | no | |
| `tags` | string[] | no | |
| `replaces_memory_id` | string | no | correction: challenge the named memory instead |
| `replacement_reason` | string | no | audit note recorded on a replacement |

### 3.2 Response — **staging** (observed)

`sage_remember` does **not** write immediately. The model-facing content is:

> "Staged (grounding: none). It is committed at the end of this turn if the turn verifies, and
> dropped if it does not. … stored WITHOUT corroboration: recallable, but it will not outrank
> checked knowledge."

`toolUseResult` = `{"staged": true, "grounding": "none"|…, "note": …}`.

**Consequence for Jack:** recording is **turn-scoped and verification-gated** — stage during the
turn, commit only if the turn verifies; an ungrounded fact commits without corroboration and ranks
below checked knowledge. This is the record half of the contract.

**Open question (explicit — NOT observed, do not infer):** the **response of a committed**
`sage_remember` — its post-commit shape (e.g. a `memory_id`/`status`). Only the *staging* result was
captured; a real commit mutates shared SAGE memory, so it was deliberately not exercised here. Until
a safe observation exists, treat the commit response as **unspecified**; the staging shape is the
authoritative client-side result.

---

## 4. Fitness — `sage_reflect`

`sage_reflect {task_summary(req), dos, donts, domain}` records a **fitness** memory after a task:
what went right (`dos`) and wrong (`donts`). It is the feedback loop that keeps the capability
ratchet honest (banner §1: "capability telemetry + ratchet … fitness journal + start-higher/
beat-baseline", toggle `BEAST_SAGE_TELEMETRY=0`). Compared with `sage_remember`, `reflect` is a
**structured two-sided** record (successes AND failures), stored as a reflection memory.

**Not reproduced:** the *aggregate* fitness journal / ratchet computation (the derived per-capability
score) — only the per-task reflection submission is observed.

---

## 5. Curator — the SAGE kanban

The banner: *"board curator ON — a Stop sub-agent reconciles the SAGE kanban with each turn (board:
`sage_backlog`, disable: `BEAST_SAGE_BOARD=0`)"*. The client surface for it is `sage_backlog`
(open tasks assigned to this agent) + `sage_task` (create/update; `status` planned→in_progress→done;
`idempotency_key` makes creation permanent-idempotent). Observed live: `sage_backlog` returns
**only tasks assigned to the calling agent id** — unassigned and other agents' work is never returned.

**Observed, historical background (#382; superseded by §5.1).** SAGE's own agent wire put the task
write on `POST /v1/memory/submit` with `memory_type:"task"` and `task_status:"planned"`, and the
advance on a signed `PUT /v1/memory/{memory_id}/task-status`. A node below `app-v23` refused a task
submit that carried an `idempotency_key` (`409`, `app-v23-required`); a create retried without it.
The dashboard's `PATCH/PUT /v1/dashboard/tasks/{id}/status` is operator-only (403) and was never
the agent path.

### 5.1 #436 — tasks live in Jack's own store, not SAGE memory

Operator ruling, 2026-11-02: **Jack keeps its tasks in its own store, not SAGE memory**, so SAGE's
managed judge (which judges every memory domain, including `memory_type:"task"`) never sees them;
the judge can then be default-on for the rest. Jack also stops writing lifecycle noise (see §5.2).

The client surface is unchanged — `sage_backlog` and `sage_task` keep their names, schemas, ids and
status words (`planned`/`in_progress`/`done`/`dropped`) — but the transport is local:

- **Store:** `jack-tasks::LocalTaskStore`, one JSON document at
  `<config-home>/tasks/local-tasks.json`. Rows carry the same keys the board read returned
  (`memory_id`, `content`, `task_status`, `domain_tag`, `idempotency_key`), plus `source` and
  `created_at`. Writes go through a sibling temp file and a rename.
- **Reads served locally:** create, advance/status, list/board (`sage_backlog` and
  `Hooks::curate`), and the harness's task-tier writes. `CliTransport` intercepts both task tools
  before any `TransportMode`, so they work with a live, staging, or broken node; `--dump-tasks`
  reads the same store.
- **Idempotency:** a create is convergent on an agent-independent key derived from
  `domain` + `content` (or an explicit `idempotency_key`), the same derivation #238 used.
- **No wire writes:** `POST /v1/memory/submit` with `memory_type:"task"` and
  `PUT /v1/memory/{id}/task-status` are **removed from `jack-sage`**. A task-tier submit is refused
  before anything is signed or sent, so no code path can emit either call.
- **Migration (one-time, idempotent):** at the first **live** session start the CLI reads the legacy
  `GET /v1/memory/tasks` board once and imports rows the local store does not already know by
  `memory_id` or `idempotency_key`, then writes
  `<config-home>/tasks/migrated-from-sage.json`. Re-runs with the marker are no-ops; a failed read
  leaves the marker absent so a later live session retries. The import itself also skips known
  rows, so deleting the marker cannot duplicate a task.

**Not reproduced:** the **curator sub-agent's** invocation cadence/decision logic (a Stop-hook
sub-agent) — banner-described, not observed end-to-end. `sage_reflect`/`sage_turn` remain on no
captured route and fail loudly.

### 5.2 #436 — lifecycle noise is filtered before the submit

The harness's turn-end observation (`"Turn ended (…)"`, tag `turn-end`) and session-end
observation (`"Session ended (…)"`, tag `session-end`) are lifecycle-only records. Jack now drops
them **before** the submit, mirroring SAGE's own `isLowValueObservation`
(`jack_core::memory::is_low_value_observation`); they never reach the node. Genuine observations
and every fact still submit. Task-tier records are not filtered — they go to the local store.

---

## 6. Hook wiring

Observed in a running session (this one), the beast layer is wired through hooks and env:

- **SessionStart hook** — prefetches committed memories: the session-start context carried
  *"SAGE: recent committed memories (direct-write SessionStart hook)"* followed by a list of
  committed memories. So a session **starts warm** with recent SAGE memory injected.
- **Per-turn** — `sage_turn` is the mid-turn recall+store cycle ("adaptive mid-turn recall",
  `BEAST_SAGE_MIDTURN_RECALL=0` to disable).
- **Stop** — reflection (`sage_reflect`) + the board curator sub-agent.
- **Env wiring** (from the launcher env): `BEAST_SAGE_MCP_WIRED=1`, `BEAST_SAGE_MIDTURN_WIRED=1`,
  `BEAST_SAGE_FACT_CAPTURE=1`, `BEAST_SAGE_SUPPORTS=1`, `BEAST_SAGE_ROLE=<role>`,
  `SAGE_API_URL=http://127.0.0.1:8099` (the wired node), `BEAST_SAGE_EMBED_URL=http://…:9501/v1/embeddings`.

---

## 7. The wire between the client and the SAGE node (captured)

Captured with a forward-proxy in front of `SAGE_API_URL` (`conformance/tools/wire_capture_proxy.py
8879 127.0.0.1 8099`) while a reference session exercised `sage_recall`. A recall is **two signed
HTTP round-trips** — the client vectorises the query itself, then asks the node:

**Step 1 — embed** (`POST /v1/embed`):

```
request  POST /v1/embed   {"text": "<the query text>"}
response 200              {"embedding": [1536 floats]}
```

**Step 2 — query** (`POST /v1/memory/query`):

```
request  POST /v1/memory/query
{
  "domain_tag": "",                       // "" = no domain restriction
  "embedding": [1536 floats],             // the vector from /v1/embed
  "embedding_provider": "openai-compatible:Alibaba-NLP/gte-Qwen2-1.5B-instruct:1536",
  "min_confidence": 0.7,
  "provider": "beast-sage",
  "query": "jack",
  "status_filter": "committed",
  "top_k": 25
}
response 200
{ "results": [ <memory record> ... ],
  "total_count": 25,
  "filtered": { "by": ["confidence_floor"], "confidence_floor": 0.7,
                "hidden_by_confidence_floor": 1928 } }
```

Both requests are **signed**: headers `X-Agent-Id` (64-hex), `X-Nonce`, `X-Timestamp`,
`X-Signature` (ed25519 over the request). The recall response also carries the header
`X-Sage-Filter-Applied: confidence_floor`.

**The wire record shape differs from the tool envelope of §2.2** — the client renames/re-wraps:

| wire key | tool envelope key (§2.2) |
|---|---|
| `results[]` | `memories[]` |
| `memory_type` | `type` |
| `domain_tag` | `domain` |
| `confidence_score` | `confidence` |
| `filtered.confidence_floor` | `confidence_floor` (top level) |
| `filtered.hidden_by_confidence_floor` | `hidden_by_confidence_floor` (top level) |
| — (not sent) | `filter_note`, `recall_mode`, `semantic_degraded`, `rerank_note` (synthesised client-side; `rerank_note` is #451's sidecar-log witness) |

Per-record wire keys observed: `memory_id`, `submitting_agent`, `content`, `content_hash`,
`memory_type`, `domain_tag`, `confidence_score`, `initial_confidence`, `corroboration_count`,
`challenge_count`, `evidence_counts_available`, `classification`, `status`, `created_at`,
`committed_at`, `source_kind`. (`initial_confidence`/`committed_at` are dropped by the tool layer.)

Other endpoints seen on the same wire (context warming / writes, not the recall path): `GET
/v1/agent/me`, `GET /v1/agent/me?view=standing`, `POST /v1/agent/register`, `GET
/v1/memory/list?domain=…&limit=…&offset=…&provider=beast-sage&sort=newest&status=committed` (paged),
`GET /v1/dashboard/settings/{recall,memory-mode,boot-instructions}`, `GET /v1/embed/info`,
`POST /v1/memory/submit`, `POST /v1/memory/links`, `POST /v1/memory/pre-validate`, `PUT
/v1/memory/{memory_id}/task-status` (the observed agent-signed task advance, #382 — Jack no longer
calls it, #436 §5.1); `GET
/v1/dashboard/health` is operator-only. Fixtures: `beast/sage-recall-wire.json` (shapes) +
`beast/sage-recall-wire.log` (raw bytes).

> **Reproduction note:** the capture proxy must sit in front of `SAGE_API_URL`, but the beast client
> **refuses to wire a node it did not start** (it compares the listener PID against
> `~/.sage-beast/node.pid` and logs *"serving a node we did NOT start"*). Set
> `BEAST_SAGE_TRUST_NODE=1` for the capture session, or the `sage_*` tools stay absent and no recall
> traffic flows. With the flag unset the proxy still sees the startup/registry/dashboard traffic but
> **no** `/v1/memory/query`.

---

## 7b. Remaining open questions

- **Federation** — `scope`/`federated`/`federate_chains` params exist; the cross-node wire was not
  exercised (a single-node recall was captured).
- **`filter_note` / `recall_mode` / `semantic_degraded` derivation** — these tool-envelope fields are
  client-side; the node's own `recall_mode` values were not observed. Jack's synthesis names the lane
  it posted and parsed: `hybrid` (the default fused lane), `semantic_only` (the legacy vector lane,
  or the hybrid fall-open — the `filter_note` names the refusal), and `keyword_only` (the node's
  text lane on a non-semantic embed space).
- **The ordering rule** — wire `results[]` carries no similarity score; rank is array position only,
  and the node's sort was not separately observed.
- **Fitness aggregate / ratchet** — only per-task `reflect` observed (§4).
- **Curator decision logic** — banner-described (§5).
- **Commit-vs-drop after a turn** — the staging contract is observed; the exact commit trigger
  (what "the turn verifies" means operationally) is not.

---

## 8. Fixtures

`beast/sage-recall-envelope.json` (live recall request+response, **tool** envelope), `beast/remember-fact.json` (M0
staging), `beast/startup-banner.txt` (feature toggles), `beast/beast-sage-flags.json` (env wiring),
`beast/sage-recall-wire.json` + `beast/sage-recall-wire.log` (the **wire** RPC, captured via proxy).
