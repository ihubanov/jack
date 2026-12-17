# The memory gate (Jack, #436 S3)

SAGE can ask a local judge whether a proposed memory is *lasting* knowledge before its voter
accepts it. Jack wires that gate to **SAGE's own judge**, served by SAGE's **managed Ollama**, and
keeps the review path visible. Jack ships **no** judge model, **no** serving engine, and **no**
shim.

## 1. Who owns the judge

Nobody on Jack's side (operator ruling 23955). The pinned node builds the gate itself from
`SAGE_LOCAL_JUDGE_MODEL=sage-memory-judge:v17b` at boot; the model lives in the **one managed
Ollama per device**, on `127.0.0.1:11434`, which SAGE installs, starts, probes and restarts.

Route (b) — a Jack-spawned `llama-server` plus a bundled Hunch service, with a lasting-floor
shim — was qualified (SAGE maintainer note 23223) but is **not shipped**. The operator chose
route (a); this branch deletes route (b)'s launch path, the shim, the GGUF pin in `bundle.lock`,
and the install-time judge record. `hunch.pyz` remains in the bundle, but only as Jack's own
**dynamic-memory** judge (#224/#271), which is per session and is not SAGE's write gate.

The gate's decision behaviour is SAGE's own: accept at `p >= 0.9`, hold in `[0.5, 0.9)`, reject
below `0.5` (irreversibly). There is no intervening process: a held memory is surfaced by the
review/recall path; a rejected one is rejected. §3 explains why the gate is safe to run by
default: tasks never reach the judge and lifecycle noise is filtered before write.

## 2. Startup wiring

The gate is **on by default**. Setting `JACK_SAGE_MEMORY_GATE` falsy (`0`/`off`/`false`/`no`)
disables it per device. When it is on, Jack:

0. **seeds the pinned judge model into this install's store before a node boots** (#522, #503).
   SAGE's `EnsureJudgeModel` runs at node boot and starts a network pull when the tag is absent —
   on a fresh install that pull is redundant when a local store already holds the same
   content-addressed blobs, and it does not finish inside one turn: the node's shutdown cancels it
   and the gate is lost. Jack therefore checks `<SAGE_HOME>/ollama-models` first (a complete
   canonical manifest plus every referenced blob by declared size is a no-op), then tries the local
   source stores in order: the default config home of `$HOME` and of the OS account home (the
   operator's/shared store, including the J1 shape where `$HOME` itself is the scratch isolation
   root). The first source whose manifest and blobs are complete AND whose blobs hash to their
   digest is used: blobs are placed before the manifest (never a tag pointing at a missing blob),
   by **hardlink** on one filesystem and otherwise by a **copy** whose size is re-checked. Only the
   pinned `model` entry is written; source stores are read only, and `OLLAMA_MODELS` is never
   repointed at another instance's store (#509). A corrupt source is refused loudly and never
   linked.

   **The upgrade path is an attach** (#503). There is no separate upgrade command: `install.sh`
   replaces the binaries in place, and the first new binary either starts a node or attaches to the
   one the previous release left running. Both arms seed the pinned model: the owner arm before
   `start_locked`, and the attacher arm before it warms the running node and therefore long before
   that node is replaced. The managed store is content-addressed and the manifest is written last,
   so seeding beside a running engine is safe. The seed runs whenever the gate is enabled — the
   node builds the gate on every such boot, so the #448 opt-in that gates the expensive
   `install-ollama`/`start-ollama` streams deliberately does **not** gate this local-only step.

   **The remaining window is a genuine fetch.** The bundle ships **no** judge model (`bundle.lock`),
   so when no local store holds the NEW pin — the usual in-place upgrade where the new SAGE fetches
   a tag the old one never had — Jack cannot place it. SAGE then fetches it from its own registry at
   node boot and the gate holds every gated write, **unjudged**, until the fetch and load finish
   (the #503 observation: ~20 minutes). The seed says so on the NORMAL stream (what is fetched,
   from where, and the hold); this is a declared remaining window, not a silent one. A genuinely
   cold first install can still have its fetch interrupted by a shutdown;
1. boots the node with the gate's own environment: `SAGE_LOCAL_JUDGE_MODEL` naming the tag the
   #505 placement chose (§2.2), the placement's runner pin `OLLAMA_LLM_LIBRARY` (a CUDA runner by
   compute capability for a GPU placement, `cpu` when the judge does not fit, or absent when the
   inventory is unprobeable), and the cost pair `OLLAMA_KEEP_ALIVE=-1` +
   `LLAMA_ARG_THREADS=4` (#474, §2.1), and removes any inherited `SAGE_HUNCH_URL` /
   `SAGE_HUNCH_INCLUDE_DOMAINS` (they would make SAGE prefer a judge *service* over its managed
   judge). The FIRST boot always carries SAGE's stock tag; after the managed Ollama answers, a GPU
   placement creates/verifies the derived tag and restarts the node once onto it (§2.2). The node
   environment also carries the shared CUDA JIT cache pair —
   `CUDA_CACHE_PATH=<config home>/cuda-cache` and `CUDA_CACHE_MAXSIZE=4294967296` (#506) — which
   SAGE's managed Ollama (and its `llama-server` runner) inherits; an operator's own value wins and
   a missing half is still supplied. With the switch off the model name and the runner pin are
   removed and the cost pair is not set, so a launch environment cannot enable the gate behind
   Jack's back; the cache pair is set either way because Jack's reranker engine (a separate
   consumer) needs it too. A true first-ever cold JIT (~145 s in the supervisor's probe) is
   outside Ollama's 30 s discovery watchdog, so on a cold cache the judge is UNAVAILABLE for that
   session: writes are HELD (fail-closed, #272) with the loud notice, never silently accepted. The
   cache pair changes only the JIT time; the offload count is the separate §2.2 model, and the
   supervisor's 2026-11-09 measurement with the reranker resident found Ollama's auto-fit offloaded
   only **8 of 26** judge layers (≈ 18/26 on the CPU) — the reason the derivative exists;
2. reads the node's `GET /v1/dashboard/embeddings/status`, presenting the dashboard SPA's
   **browser shape only** — `Origin` equal to the request authority plus
   `Sec-Fetch-Site: same-origin` — and **no agent identity**. The node rejects any request
   carrying `X-Agent-Id` from its browser arm (`isLoopbackCEREBRUMBrowserRequest`) and 403s it in
   `cerebrumBrowserLocalityGate`, so the signed shape cannot be admitted however the headers are
   set (#447, measured on a scratch node: browser-only 200, signed 403, bare 403). The status
   fields are the node's own: `ollama_engine_installed`, `ollama_running`,
   `ollama_install_supported`;
3. when the runtime is absent, calls the node's own `POST /v1/dashboard/embeddings/install-ollama`
   (a `text/plain` stream terminating in `done: 0`) and then
   `POST /v1/dashboard/embeddings/start-ollama` (which spawns/adopts `ollama serve` on 11434 and
   persists the managed choice). Both are operator routes on the same gate, so they carry the
   same unsigned browser shape. A 401 or 403 is reported by name (encrypted dashboard / operator
   authority declined), never as "the node did not answer";
4. when either call **changed** the runtime, re-derives the #505 judge decision from a probe of
   the engines that NOW exist on disk (§2.2 — the plan-time probe cannot see an engine SAGE had
   not installed yet) and restarts the node **once** so SAGE's
   `EnsureJudgeModel` runs against a runtime that did not exist at the first boot. The node is
   stopped by pid + start-time (the same identity rule as every teardown) and started again; the
   embedding and rerank tiers are independent servers and stay up. A later run whose status
   already reports installed + running does **not** restart. An already-running runtime is also
   **verified** before it is trusted: SAGE's `start-ollama` *adopts* a healthy loopback API, so an
   engine orphaned by an earlier boot keeps the environment it was launched with. Jack reads the
   pid SAGE recorded (`<SAGE_HOME>/ollamad.pid`) and that process's own environment; only
   `OLLAMA_LLM_LIBRARY=cpu` **and** the two cost knobs below match the plan (#452, #474). On a mismatch Jack stops that process
   (SIGTERM to its group, then the pid, with the recorded start time guarding a recycled pid) and
   calls `start-ollama` again, whose replacement inherits the node's CPU pin; the node is then
   restarted once as above. A missing pid record or an unreadable environment is reported
   unverified and left alone;
5. reads the gate's state back from the node's **own** report, `GET /v1/dashboard/health` →
   `memory_gate.enabled` (the dashboard health route is unsigned, but carries the same-origin
   headers too, so it passes whichever way the node's router treats it). `On` sets
   `JACK_SAGE_GATE_ACTIVE` (which turns on the held-memory recall pass); `Off` while Jack asked
   for the gate, an `Absent` block (an older build), or an unreadable report each produce a loud
   pre-screen line saying facts are being stored **without** judging. The reading has **four**
   arms, and `Off` is only one of them (#368, #411): a report whose `enabled` is `true` with a
   `judges` count of **zero** is `Unjudged` — the gate is BUILT but has nobody to ask — never
   `Off`. A judge-less gate is inert (the node's own auto-voter quorum-commits behind it, §2's
   observed rows), so `Unjudged` holds nothing and sets no `GATE_ACTIVE_ENV`; but Jack still
   neither warms nor probes a judge, and an operator who asked for the gate gets a loud line
   saying facts are stored **unjudged**, with the sentinel's `judge.runtime` carrying the
   `judge unjudged: ` prefix so `jack vitals` FAILs the managed-judge row and names the state
   instead of SKIPping as "the gate is off". A report with no `judges` count at all (an older
   node) cannot prove zero and keeps the `On` reading. Jack never probes the model
   itself and never assumes the env it supplied took effect. The node's verdict is merged into the
   sentinel under `judge` as `{mode: "managed-ollama", model, enabled, device, placement, reason,
   url, runtime}` — a report, never a pid. When the gate is on, `device`/`placement` name the
   runner library the node was ACTUALLY launched with (`cpu`, a GPU runner such as `cuda_v12`, or
   `autodetect` when Jack pinned none), `model` is the tag it was booted with, and `reason` is the
   fit's own story (#526) — never a hardcoded CPU claim.

### 2.1 The managed judge's cost (#474)

Whether the judge is on the GPU or the CPU, its reloads and its thread fan-out are the cost the
operator sees. Jack tunes the managed Ollama through the node environment only; SAGE still owns the
engine, the model and every restart.

* `OLLAMA_KEEP_ALIVE=-1` — the judge is **never** unloaded. Ollama's server default is 5m
  (`envconfig/config.go`), and SAGE's judge request (`internal/hunch/local.go`,
  `/v1/chat/completions`) carries no `keep_alive`, so the server default decides. At 5m a judged
  write more than five minutes after the last one re-reads the ~1 GB model. #474 raised this to
  `30m`; #798 showed an idle half hour still unloads the judge, and that the reload which followed
  was paid inside a caller's ~20 s budget, expired (`Load failed … timed out waiting for
  llama-server to start: context canceled`, HTTP 499 at 20.3 s) and was **aborted with that
  caller**, so every later caller repeated it. `-1` is the runtime's own "infinite":
  `envconfig.KeepAlive()` parses it as a negative duration, documents "Negative values are treated
  as infinite", and returns `math.MaxInt64`; `api.Duration.UnmarshalJSON` maps a negative to the
  same ceiling. SAGE's managed child preserves this name (`internal/ollamad.childEnv` scrubs only
  `SAGE_*` and `OLLAMA_HOST/MODELS/NO_CLOUD`). Independently of the env, the detached load request
  (§2.2.2) sends `keep_alive: -1` too, so an engine started before this pin still releases nothing.
  It goes on `/api/chat`, not `/v1/chat/completions`, because only `/api/chat` reads it —
  `openai.ChatCompletionRequest` has no such field and `openai.FromChatRequest` never sets
  `api.ChatRequest.KeepAlive`.
* `LLAMA_ARG_THREADS=4` — Ollama v0.31.1 has **no** thread environment variable; the runner is
  llama.cpp, whose argument parser maps `LLAMA_ARG_THREADS` to `--threads`
  (`common/arg.cpp`), and `llm/llama_server.go` starts the runner with `cmd.Env = os.Environ()`.
  The cap therefore reaches the runner without patching SAGE or the model.

Neither is set when the gate is off, so an operator's own values are inherited untouched, and an
adopted engine that predates them reads as a mismatch and is restarted through SAGE's own
`start-ollama` route (§2 step 4).

Scope of the thread cap: `LLAMA_ARG_THREADS` lives on the node environment, and SAGE's managed
reranker is another llama.cpp sidecar spawned from that environment (`internal/rerankd`). A
reranker **newly spawned by this node** therefore also inherits the four-thread cap; a reranker
already running as the device's shared sidecar keeps its own launch environment. The cap was
chosen against that side effect, not only the judge: on the SAGE-pinned reranker GGUF with SAGE's
20-document `/v1/rerank` request, four threads answered p50 1.53 s / p95 1.58 s (inside the
default `SAGE_RERANK_TIMEOUT_MS=2000`), while two threads reached p95 2.85 s and would fall back
to RRF.

Every step of this setup is witnessed (#447). Successful steps log `jack-judge: …` in `--debug`
(the status read, the install/start calls, the restart); a **failure** is loud on stderr, in
`--debug`, in the pre-screen notice, and in the sentinel's `judge.runtime` — including when the
node's health read later says ON. There is no path where "nothing was logged" is the only report
of a judge setup that did not happen.

The restart is a first-run cost only. A failure to prepare the runtime is never fatal: the node
keeps running and the notice says the gate is off.

### 2.2 The GPU-first derived judge model (#505)

Ollama's auto-fit decides the judge's offload count at load time. Measured on the 2 GB MX130 with
the 8082 reranker resident, the stock `sage-memory-judge:v17b` loaded **8 of 26** layers
(403.27 MiB CUDA vs 638.90 MiB CPU-mapped). A model derived from it with an explicit
`num_gpu 99` loaded **26 of 26** layers, 1397 MiB used of 2048, `size_vram` 987548875 B, no OOM;
one judge call was 18.6 s on a fresh create+load, 10.0 s as a second process's first call, and
1.2 s warm. Ollama's own log line —
`common_fit_params: failed to fit params to free device memory: n_gpu_layers already set by user
to 99, abort` — is the runtime stating that the explicit PARAMETER beats auto-fit.

When the #505 placement's effective target for the judge is **GPU**, Jack ensures a derived tag
exists in SAGE's managed Ollama:

* tag `sage-memory-judge:v17b-gpu`, from SAGE's stock `sage-memory-judge:v17b`;
* Modelfile `FROM sage-memory-judge:v17b`, `PARAMETER num_gpu 99`, `PARAMETER num_ctx 4096`,
  `PARAMETER use_mmap true`;
* created through the managed Ollama's own `POST /api/create`. The structured
  `{"model": "<new tag>", "from": "<source>", "parameters": {...}}` shape was captured from the
  bundled client against a loopback mock in #505, and the same server requires `from` or `files`;
  Jack sends that structured body, not the deprecated whole-Modelfile string form. `use_mmap` is a
  boolean in that same `parameters` object; both the pinned 0.31.1 server and the 0.34.4 server
  accepted it and reported it back from `/api/show`.
* existence is checked with `GET /api/tags`. A tag whose **name** matches is not trusted on its
  name: Jack then `POST`s the runtime's own `/api/show` (the bundled client sends the tag in `name`;
  `parameters` comes back as the Modelfile's PARAMETER lines in one string, e.g.
  `num_gpu 99\nnum_ctx 4096\nuse_mmap true`), and recreates the tag when `num_gpu`/`num_ctx` differ,
  when `use_mmap` is absent or false, or when the body cannot be read. An up-to-date tag costs two
  reads and no model load; a stale derivative cannot survive behind a matching name. The first boot
  always carries the stock tag, so applying the derivative is the single node restart this step may
  request.

**`use_mmap true` is a host-memory requirement (#527).** The pinned runtime's `use_mmap` default is
false: with no `use_mmap` its server starts the runner with `--no-mmap`, which reads the ~795 MiB blob
(784 MiB mapped) into anonymous host memory even when every layer is offloaded, and the host copy stays
resident (the defect's runner showed RSS 2,327,100 KB for a 1000 MiB VRAM judge). With the explicit
PARAMETER the same runtime omits `--no-mmap` and maps the blob, so the host-side weights are
file-backed and reclaimable. `--no-mmap` is a server decision, not a runner default: the same
runtime's runner documents mmap as enabled by default. There is no `OLLAMA_*` override for it; the
model PARAMETER is the lever. A pre-#527 derivative reads back the matching `num_gpu`/`num_ctx` and
is recreated once, so a matching name cannot hide the old `--no-mmap` definition. Measured on the
Jetson AGX Orin with the pinned Ollama 0.31.1 runtime (CPU runner; its bundled CUDA libraries
discover no device on this JetPack 6 host, and the operator's laptop is never used): the
`--no-mmap` arm held 1,267,244-1,267,308 kB in anonymous pages; the `use_mmap true` arm dropped that
to 1,001,488-1,001,508 kB and mapped 803,352 kB of the blob as file-backed pages (RssFile
813,980-813,992 kB). The fully-offloaded discrete-GPU delta is unmeasured; the numbers and the exact
commands are in `docs/provenance/sage/527-judge-mmap.md`.

The ordering is fixed: the first boot keeps `SAGE_LOCAL_JUDGE_MODEL=sage-memory-judge:v17b`; once
the managed Ollama answers, Jack checks/creates the derivative and restarts the node once with
`SAGE_LOCAL_JUDGE_MODEL=sage-memory-judge:v17b-gpu`. The node is never booted onto a tag that does
not exist.

**A fresh install re-derives the decision after the runtime exists.** The plan-time device probe
can run before SAGE has installed its managed engine, so a fresh install's inventory is
`Unavailable`, the first decision is `Unverified` → stock, and the derived path would never engage
even on a GPU machine (issue #505 note 27465: the node loaded the stock tag and auto-fit only 8 of
26 layers). After the runtime is installed/started, Jack re-probes the now-present
`<SAGE_HOME>/ollama/lib/ollama/llama-server` (then any other install-owned engine) with the SAME
fit and re-derives the decision; a GPU result creates the derivative and requests the one restart.
This cheap re-probe/create/restart is deliberately **NOT coupled** to the 900 s
`install-ollama`/`start-ollama` stream: on the skip path (no semantic tier, no explicit opt-in)
Jack still re-probes an engine already on disk and creates the derivative when the fit says GPU and
the endpoint answers. A still-missing or non-answering engine leaves the stock tag. Every arm names
the decision on the NORMAL line without `--debug`: derived vs stock, the effective tag
(`v17b-gpu` / `v17b`), and the reason (fit, unprobeable inventory, create/verify failure, or
provisioning skipped).

### 2.2.1 Never on the CPU because we sampled too early (#603)

The judge is **not** allowed to end up on the CPU on a host whose GPU fits it. Two defects conspired
to do exactly that, and both are fixed here.

**Readiness is a wait, not a sample.** The #521 liveness probe (2 s, `JUDGE_LIVENESS_TIMEOUT`)
answers "is the device-wide port occupied", which is the right question for *ownership* and the
wrong one for *readiness*. It was also gating the derivative: an engine spawned seconds earlier is
still starting, so the single probe read "not answering" and the GPU-first tag was never attempted.
`wait_for_managed_ollama_until` replaces that sample with a bounded poll (`JUDGE_PREPARE_POLL` 250 ms
up to `JUDGE_PREPARE_WAIT` 60 s). The long budget is spent only when **this run started the engine**
(`runtime_changed`); on the skip path nothing was started, so waiting cannot make it appear and
#448's keyword-only turn keeps the 2 s probe instead of stalling.

**A CPU landing is never silent.** `classify_residency` calls a CPU observation under a `Cpu` or
`Unverified` plan `Verified`, so the stock-tag fallback that autodetected onto the CPU was reported
as healthy. The reporting test was `is_demoted_to_cpu`, which by construction needs `planned: Gpu`.
`LoadCheck::observed_cpu` is the report predicate for that shape: it fires on any **measured** CPU
residency whatever the plan claimed, and still refuses to read `Residency::Unknown` as a CPU
verdict — absence of evidence is not evidence of a demotion. `reconcile_judge` prints it as a
`judge_line` (visible without `--debug`) saying the judge is running on the CPU and that, on a device
with a fitting GPU, that is a fallback rather than a placement decision.

**The decision is re-derived whenever the plan did not already choose the GPU.** The re-probe was
gated on `target == Target::Unverified`, which is only the fresh-install arm, so a plan-time `Cpu`
decision was never revisited for the rest of the run: an engine that finished appearing, or VRAM
that freed while the install streamed, could not upgrade the judge to the GPU-first tag. The gate is
now `!= Target::Gpu`. Re-planning is cheap and idempotent — when the judge genuinely does not fit,
the same fit runs again against the current numbers and derives `Cpu` again, which is what the
normal line reports.

Every fallback line now states the consequence instead of the old reassurance "the stock tag
auto-fits the offload": it names SAGE's stock tag and says it **autodetects** the offload and **may
place the judge on the CPU**. "Auto-fits" described the best case as if it were the guaranteed one,
which is how a CPU judge read as intended behaviour.

**The sentinel records the placement the node is ACTUALLY running (#526).** After the gate report
is read, the `judge` block carries the plan's kind of record — `model` (the tag the node was booted
with), `enabled`, `url`, `runtime` — plus the runner placement itself: `device` (`cpu`, `gpu`, or
`autodetect` when Jack pinned nothing and the engine's own GPU-first detection decides),
`placement` (the runner library sentence, e.g. `OLLAMA_LLM_LIBRARY=cuda_v12 on the SAGE node;
inherited by the managed Ollama`, or that the variable is unset and the engine autodetects), and
`reason` (the fit's own story). The library is the EFFECTIVE one — on a fresh install that is the
post-install re-probe's answer, not the plan-time `Unverified` that pinned nothing — so a judge
running fully in VRAM can never be recorded as `device: "cpu"` while its process carries no
`OLLAMA_LLM_LIBRARY` at all. A judge that really is on the CPU still records `cpu`. The fields are
written only when the gate is on: with no judge there is no placement to claim.

**The placement need is COMPUTED from measured buffers, not a table.** `placement::judge_vram_mib`
sums the derived model's GPU-resident terms measured on the MX130 and rounds up:
weights `784.52 MiB` + KV at `num_ctx` (`48.00 MiB` at 4096 cells) + recurrent state `19.27 MiB` +
compute buffer `90.01 MiB` = **941.80 MiB → 942 MiB**, which reproduces the measured whole-model
`size_vram` of 987,548,875 B. Only the KV term scales with the context. The context is the Ollama
runtime's **effective default of 4096 cells**, measured from a judge `/api/generate` request that
carried only `num_predict` (`llama_kv_cache … (4096 cells, 6 layers)`), i.e. SAGE sends no
`num_ctx`. SAGE's `cmd/sage-gui/local_judge.go` is **not vendored in this repo**, so the fit cannot
read a value from SAGE's configuration; it uses the runtime's measured default, and the derived
Modelfile pins the same 4096 so the fit and the load agree. An operator's explicit
`OLLAMA_LLM_LIBRARY` GPU override deliberately bypasses the fit ("fit not required"); its OOM risk
is the operator's explicit choice.

**Every other arm keeps SAGE's stock tag and says why on the NORMAL line.** A CPU placement (the
judge does not fit) and an unprobeable device inventory (`Target::Unverified`, where the engine's
own GPU-first autodetect applies) do not derive a model: forcing `num_gpu 99` on a CPU plan or an
unknown device would ask for a GPU that is not there. The gate-ON placement line — a `judge_line`,
visible without `--debug` — carries the fallback reason (the computed need and the shortage, or the
unprobeable inventory). Any `/api/tags`, `/api/show`, or `/api/create` failure falls back to the
stock tag with a loud reason; it never fails session start. The health probe and the sentinel's
`judge.model` name the tag the node was actually booted with, so a probe never loads a second ~1 GB
model.

### 2.2.2 A load nobody waits on cannot be cancelled (#798)

Ollama ties a cold load to the request that started it: the runner is inserted into the scheduler
map before `llama.WaitUntilRunning(req.ctx)`, and when that request's context dies
`processPending` skips it and tears the half-loaded runner down. A caller whose budget is ~20 s
cannot own an 11-13 s load plus first inference, so the first caller after an unload expires
(`timed out waiting for llama-server to start: context canceled`, HTTP 499 at 20.3 s) and **aborts
the load behind it**; the next caller starts the same doomed load. That is why the judge never came
back, and it is the mechanism behind the 1,451-record backlog (§4).

So a caller that finds the judge gone does not load it itself. `start_judge_load` spawns a detached
request carrying `JUDGE_LOAD_TIMEOUT` (180 s, ~3x the measured cold load) and nobody's critical
path, and returns at once; the caller still answers inside its own budget, and the next one finds
the model loaded rather than cold. One process-wide latch (`JUDGE_LOAD_IN_FLIGHT`, taken with
`swap`) makes concurrent callers — the gate and the health check both land here — join one load
instead of starting one each, and an RAII guard releases it so an unwind cannot wedge it.

Two placement details matter:

* The hand-off is reached from BOTH ends: `probe_judge` starts one on its TIMEOUT arm (the caller's
  budget died, so the load died with it), and `probe_judge_placement` starts one BEFORE probing when
  `/api/ps` says the model is positively absent, so the probe below queues behind a load nobody's
  deadline owns.
* "Absent" is `judge_absent`, deliberately not `ps_residency(..) == Unknown` — that type folds "not
  listed" together with "listed but `size_vram` unreadable", and the second is a loaded model.
  Reading that as absent would detach a load for a judge already in memory. `None` means "cannot
  tell" and the caller just probes: a needless detach costs one request, a missed one costs the
  reload this section exists to stop.

The detached request goes to `/api/chat`, not the judge route, because it is the only call in the
tree that sets `keep_alive` and only `/api/chat` reads it (§2.1).

Pinned by `judge_server::tests::a_short_deadline_on_an_unloaded_judge_leaves_the_load_running`,
whose stand-in serves `/api/ps` empty until a chat finishes — so a caller blocked behind the load
cannot mistake an in-flight load for a loaded model.

### 2.3 The background judge warm-up (#525)

The GPU-first derived judge loads cold in ~62 s on the MX130 (issue #525). That load used to land
inside SAGE's own judge budget on the first judged write: SAGE's client gave up (HTTP 499, "read
response: no header terminator") and the turn end reported the judge UNAVAILABLE even though later
calls succeeded. The startup path now starts the load at node start, off the session's critical
path:

* As soon as the node reports `memory_gate.enabled: true` AND this install can prove the managed
  Ollama is its own (`ServiceOwnership::Ours`, #509/#521), Jack spawns ONE background thread that
  sends the same kind of `/v1/chat/completions` request SAGE will send — a tiny prompt,
  `max_tokens: 1` — carrying the tag the node was **actually booted with** (§2.2: the derived tag
  on a GPU fit, else the stock tag). Answering it makes the runtime load the model into VRAM.
* The thread is never joined: session start returns while the model is still loading, and the
  first turn does not wait for it. `JUDGE_WARM_TIMEOUT` (120 s) bounds the call — ~2x the observed
  62 s cold load and the same ceiling as the reranker's `STARTUP_TIMEOUT`.
* The decision is `judge_warm_target`, pure and unit-tested: a gate the node did not build (off /
  absent / unreadable), a foreign engine (#509, another instance's), and an absent engine this run
  did not start (#521) all skip. The warm-up never starts an engine and never touches a foreign
  one.
* The result is a NORMAL line (`judge_line`, visible without `--debug`): `judge warmed in <ms>` on
  an answer, `is still loading after <bound> ms — the first judged write may be slow` on the
  warm-up's own deadline, or `warm-up failed (<reason>)` for any other error. The operator can
  therefore tell "slow first call" from "broken judge". A warm failure never fails the session and
  never changes the gate's verdict; the existing bounded health probe (§2 step 5) still runs.

Pinned by `jack_sage::judge_server::tests::{the_warm_up_asks_for_the_effective_tag_and_reports_the_load,
a_held_warm_up_is_reported_as_still_loading, a_failed_warm_up_is_named_and_is_not_a_loaded_model}`,
`sage_node::tests::only_our_own_engine_behind_a_gate_on_report_is_warmed`, and the hermetic
`judge_single_instance` arms (`a_started_node_warms_the_judge_in_the_background`,
`a_gate_off_node_is_not_warmed`, `a_failed_warm_up_is_logged_and_does_not_fail_the_session`).

#### 2.3.1 The warm-up hands off to a resident keeper (#798)

A warm-up alone only covers the START of a session. Under the #474 `30m` keep-alive the judge was
unloaded again 30 minutes after its last call, and the first caller past that point is SAGE's own
judged write, on a 30 s deadline the measured ~62 s cold load cannot fit: the write is HELD (§4, the
1,451-record backlog). The defect therefore reproduces in the MIDDLE of a long idle session, which
the one-shot warm-up cannot cover.

Two changes close it, and they are deliberately independent — either alone would have made the other
unnecessary to reach the backlog's real shape, which is why both landed:

* **The unload no longer happens.** `OLLAMA_KEEP_ALIVE` is `-1` (§2.1), so the resident window is
  unbounded and there is no boundary for a ping to lose.
* **A load nobody waits on cannot be cancelled** (§2.2.2): the detached loader owns it, so even a
  caller that does expire leaves the load running.

The keeper survives the window going infinite because a ping is not only a keep-alive — it is the
only per-interval evidence the model is present at all, and an engine adopted from a peer may have
been started before the `-1` pin existed. On a successful warm-up (`JudgeWarm::Warmed`), the same
background thread becomes a KEEPER:

* It re-pings the identical route every `JUDGE_KEEP_RESIDENT_INTERVAL` (600 s). The pace is asserted
  to sit inside the window and at most half of it; under `-1` that half is vacuously true, so the
  test pins the 10-minute pace against the old 30m window as well rather than going vacuous with it.
* A ping answering under `JUDGE_RESIDENT_CEILING` (10 s) is `Resident` and SILENT — the keeper runs
  every ten minutes and a line each time would be noise. Answering slower is `Reloaded`: the ping
  LOST the race with an unload, and that is reported, because a keeper that keeps killing the
  resident window otherwise looks identical to a good one. `TimedOut` and `Failed` are reported for
  the same reason.
* It runs only on `Warmed`: an engine that never loaded the judge has nothing to keep, and a keeper
  firing into a broken engine would only repeat its notice. It stops on the process's own fatal
  signal, so a held session leaves no pinger behind it.

Pinned by `judge_server::tests::{a_keep_ping_is_silent_unless_the_model_had_to_reload,
a_held_or_failed_keep_ping_is_reported, the_keep_pace_is_inside_the_keep_alive}`.

#### 2.3.2 The judge's round-trip is measured, not only its answer (#798)

`Ready` cannot tell a 1.2 s answer from a 28 s one, and 28 s of a 30 s budget is one judged write
away from a silent hold. `jack vitals`' judge check therefore times the probe
(`probe_judge_timed`) and WARNs from 70 % of `JUDGE_GATE_DEADLINE` (30 s), naming both the measured
round-trip and the deadline it races. `JUDGE_PROBE_TIMEOUT` is 25 s so the 21 s threshold is
reachable at all — at the previous 20 s the probe could never return slowly enough to warn, and the
latency half of the check was dead.

Pinned by `judge_server::tests::{a_judge_near_the_gate_deadline_is_reported_with_both_figures,
a_timed_probe_keeps_the_round_trip_it_measured}`.

### One judge per device

No launch path may create a second instance. Jack starts exactly one process — the node — and
never `ollama`, `llama-server`, or `hunch.pyz` for the gate. A later Jack attaches to the running
node, calls no install/start route, and reuses the same node pid. Teardown stops the node; Jack
does **not** signal the managed Ollama, which belongs to the device and is shared with every node
on it. `crates/jack-cli/tests/judge_single_instance.rs` drives two real `jack` processes against
one home and asserts all of the above: install/start asked once, no judge binary launched, the
same node reused, and the sentinel removed by the last attacher.

A terminating signal must not queue behind a peer's start: the start lock is held for the whole of
a node boot, SAGE's managed-Ollama install, or a reranker download, so the signal teardown waits
`TEARDOWN_LOCK_WAIT` (2 s) and then leaves the node to age out, exactly as a `SIGKILL` does. A
SIGTERMed Jack exits of its signal; it never waits out a peer's install.

## 3. Domains, and the default

Jack writes three memory classes to three sub-domains of its knowledge base domain
(`JACK_SAGE_DOMAIN` when set, else the companion's owned home domain):

| Memory | Domain leaf | Judged? |
|---|---|---|
| `fact` | `.facts` | yes |
| `task` | Jack's local store | **no** — never submitted to the node |
| `observation` / `inference` | `.observations` | yes, but lifecycle records are dropped before write |

**The managed local judge is UNSCOPED.** Unlike route (b)'s service adapter, there is no
`SAGE_HUNCH_INCLUDE_DOMAINS` equivalent: once SAGE builds the managed gate it judges every domain
the node stores. The domain split above remains for storage and recall organisation; it does not
protect tasks or observations from the gate.

The unscoped judge was measured to reject 22 of 37 tasks and 9 of 9 observations, and a reject
permanently deprecates a memory. A task observation and a lifecycle summary are not what the
`lasting` question is about. Two changes make default-on safe, and both land with this flip:

* Jack's task memories live in a **local store**, so no task reaches `POST /v1/memory/submit`;
* "Turn ended"/"Session ended" lifecycle observations are **filtered before write**, mirroring
  SAGE's `isLowValueObservation`, so no lifecycle noise reaches the judge.

The gate is therefore **on by default**. `JACK_SAGE_MEMORY_GATE` remains the switch — set it
falsy (`0`/`off`/`false`/`no`) to disable the gate per device; any other value keeps it on.

**Migration.** Under app-v23 a committed memory's domain is part of its chain history and cannot
be rewritten (`canonical_domain_immutable`). Existing memories stay in the legacy domain(s) they
already carry, and recall is unscoped (`domain_tag: ""`), so they remain readable. New writes use
the split. There is no supported re-tag of an existing committed memory; an operator who wants a
legacy record under the gate must re-assert it as a new fact.

## 4. Held memories do not vanish

A memory the gate holds stays `proposed`; a recall filtered to `committed` would not see it, so
the user's fact would look deleted. When this process knows its attached node runs a gate
(`JACK_SAGE_GATE_ACTIVE`), recall asks the same embedded query once more with
`status_filter: "proposed"` and **no confidence floor** (the floor ranks recall; it must not hide
a held memory), and **appends** those rows, marked `[HELD FOR REVIEW: proposed]` and summarised
in `filter_note`. They are never presented as committed knowledge. If the second query fails, the
recall says so; it is never a silent zero.

**Every row carries a status token, and that token is what a gate decides on (#499).** Each
rendered row ends with `[[SAGE:STATUS:<status>]]`, held and committed rows alike:

```
- [m1] a committed fact (0.900, home.facts) [[SAGE:STATUS:committed]]
- [m2] a held fact (0.900, home.facts) [HELD FOR REVIEW: proposed] [[SAGE:STATUS:proposed]]
```

The English in front of it is for the reading model and may be reworded at any time; nothing may
key a decision on it. `ops/fresh-node-activation-gate.sh`'s `recall_committed` once counted a
recall hit as durable by the *absence* of the literal `[HELD FOR REVIEW`, which coupled the gate to
a user-facing sentence: a reword would have silently counted a row awaiting review as a durable
store. It now requires the **presence** of the committed token.

The test is positive rather than "no held marker", and that is deliberate. A held-only marker
fails **open**: a row carrying no marker is indistinguishable from a committed one, so dropping
the marker would turn a held row into a counted durable store. With the status carried on every
row, a row with no token is *unproven*, and unproven is never a durable store. `status_token`'s
literal form is pinned by the Rust test `the_held_marker_is_a_pinned_wire_token` so a drift on
either side is a red build, and the gate's `--self-test` proves both directions from synthetic
envelopes: a renamed sentence keeps the held verdict, and a removed token reds.

**The held lane is a ranking, so it is not the list (#498).** That second query is a similarity
read with a top-K window; a `proposed` row that does not rank for *this* query is not returned even
though it is still in the store. So the recall also asks the node's own review queue
(`GET /v1/dashboard/memory/review-queue`, an enumeration, not a query) and states plainly
`N held rows exist, see /review-queue` whenever any row is held. That count does not depend on the
window, so it appears when no held row ranked, including on a zero-result recall. A queue that
cannot be read is reported as such and is never shown as zero held rows.

`/review-queue` lists every held row the node enumerates, following its continuation cursor: each
row's id, type, domain and a human age computed from the node's RFC 3339 `held_at` (an unreadable
time is shown raw, never guessed). The command shows the judge's **raw** `p_yes` (never clamped or
hidden) and accepts/rejects rows (`/review-queue accept <id>` / `reject <id>`). It is the only
recovery for a held memory. A queue body that is not the node's shape is a loud error, never an
empty queue: every field is defaultable, so a foreign `{}` would otherwise read as "nothing held".

**The turn's own receipt reads that surface (#448 follow-up).** At a verified turn end, after the
staged writes are submitted, Jack asks the node's review queue which of **this turn's** submitted
contents it is holding, and reports them as `held` (never `committed`), quoting the judge's own
`reason` verbatim — it already reads `held for review: … (p=0.66)`, so no prefix or probability is
added. The queue is device-wide, so a row is attributed to the turn only by exact
content; the submit response's post-commit shape is unspecified (`sage-client.md` §3.2), so nothing
is read from it. A write the queue does not list is not claimed held: the queue is what the node
actually says. The read is a `GET /v1/dashboard/memory/review-queue` on the same node (the operator
route above); its failure is logged and the count falls back to `committed`, which is a declared
gap, not a silent claim. Attribution is by exact content because the queue carries no per-turn key,
so an older held row whose text is identical would also match — and a verdict the node has not
stored yet when the turn ends is indistinguishable from committed.

**An unjudged hold is not pending consensus (#503).** When the node's local judge cannot answer —
its model is still loading after an in-place upgrade, or the runtime is unavailable — SAGE records
an abstaining hold whose reason is `held for review: judge unavailable` instead of a verdict, and
it does **not** re-ask the judge: the stored abstain is cached under the judge version, so only an
operator decision (`/review accept|reject`) or a judge-version change resolves the row. The
turn-end receipt therefore splits the held case: a row carrying that unavailable reason is
reported as **NOT JUDGED** (`unjudged=N`, held apart from `held`), with the judge's own failure
quoted, while a row the judge actually scored keeps `pending consensus at read-back`. The
classification comes from the review queue's per-row `reason`; the startup probe's synthetic
`judge unavailable: …` is used only when the queue cannot be read, so a hold the judge settled
later in the same session is never mislabelled as unjudged.

### 4.1 A hold is SESSION state, not a per-turn line (#798)

The receipt above is one transcript row and it scrolls. Measured over weeks, that shape hid a
1,451-record backlog behind a line reading exactly like a single cold-judge blip. Held state is
therefore carried on three surfaces instead:

* **The status row.** A `mem: HELD xN` marker, in the warning hue, on BOTH the idle and the live
  row and leading the idle one — a held session sitting quietly finished is precisely what the
  bug looked like. It is repainted from session state on every turn outcome and taken down by the
  first committing write, so recovery needs no separate event.
* **One escalation notice per episode.** Three consecutive held writes, or one turn that holds more
  than it commits, escalates once — naming the cause (timeout / unreachable / unusable, from the
  node's own words) and the fix. A scored hold (`p=…`) names no cause and sends the operator to
  `/review-queue` instead: the judge answered, so no fault is claimable. Per-turn repetition is what
  made the old line invisible, so a second episode is silent until the first recovers.
* **A banner fact at session start.** The judge's startup verdict, derived from the reconciliation
  the node start already performed (no second probe), on both splash renditions and above the
  `/help` hint. Absent when the judge is healthy. A gate that is OFF is **not** reported as HELD:
  with the gate off nothing is held, the writes are stored unjudged, and saying "held" sends the
  operator looking for a queue that will never fill.

  It is set through `TuiUi::set_memory_health`, a plain setter rather than a `UiEvent`. The verdict
  is produced *inside* the deferred startup pass (`reconcile_judge` is reached from the
  `judge_notice` line), and that pass runs on its own thread whenever
  `JACK_SESSION_SETUP_OVERLAP` is on — so an event emitted from the caller loses the race and reads
  empty slots. `DeferredNotices::deliver_then` runs the read after the join instead, and on the
  inline path too, so both switch positions set the fact exactly once the pass has run.

The escalation state is on the **Agent**, not the run: a session whose turns are one prompt each
would otherwise never reach a streak, which is exactly the shape the backlog was built in.

### 4.2 `rejudge` settles the unjudged backlog (#798)

Rows held while the judge could not answer (§4's unjudged case) have no path back: SAGE does not
re-ask, and accepting them one at a time through `/review-queue accept <id>` is the whole backlog.
`rejudge [--dry-run] [--limit N]` sweeps them through that same operator decide path with `accept`
— the decision a judge would have had to reach for the record to commit, which the node still
re-checks with its built-in checks before applying.

It is deliberately the decide path and **never a resubmit**: a resubmit re-enters the store's write
path and mints a second record for a memory that already exists, so the backlog would grow as it was
drained. Scored holds are left alone — a judge did answer those, so "settle the unjudged" says
nothing about them.

`--limit` (default 25) bounds what is **acted on**, not what is read: pages are fetched at the
node's own size, so a long run of scored rows cannot hide the unjudged ones behind the first page.
The sweep is bounded because each row is a `POST` on the operator route's 3 s deadline and an
unbounded pass over 1,451 rows would look like a hang while it worked. A row whose own decision
fails is reported in the summary rather than aborting the sweep, and the reply says the node
applies decisions on its next voter tick, so a re-list that has not shrunk yet is not a no-op.

Pinned by `sage::tests::{rejudge_parses_its_flags_and_refuses_a_bad_limit,
review_arguments_parse_into_the_three_shapes}`; the state machine and both render surfaces by
`memory::tests::*` and `status::tests::the_hold_marker_rides_both_rows_and_never_leads_with_a_separator`,
and the banner by `vitals`' three `memory_health_line` arms plus `irc`/`tui`'s banner tests.

#### 4.2.1 `--accept-on-second` settles on the main route (#798)

The operator's ruling on the held backlog is **accept what the main route says to keep; reject
nothing on the local judge's word alone.** `rejudge --accept-on-second` is that rule as a mode.

`--second-opinion` (§4.3) is a **veto**: it is consulted only on a row the local judge would
reject, and only its disagreement saves the row, which leaves it held. That cannot drain anything —
the local judge is the thing whose bias filled the backlog. `--accept-on-second` inverts the
relation: **every** row goes to the main route, and a `lasting` answer **accepts** it whatever the
local judge said. It is its own mode rather than a third arm of the veto, because it never rejects
and so has no use for the veto's agreement state.

The arms, in full:

| Local judge | Main route | Outcome |
|---|---|---|
| any answer | `lasting` | **ACCEPT** |
| at or above the accept bar (`p >= 0.9`) | not lasting | **ACCEPT** — the gate itself would have committed it; the note records the dissent |
| not lasting / in the hold band | not lasting | held |
| below the reject bar | not lasting | held |
| any answer | no answer (unreachable, unreadable, empty) | held |
| does not answer | `lasting` | **ACCEPT** |
| — (no compiled-in route) | — | held, and said so |

Two properties follow from "nothing is rejected": a row held by this mode has cost nothing and can
be swept again, so the mode is safe to re-run and is the only one whose dry run is a fair sample of
its live run. The local judge is still asked, so its verdict is on the record and an accept it
already supported can say both engines agreed — but it can no longer veto.

The durable note names the engine that **actually** settled the row, so it never claims a
concurrence that did not happen. `--dry-run` lists each would-accept with the opening of its text
(` · <first 120 chars>`), because an id and a score say nothing about whether the memory is worth
keeping, and the operator sees a sample before the mode is ever run live. The closing summary adds
that no row was rejected, so `0 rejected` is not read as "nothing happened".

No route, no accept: on a build without `live-transport` there is no callback at all, so every row
is held rather than settling on the judge — settling there is what plain `rejudge` is for.

Pinned by `sage::tests::{a_lasting_second_opinion_accepts_a_row_the_judge_rejected,
a_double_lasting_accepts_and_says_both_agreed,
a_judge_accept_survives_a_dissenting_route_and_the_note_names_the_dissent,
a_row_both_call_not_lasting_stays_held_and_is_not_rejected,
an_unreachable_second_opinion_holds_the_row_even_on_a_judge_accept,
without_a_route_the_mode_holds_every_row, a_dry_run_lists_each_would_accept_with_its_text}` — one
per arm, each driving a stub judge server and a stub route so the real logprob read and the real
write path both run.

## 5. Junk must never be accepted

The gate holds in `[0.5, 0.9)`, rejects below `0.5` (irreversibly) and accepts at `>= 0.9`.
`bench/judge-qualify/abstain.py` asks the real `lasting` question about gibberish and fails if any
sample is **accepted** (`p >= 0.9`) — the direction that stores junk as durable memory.

**Measured divergence (2026-11-02, the x86 route-(b) stack).** The raw judge does **not** abstain
on junk: the five samples scored `0.2120, 0.0318, 0.1074, 0.0686, 0.5168` — four confidently
rejected, one held. Rejecting junk is the gate's job and is not data loss; the note's premise
("junk comes back abstain") is false for that stack. This measurement is retained as model
evidence; it describes `sage-memory-judge:v16`, which route (a) serves through Ollama. The
SAGE maintainer's Ollama comparison over 859 items (note 23223) reported mean |dp| 0.005, max
0.107, 9 verdicts changed near the thresholds, identical false passes on every labelled set, and a
flip rate of 0.

**A timeout is an unavailable judge, never a verdict.** If the node's managed judge does not answer
within its budget, the memory stays `proposed` and is listed with the node's reason ("judge
unavailable") — it is not rejected, not lost, and not auto-accepted; §4's recall path shows it and
`/review-queue accept|reject` decides it. Jack does not re-ask the judge on its own: the node owns the
judge call and its Hunch retry budget (CI mirrors `timeout_s = 120`, `retries = 1`). The hold has
no TTL, so it waits for the operator. The qualification bench treats the same event the same way:
a timed-out item is retried once, then named `UNMEASURED` and excluded from the metrics; it is
never reported as a NOT-QUALIFIED verdict, and a run with too many unmeasured items reports
`INCOMPLETE` rather than `QUALIFIED` (bench README, "Declared divergence — the timeout patch").

## 6. No shim

There is no lasting-floor shim. A low score holds or rejects exactly as SAGE decides. The shim,
`ops/hunch-zipapp-main.py`'s `shim`/`shim-selftest` subcommands, and the `JACK_JUDGE_FLOOR_SHIM`
env are deleted from the branch and from CI. A held memory is recoverable through `/review-queue`; a
rejected one is not, which is what the review surface and the loud unjudged-facts line exist to
make visible.

## 7. Not measured

- Route (a) end-to-end on Jack's bundle: the wiring, the managed-Ollama install/start, and the
  node restart are exercised in CI against a stand-in node; no real Ollama or model runs there.
- Durability on Jack's own write mix after the storage split lands, and RAM/latency on the target
  small machine.
- The default-on flip is made by this change, but no real Ollama, bundle or write mix has been
  exercised with it; the first real-install run is the measurement.

## 8. Reusing the managed runtime (#524)

The runtime that `install-ollama` downloads is the 1.4 GB extracted engine, not the model. A fresh
install on a machine that already holds the SAME pinned engine must reuse it exactly the way §2
step 0 reuses the model, and only download when no local tree is the pinned version.

* **Where.** This install's tree is `<SAGE_HOME>/ollama` (`bin/ollama` + `lib/ollama/llama-server`).
  A tree that already has both is authoritative — it is what SAGE's `ollama_engine_installed`
  reports — so it is a no-op. Nothing is ever written outside this install's SAGE home; the source
  trees (`$HOME`'s and the OS account home's `<config home>/sage/ollama`) are read only, and
  `OLLAMA_HOME`/`OLLAMA_MODELS` are never repointed (#509).
* **Which version.** The pin of record is SAGE's own `engineRelease`, read from the release URL
  embedded in the SAGE binary Jack is about to run
  (`…/ollama/releases/download/v<version>/`), never a second constant. A source is eligible only
  when its `bin/ollama` carries that exact standalone version token; the binary is read, never
  executed. A complete source of another version is refused loudly, so a stale runtime cannot
  survive a SAGE pin bump (the SAGE tag is not the engine version: different SAGE builds pin the
  same engine).
* **How.** Regular files are hardlinked when the two trees share a filesystem and copied otherwise;
  a copy is re-hashed against its source after writing. Symlinks (the runtime's `lib*.so.N` links
  are relative) are recreated, never followed. The source tree gains no byte.
* **Report.** The seed names the source, the version and the byte count on the NORMAL stream; the
  download fallback says so on the same stream rather than leaving "nothing was logged" as the
  report. A seed failure is a loud line — SAGE's own `install-ollama` remains the fallback, exactly
  as #522's model seed leaves the model download.
