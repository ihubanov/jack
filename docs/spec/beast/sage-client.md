# Spec: beast/SAGE client contract (recall, record, fitness, curator, hooks)

**Area:** `area::beast` · **Issue:** #91 · **Status:** M7 observation
**Reference under test:** the beast/SAGE layer of a **running** `claude-local` session.
**Oracle:** **live invocation** of the beast client in a running session — the `sage_*` tool
surface, its request schemas and its actual responses — plus the launcher banner
(`beast/startup-banner.txt`) and the M0 `remember_fact` capture (`beast/remember-fact.json`).

> Clean-room. The beast/SAGE **client only exists at runtime**, inside a wired session; every claim
> here is from RUNNING it (invoking the tools and reading the responses), never from the reference
> source tree. Companion: `docs/spec/beast/beast-sage-bridges.md` (#11 — the *bridges*: banner,
> toggles, PDF/vision). This page pins the **client contract** `jack-beast` (#93) must reproduce.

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

## 2. Recall — request + response envelope

**Request** (observed): `sage_recall {query, top_k, min_confidence, domain?(, scope, federated)}`.

**Response envelope** (captured live, `beast/sage-recall-envelope.json`) — the top-level keys:

```jsonc
{
  "memories": [ { /* memory record, below */ } ],
  "total_count": 2,                       // count returned
  "confidence_floor": 0.7,                // node's floor; memories below it are hidden
  "hidden_by_confidence_floor": 1853,     // matched-but-hidden (below the floor)
  "filter_note": "…1853 candidate(s) matched this query but sit below the node's confidence floor…",
  "recall_mode": "semantic_only",
  "semantic_degraded": false
}
```

**Memory record** fields (observed): `memory_id`, `content`, `confidence`(float), `type`
(`fact`/`observation`/`inference`/`task`), `domain`, `status`(`committed`/…), `created_at`(RFC3339),
`content_hash`(64-hex), `submitting_agent`(64-hex), `corroboration_count`, `challenge_count`,
`source_kind`, `foreign`, `classification`.

**Consequence for Jack:** recall returns a **ranked memory list plus the node's confidence floor and
the count it hid** — a client that ignores `confidence_floor` will present a misleading "nothing
found" when the node actually withheld matches.

---

## 3. Record — staged, verification-gated commit

`sage_remember` does **not** write immediately. Observed (M0, `beast/remember-fact.json`) it
returns a **staging** result:

```
"Staged (grounding: none). It is committed at the end of this turn if the turn verifies, and
 dropped if it does not. … stored WITHOUT corroboration: recallable, but it will not outrank
 checked knowledge."
```

`toolUseResult` = `{"staged": true, "grounding": "none", "note": …}`.

**Consequence for Jack:** recording is **turn-scoped and verification-gated** — stage during the
turn, commit only if the turn verifies; an ungrounded fact commits without corroboration and ranks
below checked knowledge. This is the record half of the contract.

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

**Not reproduced:** the **curator sub-agent's** invocation cadence/decision logic (a Stop-hook
sub-agent) — banner-described, not observed end-to-end.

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

## 7. Not reproduced / open questions

- **The wire between the client and the SAGE node** — not captured (no proxy in front of
  `SAGE_API_URL`); the shapes here are the **tool** request/response, which is the client's
  observable surface. `SAGE_API_URL` (`:8099`) answers `/health` and `/ui/`, but `/v1/recall` etc.
  are **404** — the client does not use a flat REST path (exact RPC not captured).
- **Fitness aggregate / ratchet** — only per-task `reflect` observed (§4).
- **Curator decision logic** — banner-described (§5).
- **Federation** — `scope`/`federated` params exist; cross-node recall not exercised here.
- **Commit-vs-drop after a turn** — the staging contract is observed; the exact commit trigger
  (what "the turn verifies" means operationally) is not.

---

## 8. Fixtures

`beast/sage-recall-envelope.json` (live recall request+response), `beast/remember-fact.json` (M0
staging), `beast/startup-banner.txt` (feature toggles), `beast/beast-sage-flags.json` (env wiring).
