# Spec: the local reranker tier (#436 S1)

**Area:** `area::sage` · **Issue:** #436 (slice S1) · **Status:** spec — the installer record, the
runtime spawn, the node environment, and what the session reports.
**Nature:** implementation contract for this slice. The problem it closes is stated on the issue:
a normal install ships no reranker and sets no `SAGE_RERANK_*`, so hybrid recall silently keeps
RRF ordering; the operator's own launcher pointed at a `managed` endpoint nothing served, and
nothing said so.
**Companions:** `sage-embed-tier.md` (the embedder tier this mirrors), `sage-ownership.md` (the
node sentinel this record lives in), `sage-setup.md`.

---

## 1. Records and pins

| file | written by | role |
|---|---|---|
| `<prefix>/etc/jack/rerank-engine.json` | `install.sh` | the **installed** pinned reranker: GGUF model + the same engine binaries the embedder uses |
| `<config home>/sage/jack-node.json` → `rerank` | the runtime | the **running** tier: tier, URL, model, report, child pid/starttime, and the node's own `/health` note |

Pinned model (SAGE note 23062):

```
bge-reranker-v2-m3-Q8_0.gguf
635,676,416 bytes
sha256 a43c7c9b11a4c1517e5bf95151960e1621d1b72f7a493364b01e386cf1aaa1d3
huggingface.co/gpustack/bge-reranker-v2-m3-GGUF
```

`rerank-engine.json` has the embedder record's shape (`schema`, `pin`, `model{path,sha256,bytes}`,
`engines[{backend,path,sha256}]`), every path prefix-relative. It is written only when the reranker
GGUF verified **and** at least one engine verified. A failed reranker download prints why and
writes no record — the embedder record is unaffected, and vice versa.

## 2. Runtime — second loopback server

`jack-sage`'s `rerank_server` locates the record (`JACK_LLAMA_SERVER_BIN` + `JACK_RERANK_GGUF`
override the pair when both are set), then tries **GPU → CPU** exactly like the embedder, spawning:

```
llama-server --model <reranker.gguf> --host 127.0.0.1 --port <dynamic>
             --embedding --pooling rank --rerank -ngl <99|0> -c 2048
```

### Placement on one GPU

Both tiers probe **GPU → CPU**, and a llama-server only discovers that the card is taken by failing
to allocate. Starting the reranker first therefore handed it the GPU and pushed the embedder to CPU
on the 2 GB laptop — the wrong side of the trade: the embedding tier is on the hot path (every
recall and every write needs it), while the reranker only reorders hybrid candidates. So the
**embedder starts first** and claims the GPU; a reranker that then cannot allocate falls to its CPU
tier and names the rejected GPU attempt in its report. When both fit, both stay on the GPU. The
cost of the order is cold-start time: the embedder's probe now precedes the node too.

Readiness is a **real rerank call** (`POST /v1/rerank`, llama.cpp dialect) with a fixed query and
two fixed documents; the response must carry one finite `relevance_score` per document **and must
order the pair** — the document that names the probe has to outrank the unrelated one. The values
are raw cross-encoder **logits**, not probabilities (measured: `-0.083` / `-10.64` for the probe
pair; a real candidate list spans about `-11.0 … 10.65` on the pinned b11510 +
`bge-reranker-v2-m3-Q8_0`), so no value range is required — an earlier `[0,1]` check rejected every
answer a healthy server gives. A server that answers the embedding shape, or that returns the
right shape in the wrong order (swapped arguments, ignored query, wrong model), is rejected with
that reason rather than accepted as a zero-scored pass. The first-answer latency (model load
included) is printed and recorded.

## 3. Node environment — what `sage-gui` is told

The reranker is started **before** `sage-gui` because the node reads `SAGE_RERANK_*` once at boot:

