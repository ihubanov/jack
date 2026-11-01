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

Readiness is a **real rerank call** (`POST /v1/rerank`, llama.cpp dialect) with a fixed query and
two fixed documents; the response must carry one finite `[0,1]` `relevance_score` per document.
A server that answers the embedding shape is rejected with that reason rather than accepted as a
zero-scored pass. The first-answer latency (model load included) is printed and recorded.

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
what `SAGE_RERANK_*` says. After the node answers, Jack reads `GET /health` (`embedder.reranker`)
— the node's own report — and compares it with what it configured:

- **agree** → one debug-log line; the measured note is recorded under `rerank.node`.
- **disagree on a node Jack started** → a loud line naming both sides and the stored-preference
  cause, then `POST /v1/dashboard/settings/reranker` with the intended settings (that handler
  hot-swaps and persists, which is what clears the stored choice), then a second `/health` read
  whose outcome is printed and recorded. The POST is **signed as Jack's client identity**: the
  settings route is inside the node's Ed25519 auth group while `/health` is a public endpoint, so
  an unsigned clear would only ever be a 401. A refused or unreachable clear is reported as
  **not cleared**, never as success.
- **disagree on a node Jack only attached to** → reported and left alone: the attacher does not
  reconfigure another process's node.
- **`/health` unreadable** → a line saying the rerank mode is **unverified**, not a claim that it
  works.

## 5. Visible failure, both surfaces

- stderr on node start: `jack: reranker tier <tier> at <url> (<report>)` or
  `jack: no local reranker tier answered — SAGE recall keeps RRF ordering: <reason>`.
- the ordinary pre-screen notice (interactive and `-p` paths) when no tier answered.
- the sentinel `rerank` record, including `tier: none` + reason, so a later attacher repeats it.
- `--debug` lines under `jack-rerank:`.

A reranker line that arrives AFTER the interactive TUI takes the screen adds no row to it: it goes
to the `jack-rerank:` debug sink only. The screen keeps its frame, and the outcome stays visible
through the pre-screen notice above, `/status`, and the sentinel record.

Teardown mirrors the embedder: the last attacher stops the recorded pid by identity (pid +
starttime) with the node; an owned child is reaped.

## 6. Not covered / not claimed (this slice)

- **Scores on Jack's llama.cpp b11510 and the p50 against `SAGE_RERANK_TIMEOUT_MS=2000` are not
  measured here.** Nothing is built or run on the lane's laptop; the artifact is graded in CI.
  The startup latency is reported, and the timeout is NOT raised without a measured p50.
- **The on/off A/B on Jack's own queries** follows in a second MR with its run published; it does
  not block this slice.
- **`install.ps1` (Windows)** does not fetch the reranker yet; a Windows install reports "no local
  reranker record" and runs with `SAGE_RERANK_ENABLED=0` (loud, not silent).
- **The gate half of #436** (`SAGE_HUNCH_*`) is slice S2/S4, not this page.
