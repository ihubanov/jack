# Spec: the managed reranker tier (#436 S1)

**Area:** `area::sage` · **Issue:** #436 (slice S1) · **Status:** spec — the pinned model, the
node's managed sidecar, the setup routes Jack drives, and what the session reports.
**Nature:** implementation contract for this slice. The problem it closes is stated on the issue:
a normal install shipped no reranker and set no `SAGE_RERANK_*`, so hybrid recall silently kept
RRF ordering; the operator's own launcher pointed at a `managed` endpoint nothing served, and
nothing said so.
**Companions:** `sage-embed-tier.md` (the embedder tier, which Jack still owns),
`sage-ownership.md` (the node sentinel this record lives in), `sage-setup.md`.

**Operator ruling (2026-11-02, #436 note 23955):** for the **managed** tier Jack uses **SAGE's own
reranker** and does not spawn one. It calls the node's setup routes once at first run, and a health
check calls `start` again when the probe fails, because SAGE never restarts a dead sidecar by
itself. One sidecar per device on loopback 8082, shared with the operator's node. Jack's own
**#505 GPU sidecar** (§2b) is a separate, opt-in path, not this ruling.

---

## 1. Records and pins

| file | written by | role |
|---|---|---|
| `<SAGE_HOME>/models/bge-reranker-v2-m3-Q8_0.gguf` | SAGE `rerankd` (or the guided `download`) | the pinned GGUF |
| `<SAGE_HOME>/rerankd.log` | SAGE `rerankd` | the **sidecar log** (written by the SAGE home that SPAWNED the sidecar; absent when this node adopted a shared one) |
| `<SAGE_HOME>/sage-gui.log` | Jack's spawn of the node (stderr redirect, #451) | the **node log**: SAGE's own fallback sentence lands here |
| `<SAGE_HOME>/rerankd.pid` | SAGE `rerankd` | adopt-or-spawn identity across node restarts |
| `<SAGE_HOME>/jack-rerankd.log` | Jack's own server (#505) | the **GPU** sidecar log the recall witness reads; the sentinel's `rerank.log` names it |
| `<prefix>/etc/jack/rerank-engine.json` | `install.sh` | the pinned engine list + reranker GGUF Jack launches on the GPU path (§2b) |
| `<config home>/sage/jack-node.json` → `rerank` | Jack's runtime | the **observed** tier: `managed`, URL, model, running, report, sidecar log, and the node's own read-back note |

Pinned model (SAGE's own `internal/rerankd` pins; `install.sh` also writes the same pinned GGUF
and engine list into `<prefix>/etc/jack/rerank-engine.json`, which the **#505 GPU path reads** —
the managed path still does not):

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
must not spawn a second server on that port, and must not stop the sidecar with its node.

**Ownership is the pid record, in every install mode (#536).** The fixed port is device-wide, so
"something answers on 8082" is not proof that the sidecar belongs to THIS install. The only witness
is the live `<SAGE_HOME>/rerankd.pid` under this install's SAGE data root — SAGE writes it when it
SPAWNED the sidecar. With no live record Jack refuses loudly, sends neither `setup/start` (which
would adopt the foreign process and persist `reranker_managed=1`) nor any `/v1/rerank`, and keeps
RRF ordering. The #509 `install_is_isolated()` exemption does not apply to the reranker: an
ordinary `~/.jack/sage` install is refused exactly the same way. (A sidecar the operator's own node
started under the SAME SAGE home is ours by the record; one another instance started is not.)

**An explicit `SAGE_RERANK_ENABLED=0` is OFF (#536).** Precedence, highest first:

1. `SAGE_RERANK_ENABLED=0` (or `off`/`false`/`no`) in Jack's environment, or Jack's own off write
   when it has no endpoint, is OFF. No `/v1/rerank` reaches any reranker, nothing is adopted, and no
   `setup/start` is posted, whatever `reranker_managed` the node stored.
   **The off save is unconditional** (#536 regression, build d3853f69): when reranking is off (or no
   GPU reranker is planned) Jack ALWAYS posts the node-operator settings save
   `POST /v1/dashboard/settings/reranker {"enabled":false}` — never gated on the current
   effective/setup read, and never skipped because the sidecar answering 8082 is foreign. The write
   is to THIS node's settings, not a DB edit and not a signal to another instance's process
   (adoption/probing is still ownership-gated). The effective read can look disabled while the
   saved preference is still enabled, which is how the preference resurrected the CPU sidecar at the
   next boot; only the save clears it. The result is then verified with a bounded poll (5 s) of the
   node's effective settings, and `verified` requires the save to be accepted AND the report to say
   disabled — a masked "off" read after a refused save is not evidence. A save that is refused, or
   a report that never converges, is loud.
2. A configured **remote** reranker (`JACK_RERANK_URL`, §2d) is the operator's opt-in for a
   shared endpoint: Jack starts no local engine, reserves no VRAM for one, and hands the node the
   remote URL. It beats the local tiers on purpose — a host with a usable GPU must still honour
   `JACK_RERANK_URL`. An unreachable remote is OFF (§2d), never a local engine and never the
   managed CPU sidecar.
3. A GPU placement is Jack's own GPU reranker (§2b), whether the switch is `=1` or unset. A GPU
   start that fails degrades to OFF — **never** to SAGE's managed CPU sidecar.
4. An explicit `SAGE_RERANK_ENABLED=1` with no GPU placement is the operator's opt-in for the
   managed CPU sidecar (§3). This is the only way the CPU tier is selected, on a laptop or a
   CPU-only host.
5. Unset with no GPU placement is OFF. There is no implicit CPU fallback.

## 3. First run and the health check — the setup routes

**This section applies only in the explicit-opt-in managed mode (#536):**
`SAGE_RERANK_ENABLED=1` in Jack's environment with no GPU placement. The default (unset) and the
explicit off never reach these routes.

## 2b. Jack's own GPU reranker (#505)

**Operator ruling (2026-11-06, #505):** every local model goes on the GPU first. SAGE's managed
`rerankd` is CPU-only by design, so the GPU path is Jack's own server, started **only** when the
placement's fit calculation grants the reranker its 392 MiB on an enumerated device AND
`<prefix>/etc/jack/rerank-engine.json` names a launchable engine + the pinned GGUF. The record is
written by `install.sh` with the same verified engines as the embedder; no new pin is introduced.

| step | what Jack does |
|---|---|
| fit | includes the reranker in the same ascending-VRAM plan as the judge and the embedder. No record ⇒ the request is `gpu_capable: false` and the plan says CPU. No inventory ⇒ `Unverified`, and Jack does **not** start a GPU reranker. |
| start | `llama-server --embedding --pooling rank --rerank -ngl 99 -c 2048 --host 127.0.0.1 --port <dynamic>`, with the pinned reranker GGUF. **Engine order:** on a device the fit placed as CUDA, Ollama's bundled `<SAGE_HOME>/ollama/lib/ollama/llama-server` with that backend's environment (`LD_LIBRARY_PATH=<variant>:<dir>`, `GGML_BACKEND_PATH=<variant>/libggml-cuda.so`, the same shape `placement::list_devices_command` uses); then the install record's `cuda/` engine (the FRESH-home case: it is the only CUDA backend before the node installs Ollama); otherwise the install record's Vulkan/Metal prebuilt; CPU last. An operator's `OLLAMA_LLM_LIBRARY` wins (`cpu`, or an explicit `cuda_v*` runner). Measured by the operator on the MX130: the bundled CUDA engine ~750 ms warm for the 10-document shape vs 2,556 ms on the Vulkan engine (over the 2000 ms budget) — the reason for the preference; a fresh-home CUDA start measured 775 ms warm. The port is chosen at start (`0`-bind), recorded in the sentinel, and **never 8082**. Readiness is a real two-document `/v1/rerank` ranking probe; the child is killed and reaped if it fails. Spawning and finishing are separate (see §2c): the URL is handed to the node as soon as the process is spawned. |
| point SAGE | spawn env `SAGE_RERANK_ENABLED=1`, `SAGE_RERANK_KIND=llamacpp`, `SAGE_RERANK_URL=http://127.0.0.1:<port>`, `SAGE_RERANK_MODEL=BAAI/bge-reranker-v2-m3` (deliberately distinct from SAGE's managed display name, so the node's health report can tell the two servers apart). On a **fresh** node this is sufficient and NO HTTP write may happen: SAGE adopts the env at boot, nothing writes `reranker_managed=1` except `POST …/setup/start` (which the unmanaged path must never call), and the effective settings route already names our endpoint. The save is posted **only** when that effective config reports a genuinely stale preference (a different URL, or the reranker OFF). On such a node the supported headless clear is a **node-operator** save (`isCEREBRUMOperatorRequest`): `X-Agent-ID` must equal the node's own `NodeOperatorAgentID` — the CEREBRUM Root key at `<SAGE_HOME>/agent.key` — with a valid SAGE signature. The body is `{"enabled":true,"url":…,"model":…,"kind":"llamacpp"}`; it probes the URL (2-doc rerank, 6 s), writes `reranker_managed=0`, and stops the managed sidecar. Jack's **companion** key is an ordinary agent and is refused 403, so it is never used as a fallback. |
| verify | the node's **effective** configuration, never the fact that Jack posted: `GET /v1/dashboard/settings/reranker` → `enabled && url == ours` (`web/handler_reranker.go`; it reports the live `store.RerankerInfo()` = the attached `embedding.HTTPReranker` with persisted prefs applied, i.e. what hybrid recall calls). `/v1/dashboard/health` → `embedder.reranker.enabled` with our distinct label is the fallback for a build without the settings route. `setup/status` is **not** a confirmation surface: it describes only the MANAGED `rerankd` sidecar (`web/reranker_setup_handler.go`), so on a fresh node that adopted `SAGE_RERANK_*` at boot it says `running=false, url=""`. |
| stop | teardown reaps the recorded pid **only when** the sentinel's `rerank.owner == "jack"`, by pid + start time. A SIGKILLed Jack is covered by `PR_SET_PDEATHSIG`. SAGE's managed sidecar (no `owner` field) is never signalled. |
| cache (#506) | both launch environments — Jack's own engine **and** the node (which passes it to SAGE's managed Ollama and its runner) — carry `CUDA_CACHE_PATH=<config home>/cuda-cache` and `CUDA_CACHE_MAXSIZE=4294967296`. The directory is created by the spawn path, not by the pure command builder. An operator's own `CUDA_CACHE_PATH`/`CUDA_CACHE_MAXSIZE` always wins; the un-overridden half is still supplied. |

Fallbacks, each loud and never a dead endpoint: no device fit, no record, or a readiness failure
(including every engine over the warm budget) ⇒ **no reranking** (#536; never the CPU sidecar). A
node-operator save that is refused/fails, or a node whose effective settings still name another
endpoint (or report OFF), ⇒ `Fallback`: Jack stops its server and turns reranking OFF, clearing any
stored managed preference. If
the save is accepted but the node's report cannot be read, Jack leaves its server up and reports
`UNVERIFIED` — stopping it could create the dead endpoint this path exists to avoid. A home with
no node-operator key (only the companion) is reported rather than faked, and falls back. The recall
fallback (`RERANK FALLBACK`) is unchanged: Jack's server writes `<SAGE_HOME>/jack-rerankd.log`, and
the sentinel's `rerank.log` points the witness at it.

The guided setup routes (`setup/status`, `install-engine`, `download`, `start`) are
`web/reranker_setup_handler.go`, inside the dashboard router's protected group. Their operator
authority is the dashboard SPA's **browser shape** — `Origin` equal to the request authority plus
`Sec-Fetch-Site: same-origin` — and **no agent identity**. Jack signs nothing here. The node's
browser arm (`web/handler.go` `isLoopbackCEREBRUMBrowserRequest`) rejects any request carrying
`X-Agent-Id` outright, and `cerebrumBrowserLocalityGate` answers a signed non-operator with
**403** even when both browser headers are present. Measured on a scratch node (#447): browser-only
**200**, the same headers plus `X-Agent-Id` **403**, bare unsigned **403**. SAGE notes the header
pair is not identity and only works with vault encryption off; the settings save above does NOT
use it.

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

## 2c. First start on a fresh home, the warm-budget rejection, and cold start (#505 gaps 1–3)

A fresh SAGE home has **no** `<SAGE_HOME>/ollama`: the node installs Ollama on its first boot, but
Jack spawns the reranker *before* the node and points it at the endpoint at node boot. On that home
the only engines are the install record's. The Vulkan prebuilt is not an acceptable first-start
engine: the operator measured it at **2,430 ms warm** for the ten-document shape (second run
1,505 ms), over `SAGE_RERANK_TIMEOUT_MS=2000`. `install.sh` therefore also fetches the pinned
**llama.cpp b11510 CUDA 12.8** prebuilt into `lib/jack/llama/<pin>/cuda/` (linux-x64, and only when
an NVIDIA device is visible) and writes it FIRST in `rerank-engine.json`; it is not added to the
embedder's record. The CUDA prebuilt links `libcudart.so.12`/`libcublas.so.12` at runtime, so when
the loader cannot resolve them the installer also ships the release's `cudart` archive beside the
binary. Install-size impact: **+164 MiB** download / 213 MiB on disk with a system CUDA 12 runtime;
the runtime archive adds **+567 MiB** download / +829 MiB on disk (≈1.06 GiB total) when the loader
cannot resolve CUDA 12. The runtime must recognise that
engine: `RerankLocation::probe_bins` puts it in the `--list-devices` list before the Vulkan
embedder (otherwise the MX130 enumerates as a Vulkan device), and `engine_candidates` prefers it on
a CUDA placement. A machine without CUDA still selects the Vulkan/Metal engine.

**The install record is independent of the embedder.** Observed on a fresh-prefix bundle install
with the laptop config `JACK_EMBED_LOCAL=skip` (Jetson embeddings, local reranker): the installer
printed `skipping the local embedder` and installed **no reranker at all** — no GGUF, no engines,
no CUDA fetch — because the reranker block was nested inside the embedder branch after the embedder
GGUF verified. `install.sh` now decides the two tiers separately and fetches the shared prebuilt
engines once for whichever tiers are on: `JACK_RERANK=skip|fetch` is the reranker's own switch, and
its `auto` default fetches on a network install, installs from a LOCAL source's own pinned assets
(an offline `--from` tarball/directory, or the installer run from an unpacked tarball), or whenever
`JACK_EMBED_LOCAL` is set explicitly (the remote-embedder + local-reranker configuration).
`JACK_RERANK_CUDA=skip` remains a separate knob: it writes the Vulkan/CPU engines only and says
that no CUDA download or disk is paid. A bare offline/tarball install with no `JACK_*` set (the CI
`install-smoke` shape) still PULLS neither tier: the tier phase resolves the source's own pinned
archives/GGUF (`<source>/lib/jack/assets/`, `<source>/lib/jack/models/`, or a copied prefix's
`<source>/lib/jack/llama/<pin>/<backend>/`) and never downloads, so no multi-GB artifact is
transferred there. A source that carries no asset writes no record and says loudly that NO Jack
reranker was installed and that recall uses SAGE's managed sidecar on `127.0.0.1:8082` (shared with
the operator's node), else keeps RRF ordering — never a silent fall-through (#510). An explicit
`JACK_RERANK=fetch` on a local source opts back into the download. In the `JACK_EMBED_LOCAL=skip`
case the installer writes only `<prefix>/etc/jack/rerank-engine.json` (CUDA engine first, then
Vulkan/CPU) with the pinned `lib/jack/models/bge-reranker-v2-m3-Q8_0.gguf`.

**The warm budget is a gate, not a report.** `try_finish_within` (bounded session path) and
`finish_best` (background) both measure the ten-document call after readiness; if it exceeds the
budget the child is killed and the NEXT candidate is tried (operator `OLLAMA_LLM_LIBRARY` →
bundled/record CUDA → record Vulkan/Metal; CPU is not a second server on a GPU plan). Each
rejection is written to the `jack-rerank:` debug sink as `engine <name> rejected: warm 10-doc probe
<ms> ms EXCEEDS SAGE_RERANK_TIMEOUT_MS=<budget> — trying the next engine`, and an accepted server's
evidence line carries `rejected <name>: …`. When no candidate meets the budget the placement FAILS:
the reason (with every measured number) goes to `report_jack_rerank_failure` and the existing
managed-sidecar fallback, and no Jack server is kept.

**The shared JIT cache and the true first run (#506).** The shipped `libggml-cuda` embeds SASS
only for some architectures; a compute-5.0 card uses only `sm_50` PTX, so the driver JIT-compiles
the kernel set at module load. The supervisor's host probe measured **144.8 s** from spawn to
`/health==200` with an EMPTY dedicated cache, **9.8 s** on the second start, and 11.2 s / 9.1 s
with the host's already-populated default cache — the last arm was not a true cold control. So a
warm cache is inside Ollama's hard-coded 30 s discovery watchdog and a true first-ever cold is
outside every deadline, which is why the env pair is only half the answer. **Ordering in the
code:** `sage_node::ensure` spawns Jack's reranker (`start_planned_rerank`) BEFORE the node
(`start_locked` → `spawn_and_wait`), so the reranker's load reaches the shared cache first; on a
warm home it launches Ollama's bundled engine (the same `libggml-cuda` the judge uses), so the
judge's later load finds the kernel set warm. **What the first-ever run still does:** if no warmed
cache exists yet (fresh install, first boot, cache evicted), the judge's own load is still a true
cold JIT. Its liveness probe (`JUDGE_HEALTH_TIMEOUT`, 60 s) times out or Ollama's 30 s watchdog
fails the runner, so `reconcile_judge` reports the judge **UNAVAILABLE** for that session: writes
are HELD (fail-closed, #272), the loud notice names the reason, and no gate-ON banner is printed.
It is never silent and never a fake accept. A warm home (the cache persisted from the previous
run) is the ~10 s path.

**The cache does NOT make the judge a full GPU model.** The supervisor's 2026-11-09 measurement,
with the reranker resident on the MX130, found Ollama's auto-fit offloaded only **8 of 26** judge
layers (≈ 18/26 on the CPU). `CUDA_CACHE_PATH`/`CUDA_CACHE_MAXSIZE` change only the JIT time; they
do not change the fit calculation or the offload decision. This change therefore does **not** claim
the judge is on the GPU (and must not be described as "GPU-first" on its account): it remains
**partially** offloaded, **8/26 layers** as measured, with the rest on the CPU. Jack does not set
`-ngl` on SAGE's managed Ollama, and the CUDA-cache change does not tune the offload count. The
separate #505 judge-half model (`docs/spec/sage/sage-memory-gate.md` §2.2) does: a GPU placement
derives a tag with an explicit `PARAMETER num_gpu 99`, measured at 26/26 layers. A stub cannot
prove a device offload; the 8/26 and 26/26 numbers are the supervisor's device measurements,
quoted as such.

**Cold start is bounded, then off the session's critical path.** The operator measured a CUDA cold
readiness of **33,979 ms** (first answer, model load and kernel warm-up included) against ~775 ms
warm. The start is split: `spawn_first` picks the port and spawns the engine (milliseconds), then
`try_finish_within` gets a **3 s grace** (`READY_GRACE`). A warm-cache engine answers inside the
grace and takes the exact pre-async
reconcile/record path; a genuinely cold one is returned alive, the node still receives the URL in
its env triple, and `finish_planned_rerank` runs readiness + the warm budget walk in a background
thread after the node is up. A turn therefore waits at most the 3 s grace, never for the 34 s load;
a recall that races the load falls back to RRF, which SAGE logs. The provisional sentinel record is
`warming: true`, so an attacher does not mistake the load window for "no reranker" and start the
managed sidecar behind a running node.

## 2d. The operator's remote reranker (#676)

**Why.** In the KAI-online shape many per-user Jack instances each run a managed SAGE node, and the
fleet shares ONE remote embedder and reranker. The embedder (`JACK_EMBED_URL`) already accepts a
remote endpoint; the reranker did not. Every per-user node would otherwise have to pay a local model
load (and ~392 MiB of VRAM) to serve a reranker the fleet already runs once.

**The judge is deliberately NOT shared.** SAGE's memory judge is the built-in per-node engine the
gate depends on (`JACK_SAGE_MEMORY_GATE`, on by default; `sage-memory-judge:v17b` under SAGE's managed
Ollama). There is no fleet judge endpoint for it, and `JACK_JUDGE_URL` is Jack's own code-verification
judge — naming it does not point the memory gate anywhere. Worse, setting `JACK_JUDGE_URL`,
`JACK_JUDGE_MODEL`, `JACK_JUDGE_API_KEY` or a judge mode makes `judge_config().configured` true, and
`managed_judge_provisionable` then refuses to provision SAGE's managed judge at all. A fleet rollout
therefore sets the two shared tiers and leaves the judge per node: `JACK_SAGE_MEMORY_GATE=on`
(explicit, so a keyword-only install still provisions it, #448) and no `JACK_JUDGE_*` URL/model/key/mode
in the launch env.

**Opt-in, never default.** The tier is configured by exactly four environment variables, all of
them Jack's own names (#153 class 2) and none of them a vendor-shared name:

| variable | meaning |
|---|---|
| `JACK_RERANK_URL` | the remote's BASE URL (`http://host:8082`). **The opt-in**: absent or empty means today's behaviour is untouched — the local GPU tier, the managed CPU opt-in, or off, exactly as §2 reviews them. |
| `JACK_RERANK_MODEL` | the model label sent as `model` (`BAAI/bge-reranker-v2-m3` when unset) |
| `JACK_RERANK_KIND` | the wire dialect, `llamacpp` (default) or `tei`. Threaded to the node as `SAGE_RERANK_KIND`, used by Jack's probe, and persisted by the node-operator save. **All three must agree**: a TEI endpoint answers a bare `[{index,score}]` array, which a llama.cpp decoder rejects as "no `results` array". |
| `JACK_RERANK_API_KEY` | an optional bearer credential for Jack's own probe, held as a `Secret` |

`llamacpp` is the default because that is the dialect #676 shipped with: `POST /v1/rerank` with
`{model,query,documents}`, answering `{results:[{index,relevance_score}]}`. `tei` probes
`POST /rerank` with `{query,texts}` and decodes the bare array (scores are probabilities, not
logits; SAGE only sorts by them). An unrecognised spelling (including the historical `managed`)
keeps the llama.cpp default rather than silently changing an install's dialect.

`JACK_RERANK_URL` may be written with or without a path: a trailing `/v1/rerank` or `/v1` is
stripped, because `SAGE_RERANK_URL` is a **base** and the node appends the dialect's path.
Accepting both is the same lesson as `normalise_embed_endpoint`: appending the path to a URL that
already carries one produces `.../v1/rerank/v1/rerank` (404), and the reranker then degrades to
RRF with no visible cause.

**What happens when it is set.**

* **No local engine is started, and none is reserved for.** `start_planned_rerank` is not called,
  so no `llama-server` child exists and no engine from the install record is launched. The boot
  fit's `ModelRequest` for the reranker is forced to **CPU-only** (`gpu_capable: false`) while a
  remote is configured: the reranker's ~392 MiB is otherwise reserved on the card for a process this
  run never launches, which can evict the embedder or the judge (§2b/§2c reserve it only for a real
  GPU start).
* **The node gets the endpoint through the EXISTING env triple** — `SAGE_RERANK_ENABLED=1`,
  `SAGE_RERANK_KIND=llamacpp`, `SAGE_RERANK_URL=<remote base>`, `SAGE_RERANK_MODEL=<label>`. No new
  SAGE variable is introduced, so a node build that predates this change reads it as an ordinary
  env-adopted reranker.
* **The node's own read-back is the verdict**, exactly as for a local engine: Jack probes the
  endpoint (`POST /v1/rerank`, shape AND ordering checked — a TEI `/rerank` or an embedding server
  is rejected with the reason), then requires the node's effective settings to name that endpoint
  (`reconcile_jack_rerank`). A node whose stored preference names something else is moved with the
  same node-operator save §2b uses; the read-back must then confirm it.
* **The sentinel records `tier: "remote"`, `owner: "operator"`** with the URL, the model and
  `verified`. There is deliberately **no `pid`/`starttime`**: Jack owns no process here, and a
  fabricated pid would make every stop path try to signal something. Jack also never stops the
  remote — it is not Jack's process.

**Failure is OFF, loudly.** An unreachable remote (connect refused, non-200, a
`/v1/rerank` that will not order the probe documents, or a node that will not confirm it) turns
reranking **off**: `report_remote_rerank_failure` names the endpoint and the reason on both visible
surfaces (§5), recall keeps RRF ordering, and `disable_rerank` additionally clears any stored
managed preference so a later boot cannot resurrect a sidecar nobody asked for. It never starts a
local engine, never adopts SAGE's managed CPU sidecar, and never falls back to one (#536).

**Honest scope limit for `JACK_RERANK_API_KEY`.** The key authenticates **Jack's own reachability
probe** only. SAGE has no reranker API-key variable in this tree, so the **node is not handed a
credential** and a keyed remote that the node must authenticate to is not yet supported; Jack says
so plainly (`jack: JACK_RERANK_API_KEY is set — it authenticates Jack's own probe only; …`) instead
of implying the node can use it. The other direction is a hard rule: the key is a `Secret` (#475),
it never enters a log line, an error string or `jack-node.json`, and the tests assert its absence
from both surfaces rather than trusting the type.

**Fleet rollout (KAI Online shape).** Per-user Jack processes — and the fleet agents' Jack processes —
get the shared tiers and keep the built-in judge:

```
# shared tiers (host :9501 serves /v1/embeddings and /rerank)
JACK_EMBED_URL=http://172.30.40.9:9501/v1/embeddings   # whatever the fleet embed URL already is
JACK_RERANK_URL=http://172.30.40.9:9501                 # BASE only; the node appends /rerank
JACK_RERANK_KIND=tei
JACK_RERANK_MODEL=BAAI/bge-reranker-v2-m3

# built-in memory judge stays per node (no fleet judge endpoint exists)
JACK_SAGE_MEMORY_GATE=on
```

Two env values break this and must NOT be in a launch environment:

* `SAGE_RERANK_ENABLED=0` — an explicit off outranks a configured remote (§2 precedence), so the node
  is left with no reranker even though `JACK_RERANK_URL` is set. Leave it unset; Jack writes the node's
  value itself from the resolved mode.
* `JACK_JUDGE_URL` / `JACK_JUDGE_MODEL` / `JACK_JUDGE_API_KEY` / `JACK_JUDGE_MODE` — these configure
  Jack's code-verification judge, not SAGE's memory judge, and their presence makes
  `judge_config().configured` true, which makes `managed_judge_provisionable` refuse to provision the
  managed memory judge. Provisioning checks this, so verify on the node itself
  (`GET /v1/dashboard/health` → `memory_gate.enabled`) rather than trusting the launch env.

**Graded by.** `crates/jack-cli/tests/rerank_gpu_wiring.rs`
(`a_configured_remote_reranker_starts_no_engine_and_reaches_the_node`,
`an_unreachable_remote_turns_reranking_off_without_a_local_engine`), the unit rows
`an_explicit_off_beats_the_stored_preference_and_the_cpu_tier_needs_an_opt_in` (remote + explicit
off), and `wire`/`jack-config` unit tests for the URL normalisation and the `JACK_*`-only key
chains. The unconfigured case is pinned by every other test in that file, which run with no
`JACK_RERANK_URL` and must still start the local GPU engine.

## 4. Evidence — Jack's own probe, not just "the node said so"

Once the status says the sidecar runs, Jack sends two real `POST /v1/rerank` calls to the reported
URL (default 8082):

- a fixed two-document **ranking** probe: one document names the probe, one is unrelated, and the
  first must strictly outrank the second. A server in the wrong dialect, with swapped arguments,
  or answering for another model is rejected with the reason. Scores are raw cross-encoder
  **logits**, not probabilities (measured: `-0.083` / `-10.64`; a real list spans `-11.0 … 10.65`),
  so only finiteness is required, not a `[0,1]` range.
- a ten-document **warm** probe — the shape a real hybrid recall sends (`top_k = 5` × SAGE's
  oversample 2). The two-document readiness call above is the discarded warm-up; only this warm
  ten-document cost is printed beside the **`SAGE_RERANK_TIMEOUT_MS`** budget (default 2000 ms)
  and flagged when it exceeds it. A cold first answer (measured 5,463 ms on the Vulkan engine,
  model load/engine warm-up included) is labelled `cold readiness` and is never presented as the
  budget check.

The evidence line names the URL, model, the **cold** first-answer latency, the **warm**
ten-document cost, and **SAGE's sidecar log path**:

```
jack: managed reranker at http://127.0.0.1:8082 (model bge-reranker-v2-m3 (Q8_0)) — cold
readiness <ms> ms, warm 10-doc probe <ms> ms vs SAGE_RERANK_TIMEOUT_MS=<budget>; sidecar log
<SAGE_HOME>/rerankd.log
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

Teardown does **not** touch SAGE's managed reranker. The embedder is stopped by identity with the
node; the managed sidecar is SAGE's, is shared with the operator's node, and is re-adopted on the
next boot. Jack's **own** GPU server (§2b) is different: its sentinel record carries
`owner: "jack"`, and the last attacher's teardown stops it by pid + start time.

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

## 5d. The candidate pool and the RRF fallback (#451)

**Pool sizing moved into SAGE, and Jack sets its cap.** Up to v11.23.x the post-v23 recall handler
replaced every caller's `top_k` with its disclosure scan limit
(`api/rest/memory_handler.go` `appV23DisclosureRecallScanLimit = 100`), and the store sized the
rerank pool from that scan limit — which is why a `top_k=5` recall was measured sending **docs=100**
per `/v1/rerank` call. **SAGE v11.25.1 (upstream PR #528) decouples the two:** the handler passes
the caller's `top_k` as `RerankTopK` (`api/rest/memory_handler.go` `RerankTopK:
requestedRecallTopK(req.TopK)`), and `internal/store/sqlite.go` `SearchHybrid` sizes the pool from
it (`rerankTopK × oversample`), hard-capped by `SAGE_RERANK_MAX_CANDIDATES`
(`internal/embedding/reranker.go`).

Jack's side is:

- **Cap the ask.** `MAX_RECALL_TOP_K = 20` (`crates/jack-sage/src/wire.rs`), matching the node's own
  dashboard recall clamp. Jack's ordinary recall asks `top_k = 5` (a 10-document pool at SAGE's
  oversample 2).
- **Set the pool cap, device-aware.** At node spawn Jack exports `SAGE_RERANK_MAX_CANDIDATES` = **10**
  on a CPU tier (the measured fit for `SAGE_RERANK_TIMEOUT_MS=2000`) and **40** on a GPU tier (the
  full ask, 20 × oversample 2). An operator's own value in Jack's environment is passed through.
  SAGE reads it once at boot; an attacher is governed by the running node's value (restart it to
  apply a new cap). SAGE's managed sidecar currently starts CPU-only (no `-ngl`), so the CPU bound
  is the default in practice.
- **Abort what it can.** The recall POST uses a socket deadline of `SAGE_RERANK_TIMEOUT_MS + 10 s`
  rather than the generic 60 s. When it fires the connection is closed, which is the only abort a
  plain HTTP recall can send; the node's request context — and the rerank call it runs under — is
  cancelled by that disconnect. A test holds the node's answer and asserts the peer FIN.
- **Report the fallback, never silently.** Two logs witness a recall: SAGE's `rerankd.log` (llama.cpp
  slot lines) and, since #451, the node's own stderr captured to `<SAGE_HOME>/sage-gui.log`. A
  positive signal wins: SAGE's own sentence `hybrid recall reranker failed; results kept RRF order`
  (the fallback's control-flow position; rate-limited to 1/min), then the sidecar's terminal line.
  A witnessed fallback sets the envelope's `rerank_note` and logs `jack-rerank-fallback: RERANK
  FALLBACK: …` on **every** recall; only the first in a process is also announced on the ordinary
  screen. A log that cannot be read is reported as `UNVERIFIED` in `--debug` **without** a result
  note (a missing log is a client-side gap, not proof of RRF order) — and it is never an early,
  silent return. A completed rerank adds nothing to the turn.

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

#451 pool measurement (Jetson AGX Orin, 12 cores, CPU tier, pinned `bge-reranker-v2-m3-Q8_0`,
the Jetson's own llama.cpp `0.6.0-dev`, `-ngl 0`, one sidecar; loadavg 1.8/2.0/1.2 at start):

| pool (docs) | p50 | p95 | n | records |
|---|---|---|---|---|
| 10 | **779 ms** | 783 ms | 5 | ~30 tokens |
| 20 | **2335 ms** | 2950 ms | 5 | ~30 tokens |
| 50 | **5946 ms** | 6469 ms | 5 | ~30 tokens |
| 100 | **7718 ms** | 7718 ms | 3 | ~30 tokens |
| 10 | **1443 ms** | 1446 ms | 5 | ~110 tokens (record-like) |
| 20 | **2874 ms** | 2879 ms | 5 | ~110 tokens |
| 50 | **7173 ms** | 7173 ms | 3 | ~110 tokens |
| 100 | **14 314 ms** | 14 314 ms | 3 | ~110 tokens |

Only a 10-document pool fits `SAGE_RERANK_TIMEOUT_MS=2000` on this CPU tier; 20 already exceeds it.
The 100-document pool measured earlier through the node was 40.1 s p50 / 48.8 s p95 on the same
class of device (an even longer document set; #436 note 24242).

Still open:

- **Operator-measured, NOT this branch's (engine preference).** The isolated MX130 run measured the
  prebuilt Vulkan b11510 engine at cold readiness **4,318 ms** and warm 10-doc **2,556 ms** (over
  `SAGE_RERANK_TIMEOUT_MS=2000`), while Ollama's bundled `llama-server` with `cuda_v12` did
  **~750 ms warm** for the same 10 documents on the same card. The **fresh-home** run then found
  the recursion in that preference: with no `<SAGE_HOME>/ollama` yet, the reranker fell to the
  Vulkan prebuilt and Jack accepted its **2,430 ms** warm (second run 1,505 ms) while CUDA cold
  readiness was **33,979 ms**. This branch ships the pinned CUDA engine in the rerank record,
  rejects an over-budget engine instead of keeping it, and moves the cold wait off the session's
  critical path. UNMEASURED here: the fresh-home rerun end to end (CUDA chosen on first start,
  warm under budget, and a turn that does not wait for the 34 s load) — the operator's rerun is
  the witness. The CI tests use stand-ins (a 1.2–2 s warm probe against a 300–500 ms budget); they
  do not load a model and do not exercise a real CUDA device.
- **The CUDA cold start is ~34 s on compute 5.0 (#506).** The operator measured CUDA cold
  readiness at **33,979 ms** against ~775 ms warm on the MX130. Read-only inspection of the shipped
  b11510 engine: SASS is embedded only for `sm_86`/`sm_89`/`sm_120a`, while PTX is embedded for
  `sm_50`/`sm_61`/`sm_70`/`sm_75`/`sm_80`/`sm_90` — a compute-5.0 card can only use the `sm_50`
  PTX, so the driver JIT-compiles the kernel set on module load; that is the likely source of the
  cost. The driver cache directory
  (`~/.nv/ComputeCache`) had entries written during the run, but a warm second start and the effect
  of pinning `CUDA_CACHE_PATH`/`CUDA_CACHE_MAXSIZE` are UNMEASURED; shipping `sm_50` SASS would be
  a packaging change. Recall during the window is safe and loud: SAGE's rerank budget expires, RRF
  order is kept, and the fallback is logged/reported as `RERANK FALLBACK`.
- **Operator-measured, NOT this branch's (confirmation).** The isolated node's `sage-gui.log`
  carries `hybrid recall reranker enabled … url=http://127.0.0.1:42165` with **no** `setup/start`
  call, yet the old `setup/status` check saw no reranker and fired a needless node-operator save.
  The effective settings route is now the witness; the fresh/stale/refused arms are tested against
  stand-ins, not the laptop.
- **RESOLVED in the pin bump:** SAGE **v11.25.1** (PR #528) sizes the pool from the caller's
  `top_k × oversample` and honours `SAGE_RERANK_MAX_CANDIDATES`. The pool-cap handoff is closed for
  this node version; the earlier 100-document measurement stays as the evidence that motivated it.
- **The sidecar log is only readable when THIS node spawned the sidecar.** On a shared device the
  operator's SAGE home owns the `8082` sidecar and writes `~/.sage/rerankd.log`; Jack's node
  adopts it and its own `rerankd.log` never appears. `--debug` then says `UNVERIFIED` unless the
  node log carries SAGE's fallback sentence — honest, but not a completion proof. SAGE exposing the
  sidecar log path on `setup/status` (or a `rerank_completed` field on the recall response) would
  close this; file it with sage-repo-dev if it matters.
- **A real recall through SAGE v11.25.1 on the Jetson is UNMEASURED.** The pinned `sage-gui` WAS
  built natively on the Jetson and reports `v11.25.1 (commit 62723cc…)`, and the pinned reranker
  GGUF was fetched there with its sha256 verified. But a fresh node refused the Root identity for
  recall ("the node refuses agent enrollment for Root"), and a companion-identity seed wrote
  **0/12** (a fresh node has no owned/writable domain: `agents`/`domain_registry`/`access_grants`
  are empty), so recall returned 0 records and SAGE never invoked the reranker for a recall. The
  supporting number is Jack's own steady **10-document** probe — the shape a `top_k=5` recall
  sends — through the node's adopted sidecar: **320–367 ms** vs `SAGE_RERANK_TIMEOUT_MS=2000`,
  pool **10**, completed. That is NOT the recall proof. `SAGE_RERANK_TIMEOUT_MS` is unchanged
  (no value is set from an unmeasured recall p95).
- **The v11.23.x ON arm** measured `docs=100` per `/v1/rerank` and was cancelled at the node's
  timeout; that is the earlier evidence the v11.25.1 pin's PR #528 closes, and it stays as history.
- **The on/off A/B on Jack's own queries** continues off this laptop; it does not block this slice.
- **The Metal/GPU tier was not measured** on the earlier host: it answered a Metal OOM while a CI
  job held its memory. The managed sidecar's `-ngl` is SAGE's choice, not Jack's.
- **`install.ps1` (Windows)** does not fetch the reranker; a Windows node without SAGE's managed
  `rerankd` reports "does not expose the managed reranker" and recall keeps RRF ordering (loud,
  not silent).
- **The gate half of #436** (`SAGE_HUNCH_*`) is slice S2/S4, not this page.