| environment | value |
|---|---|
| `SAGE_RERANK_ENABLED` | `1` when a tier answered, **`0` explicitly when none did** |
| `SAGE_RERANK_KIND` | `llamacpp` (llama.cpp's `/v1/rerank` dialect) |
| `SAGE_RERANK_URL` | the loopback base URL the probe answered |
| `SAGE_RERANK_MODEL` | `BAAI/bge-reranker-v2-m3` (informational to llama.cpp) |

`SAGE_RERANK_ENABLED=0` is set even when nothing local is installed, so a launcher's
`SAGE_RERANK_ENABLED=1 KIND=managed` in the inherited environment cannot point Jack's node at an
endpoint nothing serves.

## 4. Stored preference — read back and cleared

SAGE lets a **stored dashboard preference** override the environment at boot (`reranker_enabled`,
`reranker_url`, `reranker_model`, `reranker_kind`); a stored `0` turns the reranker off no matter
what `SAGE_RERANK_*` says. After the node answers, Jack reads **`GET /v1/dashboard/health`**
(`embedder.reranker`) — the node's own report — and compares it with what it configured:

- **agree** → one debug-log line; the measured note is recorded under `rerank.node`.
- **disagree on a node Jack started** → a loud line naming both sides and the stored-preference
  cause, then `POST /v1/dashboard/settings/reranker` with the intended settings (that handler
  hot-swaps and persists, which is what clears the stored choice), then a second dashboard-health
  read whose outcome is printed and recorded. The POST is **signed as Jack's client identity**: the
  settings route is inside the node's Ed25519 auth group, so an unsigned clear would only ever be a
  401. A refused or unreachable clear is reported as **not cleared**, never as success.
- **disagree on a node Jack only attached to** → reported and left alone: the attacher does not
  reconfigure another process's node.
- **dashboard health unreadable** → a line saying the rerank mode is **unverified**, not a claim
  that it works.
- **dashboard health answers without `embedder.reranker`** → the same verdict with a DIFFERENT
  reason (a build that does not carry the report), never a silent "agrees".

The route is not `/health`: the pinned node's metrics route answers only `{"status":"healthy"}`,
and reading it made every reconciliation land in "unverified" — the report has always lived on the
dashboard route (`web/handler.go` `handleHealth`, which type-asserts the store to a
`rerankerInfoProvider`). That route is public **by construction** ("Health is public (needed by CLI
status command)", registered outside the auth group), so reading it is not a second identity and
the settings POST's signature is the only identity Jack sends here.

## 5. Visible failure, both surfaces

- stderr on node start: `jack: reranker tier <tier> at <url> (<report>)` or
  `jack: no local reranker tier answered — SAGE recall keeps RRF ordering: <reason>`.
- the session notice (interactive and `-p` paths) when no tier answered. On `-p` it is stderr. On
  the interactive path it is resolved once the frame is up and goes to the `jack-startup:` debug
  sink, never to a frame row (#442): computing it walks `sage_node::ensure`, which STARTS the node
  and its reranker, so a first frame that waited on that start could miss its deadline entirely,
  and a notice painted as a transcript row would push the banner off the top of a frame that must
  stay clean (banner, top rule, composer).
- the sentinel `rerank` record, including `tier: none` + reason, so a later attacher repeats it.
- `--debug` lines under `jack-rerank:`.

A reranker line that arrives AFTER the interactive TUI takes the screen adds no row to it: it goes
to the `jack-rerank:` debug sink only. The screen keeps its frame, and the outcome stays visible
through the `jack-startup:`/`jack-rerank:` debug lines and the sentinel record.

Teardown mirrors the embedder: the last attacher stops the recorded pid by identity (pid +
starttime) with the node; an owned child is reaped.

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
  `recall_mode` is `hybrid` (fused, reranker-ordered), `semantic_only` (vector lane, including
  the fall-open), or `keyword_only` (text lane). A fall-open also sets a `filter_note` naming
  the hybrid failure and the lane that served, and `--debug` logs
  `jack-sage-recall: <status> via <recall_mode>` plus the decisions-refresh line's `via` suffix.

## 5c. Proving a recall was reranked

`recall_mode: hybrid` names the **lane**, not its reranker: the node's hybrid path falls back to
plain RRF ordering without a word when the rerank call fails or the node booted with no reranker.
The response cannot be asked either — it carries neither a score nor a flag (the store returns
records only; the REST `MemoryResult` has no similarity field).

So the witness is the reranker itself. Under `--debug` Jack re-scores the **returned records**
against the same query through `POST /v1/rerank` and prints one line:

- records in the reranker's own descending order → `this recall WAS reranked`;
- records not in that order → `the recall kept RRF order, the node did not rerank it`;
- the reranker does not answer the check → `whether this recall was reranked is UNVERIFIED`.

The check is what the node itself does: it sorts its candidate pool by these scores (stably, ties
keeping the served order) and returns the top-K in that order, so re-scoring the returned records
reproduces the order if and only if the reranker ran. It costs one rerank call of K documents and
runs only when a debug sink is installed.

## 6. Measured on the pinned assets, and what is still open

Run on a clean macOS arm64 host (not the operator's node, no live SAGE touched) with `install.sh`'s
own pins — b11510 macos-arm64 asset (`7367be3…`), `bge-reranker-v2-m3-Q8_0.gguf` (`a43c7c9b…`,
635,676,416 B) — server argv exactly §2's, `-c 2048`:

| What | Result |
|---|---|
| Score correctness | upstream `bench/judge-qualify` (`--backend bge --kind llamacpp`): auroc **0.8278** (upstream's accepted b9870 record: 0.8272), raw range **−11.04…10.65** (vs −11.04…10.64), ECE **0.1171** (vs 0.117), run-to-run flip rate **0.0** on both axes |
| Version drift b11510 vs b9870 | same input set: max per-document delta **0.073** on a ~12-wide logit scale, identical order |
| p50 vs `SAGE_RERANK_TIMEOUT_MS=2000` | **281 ms** p50, 327 ms p90, 510 ms first answer (CPU tier, `-ngl 0`, on a busy host); ~14% of the budget |
| Score scale (this MR) | `/v1/rerank` returns **raw logits**; the probe's `[0,1]` range check rejected every healthy answer, so a working reranker read as "did not start". Fixed here; the wiring fixture carries the measured values |

Still open:

- **The Metal tier (`-ngl 99`) was not measured**: it answered a Metal OOM on that host while a CI
  job held its memory (`kIOGPUCommandBufferCallbackErrorOutOfMemory`, every `/v1/rerank` then 500).
  The CPU tier is the measured one; the GPU tier's fallback path is unchanged.
- **The on/off A/B on Jack's own queries** follows in a second MR with its run published; it does
  not block this slice.
- **`install.ps1` (Windows)** does not fetch the reranker yet; a Windows install reports "no local
  reranker record" and runs with `SAGE_RERANK_ENABLED=0` (loud, not silent).
- **The gate half of #436** (`SAGE_HUNCH_*`) is slice S2/S4, not this page.
