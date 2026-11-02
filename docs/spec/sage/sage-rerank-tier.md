# Spec: the managed reranker tier (#436 S1)

**Area:** `area::sage` · **Issue:** #436 (slice S1) · **Status:** spec — the pinned model, the
node's managed sidecar, the setup routes Jack drives, and what the session reports.
**Nature:** implementation contract for this slice. The problem it closes is stated on the issue:
a normal install shipped no reranker and set no `SAGE_RERANK_*`, so hybrid recall silently kept
RRF ordering; the operator's own launcher pointed at a `managed` endpoint nothing served, and
nothing said so.
**Companions:** `sage-embed-tier.md` (the embedder tier, which Jack still owns),
`sage-ownership.md` (the node sentinel this record lives in), `sage-setup.md`.

**Operator ruling (2026-11-02, #436 note 23955):** Jack uses **SAGE's own managed reranker**. Jack
does not spawn one. It calls the node's setup routes once at first run, and a health check calls
`start` again when the probe fails, because SAGE never restarts a dead sidecar by itself. One
sidecar per device on loopback 8082, shared with the operator's node.

---

## 1. Records and pins

| file | written by | role |
|---|---|---|
| `<SAGE_HOME>/models/bge-reranker-v2-m3-Q8_0.gguf` | SAGE `rerankd` (or the guided `download`) | the pinned GGUF |
| `<SAGE_HOME>/rerankd.log` | SAGE `rerankd` | the **sidecar log** named by every failure/evidence line |
| `<SAGE_HOME>/rerankd.pid` | SAGE `rerankd` | adopt-or-spawn identity across node restarts |
| `<config home>/sage/jack-node.json` → `rerank` | Jack's runtime | the **observed** tier: `managed`, URL, model, running, report, sidecar log, and the node's own read-back note |

Pinned model (SAGE's own `internal/rerankd` pins; the installer may ship the same file for the
"place the files and call start" alternative, but the runtime path does not read that record):

```
bge-reranker-v2-m3-Q8_0.gguf
635,676,416 bytes
sha256 a43c7c9b11a4c1517e5bf95151960e1621d1b72f7a493364b01e386cf1aaa1d3
huggingface.co/gpustack/bge-reranker-v2-m3-GGUF
```

SAGE binds the sidecar on **127.0.0.1:8082** (`internal/rerankd.DefaultPort`). 8081 is left to
bring-your-own TEI servers.

## 2. Who owns the process

**SAGE does.** `internal/rerankd.Manager` starts one `llama-server` with
`--embedding --pooling rank --rerank`, binds 8082, writes `rerankd.log`, and **adopts** a healthy
sidecar already on the port instead of spawning a duplicate. A stored `reranker_managed=1`
preference makes the node start the sidecar at each boot (`cmd/sage-gui/node.go` `managedReranker`)
and apply the stored `reranker_enabled/url/model/kind` settings on top of the environment. Jack
must not spawn a second server on that port, and must not stop the sidecar with its node: the
operator's node shares it, and SAGE re-adopts it on the next boot.

## 3. First run and the health check — the setup routes

The guided setup is `web/reranker_setup_handler.go`, inside the dashboard router's protected
group. Its operator authority is the dashboard SPA's **browser shape only** — `Origin` equal to
the request authority plus `Sec-Fetch-Site: same-origin` — and **no agent identity**. Jack signs
nothing here. The node's browser arm (`web/handler.go` `isLoopbackCEREBRUMBrowserRequest`) rejects
any request carrying `X-Agent-Id` outright, and `cerebrumBrowserLocalityGate` answers a signed
non-operator with **403** even when both browser headers are present. Measured on a scratch node
(#447): browser-only **200**, the same headers plus `X-Agent-Id` **403**, bare unsigned **403**.

| route | what Jack does |
|---|---|
| `GET /v1/dashboard/reranker/setup/status` | read `available`, `running`, `url`, `model_name`, `engine_installed`, `install_supported`, `model_ready`, `managed` |
| `POST /v1/dashboard/reranker/setup/install-engine` | only when the pinned engine is missing and `install_supported`; streams `progress:` lines ending `done: 0` |
| `POST /v1/dashboard/reranker/setup/download` | only when the pinned GGUF is missing; same stream shape |
| `POST /v1/dashboard/reranker/setup/start` | when `running` is false, **or** when it is true but `managed` is false (the route adopts the live process and persists the preference) |

`running` is the node's own **real rerank probe** of 8082, not a pid. After `start` Jack re-reads
`status` and requires `running`. `POST …/stop` is **never** called: it would take down the
operator's shared sidecar.

The health check runs on **every** Jack start/attach. If the node reports the sidecar down, the
same chain runs again (install/download only if the status says they are missing). That is the
only recovery, because SAGE will not restart a dead sidecar on its own.

Timeouts bound a wedged node, not the operator's first install: status **2 s**, start **160 s**
(the route blocks up to 150 s loading the model), install-engine **15 min**, download **60 min**.

## 4. Evidence — Jack's own probe, not just "the node said so"

Once the status says the sidecar runs, Jack sends two real `POST /v1/rerank` calls to the reported
URL (default 8082):

- a fixed two-document **ranking** probe: one document names the probe, one is unrelated, and the
  first must strictly outrank the second. A server in the wrong dialect, with swapped arguments,
  or answering for another model is rejected with the reason. Scores are raw cross-encoder
  **logits**, not probabilities (measured: `-0.083` / `-10.64`; a real list spans `-11.0 … 10.65`),
  so only finiteness is required, not a `[0,1]` range.
- a ten-document **steady** probe — the shape a real hybrid recall sends (`top_k = 5` × SAGE's
  oversample 2). Its measured cost is printed beside the **`SAGE_RERANK_TIMEOUT_MS`** budget
  (default 2000 ms) and flagged when it exceeds it.

The evidence line names the URL, model, first-answer latency, the ten-document cost, and **SAGE's
sidecar log path**:

```
jack: managed reranker at http://127.0.0.1:8082 (model bge-reranker-v2-m3 (Q8_0)) — ready in
<ms> ms, 10-doc probe <ms> ms vs SAGE_RERANK_TIMEOUT_MS=<budget>; sidecar log <SAGE_HOME>/rerankd.log
```

The node's own dashboard health (`embedder.reranker`) is read **after** the probe as a read-back,
not as the witness: `enabled:false` after a successful start is printed as a silent fallback.

## 5. Visible failure, both surfaces

- stderr on node start: the managed-reranker evidence line above, or
  `jack: SAGE's managed reranker is not serving — recall keeps RRF ordering: <reason> (sidecar log
  <path>)`.
- the ordinary pre-screen notice (interactive and `-p` paths) when the sidecar is not serving.
- the sentinel `rerank` record: `tier: managed` + URL/model/report/log on success; `tier: none` +
  reason/log on failure, so a later attacher repeats it.
- `--debug` lines under `jack-rerank:`.

A reranker line that arrives AFTER the interactive TUI takes the screen adds no row to it: it goes
to the `jack-rerank:` debug sink only. The screen keeps its frame, and the outcome stays visible
through the pre-screen notice, `/status`, and the sentinel record.

Teardown does **not** touch the reranker. The embedder is stopped by identity with the node; the
managed sidecar is SAGE's, is shared with the operator's node, and is re-adopted on the next boot.

## 5b. The recall route the reranker actually orders (S1b)

A reranker tier that nothing routes through changes no ordering. The node's rerank pass lives
inside the **hybrid** search, so:

- Jack's recall clients — the decisions tier (`SageDecisionRecall`) and `sage_recall` /
  mid-turn recall — POST **`/v1/memory/hybrid`** by default, carrying the same body the vector
  lane carried (embedding, `embedding_provider`, `query`, filters).
- A node without the route (or one that refuses the call) **falls open** to the observed
  `/v1/memory/query`: the recall never fails just because the upgrade is unavailable. A node
  whose embed stamped the non-semantic `hash` space still takes the text lane (`keyword_only`).
- Only when **both** lanes fail does the recall degrade, as in `#345`.
- The route that actually ran is **reported, never inferred from the route requested**:
  `recall_mode` is `hybrid` (fused, reranker-ordered), `semantic_only` (vector lane, including the
  fall-open), or `keyword_only` (text lane). A fall-open also sets a `filter_note` naming
  the hybrid failure and the lane that served, and `--debug` logs
  `jack-sage-recall: <status> via <recall_mode>` plus the decisions-refresh line's `via` suffix.

## 6. Measured, and what is still open

Measured on the pinned assets and the pinned node (2026-11-02):

| What | Result |
|---|---|
| Score correctness | upstream `bench/judge-qualify` (`--backend bge --kind llamacpp`): auroc **0.8278** (upstream's accepted b9870 record: 0.8272), raw range **−11.04…10.65** (vs −11.04…10.64), ECE **0.1171** (vs 0.117), run-to-run flip rate **0.0** on both axes |
| Version drift b11510 vs b9870 | same input set: max per-document delta **0.073** on a ~12-wide logit scale, identical order |
| p50 vs `SAGE_RERANK_TIMEOUT_MS=2000` | **281 ms** p50, 327 ms p90, 510 ms first answer (CPU tier, `-ngl 0`, on a busy host); ~14% of the budget |
| OFF arm on the Jetson (pinned node v11.23.23, arm64) | hybrid RRF **p50 193.6 ms / p95 293.2 ms**, n=40, 0 out-of-seed results |
| Live managed reranker (operator's node, 8082) | started through its own `setup/start`; `running=true`, `managed=true`, a test call scored **3.5** against **−11.0** |
| Score scale (earlier MR) | `/v1/rerank` returns **raw logits**; the probe's `[0,1]` range check rejected every healthy answer, so a working reranker read as "did not start" |

Still open:

- **The ON arm of the Jetson A/B is UNMEASURED.** The pinned node sent **docs=100** per
  `/v1/rerank` call (not top_k 10 × oversample 2 = 20); every request exceeded the node's 30 s
  timeout and was cancelled by the client, so there is no paired OFF/ON latency or ranking value
  on that build. No `SAGE_RERANK_TIMEOUT_MS` value is set from an unmeasured p95.
- **The on/off A/B on Jack's own queries** continues off this laptop; it does not block this slice.
- **The Metal/GPU tier was not measured** on the earlier host: it answered a Metal OOM while a CI
  job held its memory. The managed sidecar's `-ngl` is SAGE's choice, not Jack's.
- **`install.ps1` (Windows)** does not fetch the reranker; a Windows node without SAGE's managed
  `rerankd` reports "does not expose the managed reranker" and recall keeps RRF ordering (loud,
  not silent).
- **The gate half of #436** (`SAGE_HUNCH_*`) is slice S2/S4, not this page.
