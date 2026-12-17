//! The **memory gate** (#436 S3), route (a): SAGE's OWN local judge, driven through SAGE's
//! **managed Ollama**.
//!
//! # Who owns the judge
//!
//! Nobody on Jack's side. SAGE builds the gate itself from
//! `SAGE_LOCAL_JUDGE_MODEL=sage-memory-judge:v17b` at node boot (`cmd/sage-gui/local_judge.go`);
//! the model lives in the one managed Ollama per device, on `127.0.0.1:11434`, which SAGE starts,
//! probes and restarts. Jack neither serves the model, nor spawns an engine, nor keeps a model
//! file. It supplies the one environment value that turns the gate on and, at first run, asks the
//! node to install and start Ollama through the node's own routes.
//!
//! # What Jack adds
//!
//! * the switch ([`GATE_ENV`], default **on**; set it falsy to disable per device);
//! * the first-run provisioning calls (`/v1/dashboard/embeddings/{install-ollama,start-ollama}`),
//!   issued against the node Jack started, so the managed runtime exists before the gate needs it;
//! * the **verification**, read from the node's OWN report (`/v1/dashboard/health` →
//!   `memory_gate.enabled`, see [`gate_report`]) rather than from a model probe or an assumption;
//! * the first-start **model seed** (#522): when a local Ollama store already holds the pinned
//!   judge manifest and its blobs, [`seed_judge_model_store`] places them in THIS install's store
//!   (hardlink on one filesystem, verified copy otherwise) before the node's first boot, so
//!   `EnsureJudgeModel` does not start a redundant 833 MB download that a turn's end can cancel;
//! * the first-start **runtime seed** (#524): when a local SAGE home already holds the managed
//!   Ollama runtime of the SAME pinned engine (SAGE's `engineRelease`, read from its own binary),
//!   [`seed_managed_ollama_runtime`] places `<SAGE_HOME>/ollama` in THIS install's SAGE home the
//!   same way, so `install-ollama` never re-downloads the 1.4 GB archive.
//!
//! The gate's decision behaviour is SAGE's own: accept, hold for review, or reject. There is no
//! intervening shim: a held memory is surfaced by the review/recall path; a rejected one is
//! rejected. The gate is **on by default** now that Jack's tasks live in a local store (so no
//! task reaches the judge) and lifecycle observations are filtered before write; an operator can
//! still disable it per device with `JACK_SAGE_MEMORY_GATE=off`.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;

use crate::placement::{classify_residency, LoadCheck, Residency, Target};

/// The OpenAI-compatible chat route on SAGE's managed Ollama (the route `hunch.LocalClient` asks).
pub const JUDGE_CHAT_PATH: &str = "/v1/chat/completions";

/// The managed Ollama address SAGE serves when its status route does not name one. The pinned node
/// pins this loopback port (`internal/ollamad`), and Jack never starts a second engine.
pub const DEFAULT_OLLAMA_URL: &str = "http://127.0.0.1:11434";

/// The switch that controls the memory gate. Default **on**: tasks never reach the judge (they
/// live in Jack's local store) and lifecycle observations are filtered before write, so the only
/// things the unscoped managed judge sees are the records it was meant to judge. Set it falsy
/// (`0`/`off`/`false`/`no`) to disable the gate per device.
pub const GATE_ENV: &str = "JACK_SAGE_MEMORY_GATE";

/// Set in THIS process once the node it attached to reports its gate is ON.
///
/// A later attacher cannot change the gate a running node built at boot, and the gate's state
/// lives in the node. This marker is what lets recall ask for held (proposed) memories only when
/// a gate is actually running: when the node reports no gate (or an operator disabled it per
/// device) recall pays no extra round-trip.
pub const GATE_ACTIVE_ENV: &str = "JACK_SAGE_GATE_ACTIVE";

/// The model name that selects SAGE's pinned local judge. SAGE reads this env name at boot
/// (`cmd/sage-gui/local_judge.go`); Jack only supplies it.
pub const JUDGE_MODEL: &str = "sage-memory-judge:v17b";

/// The directory, under the SAGE home, SAGE's managed Ollama serves models from
/// (`OLLAMA_MODELS`).
///
/// The shipped install leaves exactly this layout on disk:
/// `manifests/<registry>/<namespace>/<name>/<tag>` for tags and `blobs/sha256-<digest>` for the
/// content-addressed blobs a manifest references. It is this install's OWN store (#509): seeding
/// writes here and nowhere else, and never repoints `OLLAMA_MODELS` at another instance's store.
pub const MANAGED_MODEL_DIR: &str = "ollama-models";

/// The manifest tree inside a model store.
const MANIFESTS_DIR: &str = "manifests";

/// The content-addressed blob tree inside a model store.
const BLOBS_DIR: &str = "blobs";

/// Ollama's default registry for a bare `name:tag` (`sage-memory-judge:v17b`).
const DEFAULT_REGISTRY: &str = "registry.ollama.ai";

/// Ollama's default namespace for a bare `name:tag`.
const DEFAULT_NAMESPACE: &str = "library";

/// How deep the source-manifest scan walks. A store lays a manifest out as
/// `manifests/<registry>/<namespace>/<name>/<tag>`; only the pinned `<name>/<tag>` tail is fixed,
/// because the registry/namespace prefix is the runtime's.
const MANIFEST_SCAN_DEPTH: usize = 8;

/// The directory, under the SAGE home, where SAGE extracts its pinned managed-Ollama runtime
/// (#524): `<SAGE_HOME>/ollama`, holding `bin/ollama` and `lib/ollama/*`. It is this install's OWN
/// runtime (#509); seeding writes here and nowhere else, and never repoints `OLLAMA_HOME`/
/// `OLLAMA_MODELS` at another instance's tree.
pub const MANAGED_ENGINE_DIR: &str = "ollama";

/// The engine's client/server binary inside a runtime tree. It is what SAGE's status probe reads
/// as `ollama_engine_installed`, and it is the version-bearing file the seeder verifies.
#[cfg(windows)]
const ENGINE_BIN_REL: &str = "bin/ollama.exe";
#[cfg(not(windows))]
const ENGINE_BIN_REL: &str = "bin/ollama";

/// The runner SAGE's managed engine spawns inside a runtime tree. `device_probe_bins` also probes
/// this path, so a tree missing it is not a runtime either half of Jack can use.
#[cfg(windows)]
const ENGINE_RUNNER_REL: &str = "lib/ollama/llama-server.exe";
#[cfg(not(windows))]
const ENGINE_RUNNER_REL: &str = "lib/ollama/llama-server";

/// The prefix of the release URL SAGE's own binary embeds for its pinned engine. `internal/
/// ollamad/install.go`'s `engineRelease` (v0.31.1 at the time of writing) is compiled into
/// `sage-gui` as `https://github.com/ollama/ollama/releases/download/v<version>/`, so the pin of
/// record is readable from the binary Jack is about to run — never a second, drifting constant.
const ENGINE_RELEASE_URL_PREFIX: &[u8] = b"https://github.com/ollama/ollama/releases/download/v";

/// How deep the runtime-tree walk may recurse. `bin/` + `lib/ollama/` is three levels; this is a
/// runaway bound against a cyclic/hostile source, not an expected depth.
const ENGINE_TREE_SCAN_DEPTH: usize = 8;

/// Jack's GPU-first derivative of [`JUDGE_MODEL`] (#505).
///
/// Ollama's auto-fit decides the offload count at load time; with the reranker resident on the
/// measured 2 GB MX130 it loaded the stock judge as **8 of 26** layers (403.27 MiB CUDA vs
/// 638.90 MiB CPU-mapped). A model derived from the same tag with an explicit `num_gpu 99` loads
/// **26 of 26** layers (1397 MiB used of 2048, `size_vram` 987548875 B) and does not OOM. The
/// Ollama log line — `common_fit_params: failed to fit params to free device memory: n_gpu_layers
/// already set by user to 99, abort` — is the runtime's own statement that the explicit PARAMETER
/// beats auto-fit. This is an Ollama model tag in SAGE's managed runtime, not a Jack-side engine
/// or a bundled weight file.
pub const JUDGE_GPU_MODEL: &str = "sage-memory-judge:v17b-gpu";

/// Ollama's `num_gpu` PARAMETER for "put every layer on the GPU" (#505).
pub const JUDGE_GPU_LAYERS: u32 = 99;

/// The context window the derived judge is created with (#505).
pub const JUDGE_GPU_NUM_CTX: u32 = 4096;

/// Ollama's local-model listing route (`GET`); used to check the derived tag without loading it.
pub const OLLAMA_TAGS_PATH: &str = "/api/tags";

/// Ollama's **running-model** route (`GET`): what is loaded right now, and where it lives.
///
/// This is the judge's own statement of its residency, and the only evidence #581 can act on for
/// this engine. Jack does not spawn it — SAGE's node spawns or adopts `ollama serve` — so there is
/// no child stderr to read the way [`crate::rerank_server`] reads its own engine's. `/api/ps` is
/// the equivalent witness, and the tree already treats it as authoritative: [`OLLAMA_CPU_LIBRARY`]
/// records the measured CPU-only signature as "`/api/ps size_vram: 0`".
pub const OLLAMA_PS_PATH: &str = "/api/ps";

/// How long the `/api/ps` read may take. It is a loopback listing of models that are ALREADY
/// loaded — it triggers no load — so it must never extend a session's start by more than a
/// round-trip. The chat probe may legitimately pay a cold model load; this must not.
pub const JUDGE_PS_TIMEOUT: Duration = Duration::from_secs(2);

/// How long a judge LOAD nobody's session is waiting on may take (#798).
///
/// This is the separate deadline the issue asks for, and it exists because of how the engine binds
/// a load to a request. Ollama inserts the runner into its scheduler map before
/// `llama.WaitUntilRunning(req.ctx)`, so the load belongs to the request that started it: when that
/// request's context dies, `processPending` skips it and the half-loaded runner is torn down. A
/// caller whose own budget is ~20 s therefore cannot own a 11-13 s load — it times out at 20.3 s
/// with `timed out waiting for llama-server to start: context canceled`, aborts the load behind
/// it, and the next caller starts the same doomed load.
///
/// So a caller that finds the judge unloaded does not load it itself: it hands the load to
/// [`start_judge_load`], whose request carries this deadline and runs off every caller's critical
/// path. The caller still answers inside its own budget (as "loading"), and the next one finds the
/// model in `/api/ps` rather than cold. This is ~3x the measured 62 s cold load ([`JUDGE_WARM_TIMEOUT`]).
pub const JUDGE_LOAD_TIMEOUT: Duration = Duration::from_secs(180);

/// Set while [`start_judge_load`] has a request in flight, so concurrent callers (the gate and the
/// health check both land here) join one load instead of starting one each.
static JUDGE_LOAD_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

/// The engine's own chat route. `/v1/chat/completions` is what SAGE asks, but that route drops
/// `keep_alive` ([`OLLAMA_KEEP_ALIVE`]), so the request that must CARRY it uses this one.
pub const OLLAMA_CHAT_PATH: &str = "/api/chat";

/// One judge call, for the detached loader. The answer is discarded — the load is the point.
///
/// Deliberately `/api/chat` and not the judge route: this is the only call in the tree that sets
/// `keep_alive`, and only `/api/chat` reads it. `-1` here re-pins the model to the caller's own
/// request as well as the engine env, so even an engine started before the env pin was raised
/// releases the judge no further.
fn judge_chat(base: &str, model: &str, prompt: &str, timeout: Duration) -> Result<(), String> {
    let url = format!("{base}{OLLAMA_CHAT_PATH}");
    let body = serde_json::to_vec(&serde_json::json!({
        "model": model,
        "messages": [{ "role": "user", "content": prompt }],
        "stream": false,
        "keep_alive": -1,
        "options": { "num_predict": 1, "temperature": 0 },
    }))
    .map_err(|e| format!("serialize the judge load request: {e}"))?;
    let headers = [("Content-Type".to_string(), "application/json".to_string())];
    let response = crate::http::request_timeout(&url, "POST", &headers, &body, timeout)?;
    if (200..300).contains(&response.status) {
        Ok(())
    } else {
        Err(format!(
            "HTTP {}: {}",
            response.status,
            snippet(&response.body_text())
        ))
    }
}

/// Start ONE detached judge load and return immediately (#798).
///
/// The latch is taken with `swap` so exactly one thread spawns, and it is released on every exit of
/// that thread, including a panic on the way out. The request is a normal judge call with
/// [`JUDGE_LOAD_TIMEOUT`]; its answer is discarded, because the following caller re-probes.
pub fn start_judge_load(base_url: &str, model: &str) {
    let base = base_url.trim().trim_end_matches('/').to_string();
    if base.is_empty() {
        return;
    }
    if JUDGE_LOAD_IN_FLIGHT.swap(true, Ordering::AcqRel) {
        return;
    }
    let model = model.to_string();
    std::thread::spawn(move || {
        // Released even if the call below unwinds, or the latch wedges for the life of the process.
        let _release = LoadInFlight;
        let _ = judge_chat(&base, &model, JUDGE_WARM_PROMPT, JUDGE_LOAD_TIMEOUT);
    });
}

/// Is a detached judge load running right now? (#798)
///
/// Exported for the callers that report state rather than act: a session-start check can say
/// "loading" instead of "unavailable" while [`start_judge_load`] is in flight, and the interval
/// after an unload is the one window where a held write is expected rather than a fault.
#[must_use]
pub fn judge_load_in_flight() -> bool {
    JUDGE_LOAD_IN_FLIGHT.load(Ordering::Acquire)
}

/// Clears [`JUDGE_LOAD_IN_FLIGHT`] on drop, including unwinding.
struct LoadInFlight;

impl Drop for LoadInFlight {
    fn drop(&mut self) {
        JUDGE_LOAD_IN_FLIGHT.store(false, Ordering::Release);
    }
}

/// Ollama's model-creation route (`POST`).
pub const OLLAMA_CREATE_PATH: &str = "/api/create";

/// Ollama's model-details route. It is a **`POST`** in this runtime: the bundled 0.34.4 client
/// sends the tag in `name` (captured from the client against a loopback mock), so the review's
/// `GET /api/show` spelling does not match the verified wire.
pub const OLLAMA_SHOW_PATH: &str = "/api/show";

/// The env name SAGE reads to build the local judge. Setting it is what turns the gate on; SAGE's
/// managed Ollama is the backend, so no URL is configured.
pub const LOCAL_JUDGE_MODEL_ENV: &str = "SAGE_LOCAL_JUDGE_MODEL";

/// The env var that pins Ollama's runner library (#452).
///
/// Ollama 0.34.4 documents `OLLAMA_LLM_LIBRARY` in `ollama serve --help` as "Set LLM library to
/// bypass autodetection". The bundled runtime ships CPU runners plus `cuda_v12`/`cuda_v13`; `cpu`
/// selects the CPU runner unconditionally. SAGE's managed Ollama inherits this from the node
/// environment (`internal/ollamad.childEnv` preserves every `OLLAMA_*` except HOST/MODELS/NO_CLOUD),
/// so Jack shapes it on `sage-gui` and never patches SAGE.
pub const OLLAMA_LLM_LIBRARY_ENV: &str = "OLLAMA_LLM_LIBRARY";

/// The library value that keeps the judge on the CPU — the **fallback** arm of #505.
///
/// #505 places every local model on the GPU first and uses the CPU only for a model that does not
/// fit in VRAM. This value is therefore chosen by the fit calculation, not pinned unconditionally
/// as it was under #452. Measured with the bundled Ollama 0.34.4 while the judge was CPU-only:
/// `runner.vram="0 B"`, `/api/ps size_vram: 0`, and ~2 s per real verdict.
pub const OLLAMA_CPU_LIBRARY: &str = "cpu";

/// The engine knob that decides how long a model stays resident after its last call (#474).
///
/// Ollama's own default is 5m (`envconfig/config.go`), and SAGE's judge request
/// (`internal/hunch/local.go`) carries no `keep_alive`, so every judged write more than five
/// minutes apart re-reads the ~1 GB model and burns CPU before it answers.
pub const OLLAMA_KEEP_ALIVE_ENV: &str = "OLLAMA_KEEP_ALIVE";

/// The keep-alive Jack gives the managed judge: **never unload** (#798, was `30m` under #474).
///
/// 30m bounded the gap a working session leaves between judged writes, and the gate held 1,451
/// writes behind it. Every idle half hour released the judge, and the reload that followed was
/// paid inside a caller's ~20 s budget: 11-13 s of CPU load plus first inference is longer than
/// that, so the caller gave up at 20.3 s (HTTP 499, `timed out waiting for llama-server to start:
/// context canceled`) and — because the load lived on that request's context — the load was torn
/// down with it. The next caller started the same doomed load, so the judge never came back.
///
/// `-1` is the runtime's own word for "infinite": `envconfig.KeepAlive()` parses it as -1 s, and
/// documents "Negative values are treated as infinite" before returning `math.MaxInt64`, while
/// `api.Duration.UnmarshalJSON` maps a negative to the same ceiling. It is an ENV and not a body
/// `keep_alive` field because the OpenAI-compatible route Jack and SAGE both ask
/// (`/v1/chat/completions`) has no such field — `openai.ChatCompletionRequest` carries none and
/// `openai.FromChatRequest` never sets `api.ChatRequest.KeepAlive`, so a body field is silently
/// dropped there. SAGE's own judge calls set no keep-alive at all, so the engine's env is the only
/// lever that covers them.
///
/// The cost of pinning is the model's footprint held for the life of the engine; #603 already
/// bounds it (one parallel slot, a fixed 4096 context), and the judge is the one local model the
/// gate cannot work without.
pub const OLLAMA_KEEP_ALIVE: &str = "-1";

/// The llama.cpp env form of `-t`, read by the managed Ollama's `llama-server` child (#474).
///
/// Ollama itself has no thread env (v0.31.1's full `envconfig` key set has none), but its runner is
/// llama.cpp, whose arg parser maps `LLAMA_ARG_THREADS` to `--threads` (`common/arg.cpp`), and
/// `llm/llama_server.go` launches the child with `cmd.Env = os.Environ()`. So this value, set on
/// the node, reaches the runner and caps the cores one judge call may take.
pub const LLAMA_ARG_THREADS_ENV: &str = "LLAMA_ARG_THREADS";

/// The judge's CPU thread cap (#474): four threads. Two threads cut a little more CPU (1.328 vs
/// 1.378 s/call) but push SAGE's managed reranker past its 2000 ms budget (p95 2.854 s vs
/// 1.576 s), so four is the smallest cap that does not break the reranker.
pub const JUDGE_THREADS: &str = "4";

/// Ollama's cap on **parallel requests** per loaded model (#603).
///
/// Ollama reserves a KV cache per parallel slot, so the engine's resident size is
/// `parallel x context` before a single token is judged. The default is chosen for a serving box
/// with many concurrent clients, not for a judge that one turn asks at a time. Documented in
/// `ollama serve --help` as "Maximum number of parallel requests"; the literal is present in the
/// pinned 0.34.4 binary.
pub const OLLAMA_NUM_PARALLEL_ENV: &str = "OLLAMA_NUM_PARALLEL";

/// The judge's parallel-slot cap (#603): one. SAGE asks the judge one verdict at a time, so a
/// second slot is reserved memory with no reader.
pub const JUDGE_NUM_PARALLEL: &str = "1";

/// Ollama's environment form of the context window a model loads with **when its tag specifies
/// none** (#603).
///
/// Deliberately NOT `OLLAMA_NUM_CTX`: that literal is absent from the pinned 0.34.4 binary while
/// this one carries a hit, and `ollama serve --help` documents it as "Context length to use unless
/// otherwise specified (default: 4k/32k/256k based on VRAM)". That default is the defect — a judge
/// on a big-VRAM box silently loads at 32k or 256k because the VRAM was there, not because the
/// judge needed it.
pub const OLLAMA_CONTEXT_LENGTH_ENV: &str = "OLLAMA_CONTEXT_LENGTH";

/// The context the managed judge loads with when its tag carries no `num_ctx` (#603).
///
/// The value is [`JUDGE_GPU_NUM_CTX`] on purpose: the derived GPU tag already pins that window
/// (#505), so this does not narrow the judge — it holds the STOCK tag to the window the derived
/// one was measured at, instead of letting the runtime pick a window from the VRAM it finds.
pub const JUDGE_CONTEXT_LENGTH: &str = "4096";

/// The pid record SAGE keeps for the managed Ollama it spawned, under the node's home (#452).
///
/// The pinned node's `internal/ollamad.Manager` writes `<SAGE_HOME>/ollamad.pid` (mode 0600) each
/// time `Start` spawns an engine, so the file names the process SAGE itself would stop. It is
/// SAGE's own declaration, not a Jack-side shim: Jack reads it to verify what it is about to
/// adopt and never patches the node.
pub const OLLAMA_PID_FILE: &str = "ollamad.pid";

/// What the environment of an ADOPTED managed Ollama says about its backend (#452).
///
/// The node's prep decision reports `Nothing` when an engine answers, but SAGE's
/// `Manager.Start` **adopts** any healthy loopback API (`if m.Probe(ctx) { return m.URL(), nil }`).
/// An engine orphaned by an earlier node therefore survives a new boot with the environment it was
/// launched under — and an unpinned GPU engine takes the card the embedder needs, so the judge's
/// first load fails (`cudaMalloc failed: out of memory`) and every write is held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdoptedBackend {
    /// The engine's runner library matches Jack's PLANNED placement (GPU or CPU, #505) and the
    /// #474 cost knobs are in place.
    MatchesPlan,
    /// An Ollama engine whose runner library or cost knobs differ from Jack's plan.
    Mismatch,
    /// No identifiable managed engine: a missing/recycled pid record or an unreadable environment.
    /// Nothing is restarted on a guess.
    Unknown,
}

/// Decide an adopted engine's backend from its own environment blob and the PLANNED library.
///
/// `/proc/<pid>/environ` is NUL-separated; BSD `ps -E` prints the same variables separated by
/// whitespace, so both separators are accepted. The names read here never carry spaces, so
/// splitting on whitespace cannot cut a value this policy reads.
///
/// #505: `planned_library` is the placement's answer, not a fixed `cpu`. A judge placed on the GPU
/// by the fit calculation matches an engine launched with that GPU runner, so a healthy GPU Ollama
/// is **adopted** instead of being restarted towards the CPU (the #452 behaviour that fought the
/// ruling). `None` means the device inventory was unprobeable: there is no planned library to
/// enforce, so the engine's own choice is left alone rather than restarted on a guess.
///
/// #474: the cost knobs are part of the plan either way. An engine orphaned before that change has
/// neither `OLLAMA_KEEP_ALIVE=30m` nor the thread cap, so it would keep reloading every 5m and
/// bursting every core; a missing/different value is therefore a Mismatch, and SAGE's own
/// `start-ollama` route restarts it with the node's current environment.
#[must_use]
pub fn adopted_backend_from_environ(
    environ: &[u8],
    planned_library: Option<&str>,
) -> AdoptedBackend {
    let mut managed = false;
    let mut library = None;
    let mut keep_alive = None;
    let mut threads = None;
    for entry in environ.split(|b| *b == 0 || b.is_ascii_whitespace()) {
        let Ok(entry) = std::str::from_utf8(entry) else {
            continue;
        };
        if entry.starts_with("OLLAMA_HOST=") {
            managed = true;
        } else if let Some(value) = entry.strip_prefix("OLLAMA_LLM_LIBRARY=") {
            library = Some(value);
        } else if let Some(value) = entry.strip_prefix("OLLAMA_KEEP_ALIVE=") {
            keep_alive = Some(value);
        } else if let Some(value) = entry.strip_prefix("LLAMA_ARG_THREADS=") {
            threads = Some(value);
        }
    }
    if !managed {
        return AdoptedBackend::Unknown;
    }
    let library_matches = match planned_library {
        Some(planned) => library == Some(planned),
        // No plan (unprobeable inventory): no basis to force a different backend.
        None => true,
    };
    let matches =
        library_matches && keep_alive == Some(OLLAMA_KEEP_ALIVE) && threads == Some(JUDGE_THREADS);
    if matches {
        AdoptedBackend::MatchesPlan
    } else {
        AdoptedBackend::Mismatch
    }
}

/// SAGE's reported state of its managed Ollama (`GET` on the status route).
pub const EMBEDDINGS_STATUS_PATH: &str = "/v1/dashboard/embeddings/status";

/// The route that streams the pinned managed-Ollama runtime download (`done: 0` terminates).
pub const OLLAMA_INSTALL_PATH: &str = "/v1/dashboard/embeddings/install-ollama";

/// The route that spawns or adopts `ollama serve` on 127.0.0.1:11434 and persists the managed
/// choice so node boot re-adopts it.
pub const OLLAMA_START_PATH: &str = "/v1/dashboard/embeddings/start-ollama";

/// The node's own health report; `memory_gate.enabled` is the witness [`gate_report`] reads.
pub const HEALTH_PATH: &str = "/v1/dashboard/health";

/// Whether the memory gate is enabled for this process. Default **on**.
#[must_use]
pub fn gate_enabled() -> bool {
    std::env::var(GATE_ENV).map_or(true, |value| switch_on(&value))
}

/// Whether the memory gate was **asked for explicitly** on this device (#448).
///
/// [`gate_enabled`] answers "is the gate the policy"; this answers "did the operator ask for it
/// HERE". The distinction keeps #448's darwin guarantee without dropping #436's first-run
/// install: the switch defaults on, but a *default* must not turn a keyword-only install into a
/// hidden runtime download at turn start. The first-run routes can stream a 900 s Ollama install,
/// which on the darwin bundle (no local embedder, no remote) turned a one-second turn into a 300 s
/// kill (job 155484). An explicit switch is the ask; unset or empty is not.
#[must_use]
pub fn gate_requested() -> bool {
    gate_requested_from(std::env::var(GATE_ENV).ok().as_deref())
}

/// The pure half of [`gate_requested`], so the rule is a test rather than an assumption about the
/// host's environment.
#[must_use]
fn gate_requested_from(value: Option<&str>) -> bool {
    value.is_some_and(|v| !v.trim().is_empty() && switch_on(v))
}

/// Read one switch value. Unset or empty keeps the default (on); only an explicit falsy word
/// disables it.
#[must_use]
fn switch_on(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "0" | "off" | "false" | "no"
    )
}

/// Whether the node this process is attached to is running the memory gate.
#[must_use]
pub fn gate_active() -> bool {
    std::env::var_os(GATE_ACTIVE_ENV).is_some_and(|value| !value.is_empty())
}

/// The node's own answer about its memory gate, read from `GET /v1/dashboard/health`.
///
/// The arms are deliberately distinct: `Off` is the node saying "no gate", `Absent` is a node
/// whose report carries no `memory_gate` block at all (an older build), and `Unjudged` is a node
/// that says its gate is CONFIGURED with no judge behind it (#411). Treating any two of these as
/// one turns a build that cannot answer, or a gate that cannot judge, into a claim that the gate
/// is off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateReport {
    /// `memory_gate.enabled` is `true` and a judge is behind it.
    On,
    /// `memory_gate.enabled` is `false`.
    Off,
    /// `memory_gate.enabled` is `true` and the node reports ZERO judges behind it (#368/#411).
    ///
    /// Not `Off`: the node says the gate is BUILT, it just has nobody to ask. Reading it as `Off`
    /// silenced every visibility signal Jack has about a configured gate — the judge probe, the
    /// held-lane recall, the sentinel's `judge` record and the vitals rows all took the "no gate"
    /// path (#411). It is also not `On`: no judge will answer, so no healthy gate banner is
    /// emitted, no judge is warmed, and nothing claims the writes are being judged.
    Unjudged,
    /// The body carries no readable `memory_gate.enabled` value.
    Absent,
}

/// Parse the node's `memory_gate` block. Pure, so the report's shape is a unit test rather than an
/// assumption about a live node.
///
/// #368: a gate with ZERO judges is not a running gate. The pinned v11.26.1 node reports a
/// non-nil `fleet-policy-pin` gate with `enabled: true` and `judges: 0` even when Jack removed both
/// judge env vars with `JACK_SAGE_MEMORY_GATE=off`; such a gate has no judge behind it, and a
/// write made against the real node settled to `committed` with no judge verdict.
///
/// #411: that state is [`GateReport::Unjudged`], NOT `Off`. Both the probe and the "no gate"
/// visibility paths keyed on `On`, so calling it `Off` hid a configured gate that cannot judge —
/// the judge health probe, the gate banner's absence and the vitals rows that should have named
/// the state. `Unjudged` keeps it distinct: the node says the gate is BUILT, and Jack says it has
/// no judge. An older report without the count cannot prove zero and keeps the `On` answer.
#[must_use]
pub fn gate_report(body: &Value) -> GateReport {
    let gate = body.get("memory_gate");
    match gate
        .and_then(|gate| gate.get("enabled"))
        .and_then(Value::as_bool)
    {
        Some(true) => {
            let judges = gate
                .and_then(|gate| gate.get("judges"))
                .and_then(Value::as_u64);
            if judges == Some(0) {
                GateReport::Unjudged
            } else {
                GateReport::On
            }
        }
        Some(false) => GateReport::Off,
        None => GateReport::Absent,
    }
}

/// The managed judge's ability to answer, not merely to be configured.
///
/// The node's `memory_gate.enabled` says SAGE BUILT a gate from `SAGE_LOCAL_JUDGE_MODEL`; it does
/// not say the model can load. On a device whose only GPU is already full, the first judge call is
/// a runner allocation failure (`failed to allocate compute pp buffers`) and every write is held.
/// A gate that cannot answer must be reported as unavailable, never as ON (#448).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JudgeHealth {
    /// The judge answered a minimal call: it loaded and produced a choice.
    Ready,
    /// The judge could not load or answer; the value is the user-facing reason.
    Unavailable(String),
}

/// The verdict alphabet SAGE's own gate accepts: `isLabel` in `internal/hunch/local.go` trims the
/// first token and accepts exactly `Y` or `N`; anything else is a label-missing failure the caller
/// must treat as unavailable.
///
/// A one-token answer makes this distinction load-bearing: when the judge's reasoning is not off,
/// that single token is a reasoning token and the answer carries NO content at all
/// (`finish_reason: "length"`, empty `message.content`). "A 2xx with a choice" is therefore not the
/// claim the gate needs — "the judge answered with a verdict" is.
fn is_verdict_token(text: &str) -> bool {
    matches!(text.trim(), "Y" | "N")
}

/// The first choice's message content, if the judge answered with a choice at all.
fn first_choice_content(value: &Value) -> Option<&str> {
    value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .and_then(|message| message.get("content"))
        .and_then(Value::as_str)
}

/// What a **re-judge** call got back (#798 item 4).
///
/// Distinct from [`JudgeHealth`], which answers "can this judge judge at all". A re-judge needs a
/// NUMBER to settle a row on, and the case that matters is the one a health probe cannot express:
/// the judge answered, but with a letter and no probability.
#[derive(Debug, Clone, PartialEq)]
pub enum RejudgeAnswer {
    /// The judge answered, and its probability that the row is yes is this.
    Scored(f64),
    /// The judge did not answer, or answered without a verdict. The string says why.
    Unjudged(String),
}

/// Ask the judge ONE question and read the answer's probability (#798 item 4).
///
/// The verdict is read the way SAGE's own client reads it, from `logprobs`: the accepted token's
/// alternatives carry the `Y` and `N` log-probabilities, and the ratio between the pair is the
/// probability the judge meant. That is why the answer is not just a letter — a bare `Y` says
/// nothing about how confident the judge was, and settling a row on it would apply the gate's
/// numeric bars to an answer that never had a number.
///
/// The route, the one-token budget, the temperature and `reasoning_effort: none` are the gate
/// probe's own, so a re-judge is the call SAGE makes rather than a second kind of request. A
/// non-2xx, unreadable JSON, or a reply with no letter and no `logprobs` is [`RejudgeAnswer::Unjudged`]
/// — the fail-safe direction, because the caller then leaves the row held.
#[must_use]
pub fn ask_judge_probability(
    base_url: &str,
    model: &str,
    prompt: &str,
    timeout: Duration,
) -> RejudgeAnswer {
    let base = base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return RejudgeAnswer::Unjudged("the node reported no judge URL".to_string());
    }
    let url = format!("{base}{JUDGE_CHAT_PATH}");
    let body = serde_json::to_vec(&serde_json::json!({
        "model": model,
        "messages": [{ "role": "user", "content": prompt }],
        "max_tokens": 1,
        "temperature": 0,
        "stream": false,
        // The probability. Without these two the reply is a letter and nothing more.
        "logprobs": true,
        "top_logprobs": 5,
        "reasoning_effort": "none",
        "keep_alive": -1,
    }))
    .unwrap_or_default();
    let headers = [("Content-Type".to_string(), "application/json".to_string())];
    let response = match crate::http::request_timeout(&url, "POST", &headers, &body, timeout) {
        Ok(response) => response,
        Err(err) => return RejudgeAnswer::Unjudged(format!("judge unreachable ({err})")),
    };
    if !(200..300).contains(&response.status) {
        return RejudgeAnswer::Unjudged(format!("judge answered HTTP {}", response.status));
    }
    let Ok(value) = serde_json::from_slice::<Value>(&response.body) else {
        return RejudgeAnswer::Unjudged("judge answered unreadable JSON".to_string());
    };
    match verdict_probability(&value) {
        Some(p) => RejudgeAnswer::Scored(p),
        None => RejudgeAnswer::Unjudged("the judge answered no readable Y/N verdict".to_string()),
    }
}

/// P(yes) from one judged reply, or `None` when the reply carries no readable verdict.
///
/// Pure, so the arithmetic is a unit test rather than a live judge. Reads the first token's
/// `top_logprobs` twice — once for `Y`, once for `N` — and normalises between the pair. A token
/// carrying the single letter on either side counts, in either case. A reply with neither letter,
/// or one whose `logprobs` are absent, is not a verdict.
fn verdict_probability(value: &Value) -> Option<f64> {
    let alternatives = value
        .get("choices")?
        .as_array()?
        .first()?
        .get("logprobs")?
        .get("content")?
        .as_array()?
        .first()?
        .get("top_logprobs")?
        .as_array()?;
    let logprob_of = |letter: &str| {
        alternatives.iter().find_map(|alt| {
            let token = alt.get("token").and_then(Value::as_str)?;
            if token.trim().eq_ignore_ascii_case(letter) {
                alt.get("logprob").and_then(Value::as_f64)
            } else {
                None
            }
        })
    };
    let (yes, no) = (logprob_of("Y")?, logprob_of("N")?);
    // Softmax over just these two letters: `exp` is monotone, so their difference is all that
    // matters, and subtracting the larger keeps the exponent in range.
    let (hi, lo, invert) = if yes > no {
        (yes, no, false)
    } else {
        (no, yes, true)
    };
    let p_hi = 1.0 / (1.0 + (lo - hi).exp());
    Some(if invert { 1.0 - p_hi } else { p_hi })
}

/// Ask the managed judge to answer one token. This is the same OpenAI-compatible route SAGE's own
/// `hunch.LocalClient` asks, so a success means the model that will judge writes actually loaded
/// and produced the VERDICT it was asked for; a non-2xx, a body with no choice, an answer that is
/// not that verdict ([`is_verdict_token`]), or a transport error is UNAVAILABLE.
///
/// The call is bounded by `timeout`; a judge that cannot answer within the caller's budget is
/// reported unavailable (the safe direction — the gate holds rather than accepts).
///
/// #798: a TIMEOUT is also the hand-off. The caller's budget is ~20 s and a cold CPU load is
/// 11-13 s plus first inference, so the first caller after an unload will usually expire. Because
/// Ollama binds the load to the request's context, that expiry aborts the load too. So on a
/// transport timeout this starts [`start_judge_load`] — a detached request with its own
/// [`JUDGE_LOAD_TIMEOUT`] — before returning. The caller still answers inside its own budget, and
/// the next one finds the model loading in `/api/ps` instead of cold.
#[must_use]
pub fn probe_judge(base_url: &str, model: &str, timeout: Duration) -> JudgeHealth {
    probe_judge_untimed(base_url.trim().trim_end_matches('/'), model, timeout)
}

/// [`probe_judge`], keeping the round-trip it measured (#798).
///
/// The same call, so the timing is the real thing the gate pays. Split out rather than timed by
/// the caller so a slow-but-successful judge — the shape that precedes every silent hold — is
/// observable at all: `JudgeHealth::Ready` alone cannot tell 1 s from 28 s.
#[must_use]
pub fn probe_judge_timed(base_url: &str, model: &str, timeout: Duration) -> JudgedCall {
    let started = std::time::Instant::now();
    let health = probe_judge_untimed(base_url.trim().trim_end_matches('/'), model, timeout);
    JudgedCall {
        health,
        elapsed: started.elapsed(),
    }
}

/// The gate's own budget for one judged write, as the issue measured it (`30 s deadline`, #798).
///
/// **This is the gate's, not the loader's.** The residency half gives the detached load
/// [`JUDGE_LOAD_TIMEOUT`] so no caller owns it; a load that no longer blocks anyone still says
/// nothing about how long a judged write may take, so the two deadlines stay separate. This one
/// remains only the yardstick [`judge_latency_line`] measures against.
pub const JUDGE_GATE_DEADLINE: Duration = Duration::from_secs(30);

/// How much of the deadline counts as "close": 70 %, so the warning arrives while the gate still
/// has room rather than only after it has already failed closed.
const SLOW_FRACTION: f32 = 0.7;

/// One probe with the round-trip it measured (#798).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JudgedCall {
    /// What the judge did.
    pub health: JudgeHealth,
    /// How long the whole call took.
    pub elapsed: Duration,
}

/// The warning for a judge whose round-trip is close to the gate's deadline (#798), else `None`.
///
/// Both halves matter and the quiet one is the bug: a write that answers in 28 s of a 30 s budget
/// is a write racing the deadline, and the measured incident had held writes with no line showing
/// them approaching it. `deadline` is a parameter so the residency half's own budget can be
/// passed once it exists. The line names BOTH figures — `73 s` alone says nothing about lateness.
///
/// Pure, so the threshold and the wording are a unit test instead of a live slow node.
#[must_use]
pub fn judge_latency_line(elapsed: Duration, deadline: Duration, model: &str) -> Option<String> {
    if deadline.is_zero() {
        return None;
    }
    if elapsed < deadline.mul_f32(SLOW_FRACTION) {
        return None;
    }
    let ratio = elapsed.as_secs_f64() / deadline.as_secs_f64();
    Some(format!(
        "judge slow: {:.0} s vs {:.0} s deadline ({:.0}% of the gate's budget, {model}) — a \
         judged write at this pace can trip the deadline and be held",
        elapsed.as_secs_f64(),
        deadline.as_secs_f64(),
        ratio * 100.0
    ))
}

fn probe_judge_untimed(base: &str, model: &str, timeout: Duration) -> JudgeHealth {
    if base.is_empty() {
        return JudgeHealth::Unavailable("the node reported no managed-Ollama URL".to_string());
    }
    let url = format!("{base}{JUDGE_CHAT_PATH}");
    let body = serde_json::to_vec(&serde_json::json!({
        "model": model,
        "messages": [{ "role": "user", "content": "Answer with the single letter Y." }],
        "max_tokens": 1,
        "temperature": 0,
        "stream": false,
        "reasoning_effort": "none",
        // The OpenAI-compatible route does not read this (only `/api/chat` does), so the engine env
        // is what applies it; carrying it keeps the intent visible next to the request.
        "keep_alive": -1,
    }))
    .unwrap_or_default();
    let headers = [("Content-Type".to_string(), "application/json".to_string())];
    match crate::http::request_timeout(&url, "POST", &headers, &body, timeout) {
        Ok(response) if (200..300).contains(&response.status) => {
            match serde_json::from_slice::<Value>(&response.body) {
                Ok(value)
                    if value
                        .get("choices")
                        .and_then(Value::as_array)
                        .is_some_and(|choices| !choices.is_empty()) =>
                {
                    // A choice is not yet an answer: the one-token budget can be spent on a
                    // reasoning token, leaving content empty. Only SAGE's own verdict alphabet
                    // proves the judge can judge.
                    match first_choice_content(&value) {
                        Some(content) if is_verdict_token(content) => JudgeHealth::Ready,
                        Some(content) => JudgeHealth::Unavailable(format!(
                            "the judge answered {:?}, not a Y/N verdict",
                            snippet(content)
                        )),
                        None => JudgeHealth::Unavailable(
                            "the judge answered without message content".to_string(),
                        ),
                    }
                }
                Ok(_) => {
                    JudgeHealth::Unavailable("the judge answered without a choice".to_string())
                }
                Err(err) => {
                    JudgeHealth::Unavailable(format!("the judge answered unreadable JSON: {err}"))
                }
            }
        }
        Ok(response) => JudgeHealth::Unavailable(format!(
            "HTTP {}: {}",
            response.status,
            snippet(&response.body_text())
        )),
        // #798: the caller's budget expired, so the load it was waiting on died with it. Hand the
        // load to a request nobody is holding, or the next caller repeats the same expiry forever.
        Err(err) => {
            start_judge_load(base, model);
            JudgeHealth::Unavailable(err)
        }
    }
}

/// Where the managed Ollama says the judge's model actually lives, read from its `/api/ps` body.
///
/// Ollama lists one entry per loaded model with two size fields: `size` (the model's whole
/// footprint) and `size_vram` (the part of it in device memory). The measured CPU-only signature
/// in this tree is `size_vram: 0` with a non-zero `size` ([`OLLAMA_CPU_LIBRARY`]), and the measured
/// GPU-resident signature is a `size_vram` of `987,548,875 B` against a whole-model `size` of the
/// same order ([`crate::placement`]). So the ratio, not the absolute number, is what says where the
/// work is.
///
/// The important arm is the one that is NOT a verdict. An absent entry means the model is not
/// loaded — which is an absence of a load, not evidence of where a load would land — and an
/// unreadable or missing `size_vram` means the body proved nothing. Both are
/// [`Residency::Unknown`], never [`Residency::Cpu`]: see that type's doc comment, which exists
/// precisely so a parse quirk cannot demote a healthy GPU engine.
#[must_use]
pub fn ps_residency(body: &Value, model: &str) -> Residency {
    let Some(entry) = body
        .get("models")
        .and_then(Value::as_array)
        .and_then(|models| {
            models.iter().find(|entry| {
                ["name", "model"].iter().any(|key| {
                    entry
                        .get(*key)
                        .and_then(Value::as_str)
                        .is_some_and(|name| tag_matches(name, model))
                })
            })
        })
    else {
        // Not loaded (or not listed): nothing is claimed about residency.
        return Residency::Unknown;
    };
    let (Some(size), Some(vram)) = (
        entry.get("size").and_then(Value::as_u64),
        entry.get("size_vram").and_then(Value::as_u64),
    ) else {
        // The field this reader exists for is missing: no evidence either way.
        return Residency::Unknown;
    };
    // `size == 0` is not a model, so a zero total cannot make `0 >= 0` read as GPU-resident.
    if size == 0 {
        return Residency::Unknown;
    }
    if vram == 0 {
        // Measured CPU-only shape: loaded, non-zero footprint, nothing in device memory.
        return Residency::Cpu {
            offloaded: 0,
            layers: 0,
        };
    }
    if vram >= size {
        // The whole model is in device memory.
        return Residency::Gpu {
            offloaded: 0,
            layers: 0,
        };
    }
    // Loaded, but with part of the model on the host: not fully GPU-resident, which is the state
    // `parse_load_residency` also refuses to call GPU.
    Residency::Cpu {
        offloaded: 0,
        layers: 0,
    }
}

/// Whether an Ollama-reported tag names `wanted`, tolerating the implicit `:latest`.
///
/// Ollama writes a bare name for the default tag in some listings and `name:latest` in others;
/// `/api/tags` matching in this module is exact, but a **residency** read must not report
/// "not loaded" for the same model spelled two ways — that would turn a real GPU observation into
/// [`Residency::Unknown`] and lose the evidence this check exists to gather.
fn tag_matches(reported: &str, wanted: &str) -> bool {
    let strip = |tag: &str| {
        tag.strip_suffix(":latest")
            .unwrap_or(tag)
            .trim()
            .to_string()
    };
    strip(reported) == strip(wanted)
}

/// What the managed judge's own report says about fulfilling the placement plan (#581).
///
/// `health` is the existing liveness answer and is unchanged by this type: a CPU-resident judge
/// still answers, it is only slower. `load` is the separate question of whether the plan's GPU
/// claim survived a real load, which is what #581 filed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JudgeProbe {
    /// Whether the judge can answer at all (unchanged `#448` meaning).
    pub health: JudgeHealth,
    /// Whether the engine's own residency agrees with the plan.
    pub load: LoadCheck,
}

impl JudgeProbe {
    /// A probe that made no residency claim — every arm that did not reach a running engine.
    ///
    /// `LoadCheck::NotRun` rather than a mismatch, because nothing was measured; the plan is not
    /// contradicted by an engine this arm never asked.
    #[must_use]
    pub fn not_run(health: JudgeHealth) -> Self {
        Self {
            health,
            load: LoadCheck::NotRun,
        }
    }
}

/// Is the judge positively ABSENT from the engine's loaded set? (#798)
///
/// Deliberately NOT `ps_residency(..) == Residency::Unknown`: that type folds "not listed" together
/// with "listed but its `size_vram` was unreadable" ([`ps_residency`]), and the second is a model
/// that IS loaded. Reading that as absent would detach a load for a judge already in memory.
/// `Some(false)` therefore means an entry was listed for the model at all; `None` is "cannot tell",
/// and the caller then just probes — a needless detach costs a wasted request, a missed one costs
/// the reload the issue filed.
fn judge_absent(base: &str, model: &str, ps_timeout: Duration) -> Option<bool> {
    let url = format!("{base}{OLLAMA_PS_PATH}");
    let response = crate::http::request_timeout(&url, "GET", &[], b"", ps_timeout).ok()?;
    if !(200..300).contains(&response.status) {
        return None;
    }
    let body: Value = serde_json::from_slice(&response.body).ok()?;
    let models = body.get("models")?.as_array()?;
    let listed = models.iter().any(|entry| {
        ["name", "model"].iter().any(|key| {
            entry
                .get(*key)
                .and_then(Value::as_str)
                .is_some_and(|name| tag_matches(name, model))
        })
    });
    Some(!listed)
}

/// Probe the managed judge for liveness **and** its own residency answer (#581).
///
/// The order matters twice. The chat probe runs first and unchanged, because it is what makes the
/// model LOAD — asking `/api/ps` before the engine has loaded the judge would only ever report "not
/// listed", which is [`Residency::Unknown`] and proves nothing. Only a `Ready` judge is then asked
/// where it lives, so the residency read sees a loaded model.
///
/// #798 is the one exception, and it is why the `#581` read below is deliberately NOT the first
/// thing here: when the model is not resident at all, the chat probe below is a load the caller
/// will abandon at its own ~20 s deadline. Ollama ties a load to its request's context, so that
/// abandonment aborts the load — the loop #798 filed. A positively absent judge therefore gets a
/// detached load FIRST ([`start_judge_load`], own [`JUDGE_LOAD_TIMEOUT`], nobody's deadline
/// attached); the probe below then queues behind that load and very often answers `Ready` inside
/// the caller's budget anyway. If it does not, only the caller's own request dies and the detached
/// one carries the load to completion, so the next caller finds it loaded.
///
/// A `/api/ps` that cannot be read, answers non-2xx, or carries no usable `size_vram` yields
/// [`Residency::Unknown`] — **never** [`Residency::Cpu`]. The caller reports a mismatch to the
/// operator but acts on [`LoadCheck::is_demoted_to_cpu`], which only a measured CPU residency
/// satisfies.
#[must_use]
pub fn probe_judge_placement(
    base_url: &str,
    model: &str,
    planned: Target,
    health_timeout: Duration,
    ps_timeout: Duration,
) -> JudgeProbe {
    let trimmed = base_url.trim().trim_end_matches('/');
    if !trimmed.is_empty() && judge_absent(trimmed, model, ps_timeout) == Some(true) {
        start_judge_load(trimmed, model);
    }
    let health = probe_judge(base_url, model, health_timeout);
    let ready = matches!(health, JudgeHealth::Ready);
    if !ready {
        // An unanswerable judge is `#448`'s business, not a residency claim.
        return JudgeProbe::not_run(health);
    }
    let base = base_url.trim().trim_end_matches('/');
    let observed = if base.is_empty() {
        Residency::Unknown
    } else {
        match crate::http::request_timeout(
            &format!("{base}{OLLAMA_PS_PATH}"),
            "GET",
            &[],
            b"",
            ps_timeout,
        ) {
            Ok(response) if (200..300).contains(&response.status) => {
                match serde_json::from_slice::<Value>(&response.body) {
                    Ok(body) => ps_residency(&body, model),
                    // Unreadable JSON is an absence of evidence, not a CPU verdict.
                    Err(_) => Residency::Unknown,
                }
            }
            _ => Residency::Unknown,
        }
    };
    JudgeProbe {
        health,
        load: classify_residency(planned, observed),
    }
}

/// How long the background warm-up may wait for the managed judge to load (#525).
///
/// The GPU-first derived judge was measured loading **cold in ~62 s** on the MX130 (issue #525);
/// a warm judge answers a one-token call in ~1.2 s (spec §2.2). This is ~2x the observed cold load
/// and the same ceiling the reranker's `STARTUP_TIMEOUT` uses, so a genuinely cold model is
/// reported as "still loading" rather than "broken", while a wedged engine cannot hold the
/// background thread forever. Nothing on the session path ever waits on it.
pub const JUDGE_WARM_TIMEOUT: Duration = Duration::from_secs(120);

/// How often the background keeper re-pings a warmed managed judge (#798).
///
/// Ten minutes, against a [`OLLAMA_KEEP_ALIVE`] of 30m: comfortably inside the window, so the
/// model never expires between calls and a judged write never meets a cold load. It must stay well
/// under the keep-alive — a keeper that fires at the boundary is racing the unload it exists to
/// prevent. `JUDGE_KEEP_RESIDENT_INTERVAL` is a plain ping of the same route the gate uses.
pub const JUDGE_KEEP_RESIDENT_INTERVAL: Duration = Duration::from_secs(600);

/// What one resident keeper ping did (#798).
///
/// Distinct from [`JudgeWarm`] on the arm that matters: a ping that answers proves only that the
/// model is THERE, so "the model was reloaded" is only knowable from the timing, which is why the
/// slow arm is its own variant rather than a `Warmed` the caller has to eyeball.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JudgeKeep {
    /// The model answered at resident speed — it was already loaded, as it should be.
    Resident(Duration),
    /// The model answered, but so slowly it must have been reloaded: the ping raced the unload
    /// and LOST, so the interval is too long or something else is evicting the model.
    Reloaded(Duration),
    /// The ping did not complete inside its bound (the engine is wedged or loading).
    TimedOut(Duration),
    /// The ping failed for any other reason.
    Failed(String),
}

/// Whether a keeper ping that took `elapsed` proves the model was still resident (#798).
///
/// The warm judge answers a one-token call in ~1.2 s and a cold load takes ~62 s (both measured in
/// this tree, #525), so the two are three orders of magnitude apart and any line between them
/// works. [`JudgeKeep::Reloaded`] exists for exactly that: a keeper that keeps KILLING the resident
/// window looks identical to a good one if all it reports is "answered", which is how a judged
/// write's cold load can persist while a keeper is nominally running.
#[must_use]
pub fn keep_judge(base_url: &str, model: &str, timeout: Duration) -> JudgeKeep {
    match warm_judge(base_url, model, timeout) {
        JudgeWarm::Warmed(elapsed) if elapsed < JUDGE_RESIDENT_CEILING => {
            JudgeKeep::Resident(elapsed)
        }
        JudgeWarm::Warmed(elapsed) => JudgeKeep::Reloaded(elapsed),
        JudgeWarm::TimedOut(elapsed) => JudgeKeep::TimedOut(elapsed),
        JudgeWarm::Failed(reason) => JudgeKeep::Failed(reason),
    }
}

/// Above this a "successful" ping means the model had to LOAD, not that it was already there
/// (#798). Ten seconds: ~8x the measured warm answer and ~1/6 of the measured cold load, so the
/// arm is not a hair-trigger on a loaded box.
pub const JUDGE_RESIDENT_CEILING: Duration = Duration::from_secs(10);

/// The line one keeper ping reports (#798) — only when it says something the warm-up line cannot.
///
/// A healthy ping is silent: the keeper runs every ten minutes and a line each time would be noise.
/// `None` for [`JudgeKeep::Resident`], so the transcript stays quiet while the model behaves.
#[must_use]
pub fn judge_keep_line(model: &str, outcome: &JudgeKeep) -> Option<String> {
    match outcome {
        JudgeKeep::Resident(_) => None,
        JudgeKeep::Reloaded(elapsed) => Some(format!(
            "jack: SAGE's memory judge {model} had to RELOAD ({} ms) — the resident window is \
             shorter than the keep pace, so judged writes may meet a cold load",
            elapsed.as_millis()
        )),
        JudgeKeep::TimedOut(elapsed) => Some(format!(
            "jack: SAGE's memory judge {model} did not answer a keep-resident ping in {} ms — it is \
             loading or wedged, and judged writes may be held",
            elapsed.as_millis()
        )),
        JudgeKeep::Failed(reason) => Some(format!(
            "jack: SAGE's memory judge {model} keep-resident ping failed ({reason})"
        )),
    }
}

/// Run the resident keeper for as long as the caller keeps it alive (#798).
///
/// The bug: `OLLAMA_KEEP_ALIVE=30m` unloads the judge, and the first caller after the unload is
/// SAGE's own judged write with its 30 s deadline — which the ~62 s cold load cannot fit, so the
/// write is HELD and the model load may be cancelled with it. A one-shot warm-up at session start
/// only covers the START of a session; an idle stretch longer than the keep-alive reproduces the
/// bug in the middle of one.
///
/// Pings are `JUDGE_KEEP_RESIDENT_INTERVAL` apart, each with its own generous bound, and the keeper
/// speaks only when a ping has something to say. Returns when `stop` returns true, so the caller's
/// shutdown is honoured on the next tick rather than at process exit.
pub fn keep_judge_resident(
    base_url: &str,
    model: &'static str,
    interval: Duration,
    stop: impl Fn() -> bool,
) {
    loop {
        std::thread::sleep(interval);
        if stop() {
            return;
        }
        let outcome = keep_judge(base_url, model, JUDGE_WARM_TIMEOUT);
        if let Some(line) = judge_keep_line(model, &outcome) {
            // The caller's `judge_line` is CLI-side and this runs off it, so the keeper logs to the
            // debug sink under the same `jack-judge` prefix the CLI uses for this subsystem.
            jack_provider::debug::log(&format!("jack-judge: {line}"));
        }
    }
}

/// The tiny prompt the warm-up sends (#525).
///
/// Deliberately not SAGE's own wording: the request SHAPE is SAGE's (`/v1/chat/completions`, one
/// tiny user message, a small `max_tokens`), and the text is Jack's, so the warm-up (and a test
/// stand-in) can tell it apart from the health probe without touching SAGE.
pub const JUDGE_WARM_PROMPT: &str = "warm";

/// What the background warm-up observed (#525).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JudgeWarm {
    /// The judge answered after the model loaded; the duration is the whole call.
    Warmed(Duration),
    /// The call did not complete within the bound. The model may still be loading.
    TimedOut(Duration),
    /// The call failed for a reason other than a timeout.
    Failed(String),
}

/// Warm the managed judge so SAGE's first judged write does not pay the cold load (#525).
///
/// The request is the same OpenAI-compatible route SAGE's `hunch.LocalClient` asks, carrying the
/// tag the node was ACTUALLY booted with (§2.2: the derived tag on a GPU fit, else the stock
/// tag), a tiny prompt and `max_tokens: 1`. Answering it requires the runtime to load the model
/// into VRAM — exactly the work the first judged write would otherwise do inside SAGE's own
/// budget. The caller runs this off the session's critical path and only logs the result; a warm
/// failure is never fatal.
///
/// The warmed engine is silent while it loads, so the client's own timeout surfaces in TWO shapes:
/// the aggregate `deadline elapsed` and, when the per-read `SO_RCVTIMEO` trips first, `read
/// response: no header terminator` (the exact string the issue observed). Both are
/// [`JudgeWarm::TimedOut`] (still loading), never a broken judge. Any other transport error, a
/// non-2xx, unreadable JSON, or a 2xx with no choice is [`JudgeWarm::Failed`].
#[must_use]
pub fn warm_judge(base_url: &str, model: &str, timeout: Duration) -> JudgeWarm {
    let base = base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return JudgeWarm::Failed("the node reported no managed-Ollama URL".to_string());
    }
    let url = format!("{base}{JUDGE_CHAT_PATH}");
    let body = serde_json::to_vec(&serde_json::json!({
        "model": model,
        "messages": [{ "role": "user", "content": JUDGE_WARM_PROMPT }],
        "max_tokens": 1,
        "temperature": 0,
        "stream": false,
        "reasoning_effort": "none",
    }))
    .unwrap_or_default();
    let headers = [("Content-Type".to_string(), "application/json".to_string())];
    let started = std::time::Instant::now();
    match crate::http::request_timeout(&url, "POST", &headers, &body, timeout) {
        Ok(response) if (200..300).contains(&response.status) => {
            let elapsed = started.elapsed();
            match serde_json::from_slice::<Value>(&response.body) {
                Ok(value)
                    if value
                        .get("choices")
                        .and_then(Value::as_array)
                        .is_some_and(|choices| !choices.is_empty()) =>
                {
                    JudgeWarm::Warmed(elapsed)
                }
                Ok(_) => JudgeWarm::Failed("the judge answered without a choice".to_string()),
                Err(err) => JudgeWarm::Failed(format!("the judge answered unreadable JSON: {err}")),
            }
        }
        Ok(response) => JudgeWarm::Failed(format!(
            "HTTP {}: {}",
            response.status,
            snippet(&response.body_text())
        )),
        // Both are the client's own timeout while the engine is still loading: the aggregate
        // deadline, and the per-read timeout that ends with no header written (`http.rs` breaks on
        // `WouldBlock`, leaving no terminator). The issue's own 499 read
        // `read response: no header terminator`, so this must not read as "broken".
        Err(err) if err.contains("deadline elapsed") || err.contains("no header terminator") => {
            JudgeWarm::TimedOut(started.elapsed())
        }
        Err(err) => JudgeWarm::Failed(err),
    }
}

/// The normal line for a completed background warm-up (#525).
///
/// Pure, so the operator-visible contract — "warmed in N ms", "still loading", or "warm-up
/// failed" — is a unit test rather than formatting asserted against a live run. Every arm is
/// normal (`judge_line`) output: the operator must be able to tell "the first call may be slow"
/// from "the judge is broken" without `--debug`.
#[must_use]
pub fn judge_warm_line(model: &str, outcome: &JudgeWarm) -> String {
    match outcome {
        JudgeWarm::Warmed(elapsed) => format!(
            "jack: SAGE's memory judge warmed in {} ms ({model})",
            elapsed.as_millis()
        ),
        JudgeWarm::TimedOut(elapsed) => format!(
            "jack: SAGE's memory judge is still loading after {} ms ({model}) — the first judged \
             write may be slow; the load continues in the background",
            elapsed.as_millis()
        ),
        JudgeWarm::Failed(reason) => format!(
            "jack: SAGE's memory judge {model} warm-up failed ({reason}) — the first judged write \
             may be HELD until the judge can load"
        ),
    }
}

/// A short body excerpt for a notice: enough to identify the node's own error, never its whole
/// answer.
fn snippet(text: &str) -> String {
    let trimmed = text.trim();
    let mut out: String = trimmed.chars().take(200).collect();
    if trimmed.chars().count() > 200 {
        out.push('…');
    }
    out
}

/// Which judge model SAGE should build at its next boot (#505).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JudgeModel {
    /// SAGE's stock tag; its managed Ollama auto-fits the offload count.
    Stock,
    /// Jack's derived tag with an explicit `num_gpu 99`.
    Derived,
}

impl JudgeModel {
    /// The tag, which is the value of [`LOCAL_JUDGE_MODEL_ENV`].
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Stock => JUDGE_MODEL,
            Self::Derived => JUDGE_GPU_MODEL,
        }
    }

    /// Read a tag back. Anything that is not [`JUDGE_GPU_MODEL`] reads as the stock model, so an
    /// absent or unknown recorded value never makes the health probe ask for a tag nobody built.
    #[must_use]
    pub fn from_name(name: &str) -> Self {
        if name.trim() == JUDGE_GPU_MODEL {
            Self::Derived
        } else {
            Self::Stock
        }
    }
}

/// The pure #505 judge-model decision: which tag and why. The reason is carried into the log line
/// when Jack keeps the stock model, so "stock" is never an unexplained default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JudgeModelChoice {
    /// The tag SAGE should build.
    pub model: JudgeModel,
    /// Why that tag won.
    pub reason: String,
}

impl JudgeModelChoice {
    /// The `SAGE_LOCAL_JUDGE_MODEL` value this choice selects.
    #[must_use]
    pub fn name(&self) -> &'static str {
        self.model.name()
    }
}

/// Decide the judge model from the #505 placement plan (pure).
///
/// Only an effective **GPU** placement derives the explicit-offload model. A CPU placement and an
/// unprobeable inventory both keep SAGE's stock tag: they are the arms where the engine's own
/// behaviour is either correct (CPU) or the only honest answer (autodetect), and forcing
/// `num_gpu 99` there would ask a CPU-only engine — or an unknown device — for a GPU.
#[must_use]
pub fn judge_model_choice(plan: &crate::placement::Plan) -> JudgeModelChoice {
    use crate::placement::{ModelKind, Target};

    let detail = plan.placement(ModelKind::Judge).map_or_else(
        || "the plan carries no judge placement".to_string(),
        |p| p.reason.clone(),
    );
    match plan.target(ModelKind::Judge) {
        Target::Gpu => JudgeModelChoice {
            model: JudgeModel::Derived,
            reason: format!("the #505 fit places the judge on the GPU ({detail})"),
        },
        Target::Cpu => JudgeModelChoice {
            model: JudgeModel::Stock,
            reason: format!("the #505 fit keeps the judge off the GPU ({detail})"),
        },
        Target::Unverified => JudgeModelChoice {
            model: JudgeModel::Stock,
            reason: format!(
                "the GPU inventory could not be probed ({detail}), so the engine's own autodetect \
                 decides"
            ),
        },
    }
}

/// The Modelfile that defines [`JUDGE_GPU_MODEL`] (#505, #527).
///
/// This is the product definition, kept beside the tag and the create body so the three cannot
/// drift; the wire body below is the same definition in the shape the runtime accepts.
///
/// `use_mmap true` is part of the definition because the pinned runtime's default is the other way
/// round (#527): a tag with no `use_mmap` launched its runner with `--no-mmap` (observed on Ollama
/// 0.31.1), which reads the ~795 MiB blob (784 MiB mapped) into anonymous host memory even when every layer is
/// offloaded, so that host copy stays resident for a judge that lives in VRAM. With the explicit
/// PARAMETER the same runtime omits `--no-mmap` and maps the blob instead: the host-side weights are
/// file-backed and reclaimable. `num_gpu 99` and `num_ctx 4096` are unchanged.
#[must_use]
pub fn gpu_judge_modelfile() -> String {
    format!(
        "FROM {JUDGE_MODEL}\nPARAMETER num_gpu {JUDGE_GPU_LAYERS}\n\
         PARAMETER num_ctx {JUDGE_GPU_NUM_CTX}\nPARAMETER use_mmap true\n"
    )
}

/// The `POST /api/create` body for [`JUDGE_GPU_MODEL`].
///
/// The shape is the one the bundled Ollama 0.34.4 client itself sends for `ollama create`, captured
/// from that binary against a loopback mock: `model` names the new tag, `from` the source model,
/// and `parameters` an object of `PARAMETER` names to values. The same runtime's server requires
/// `from` or `files` ("neither 'from' or 'files' was specified"), so the deprecated whole-Modelfile
/// string form is deliberately not used; [`gpu_judge_modelfile`] remains the definition and the
/// unit-test witness for these values.
#[must_use]
pub fn gpu_judge_create_body() -> Value {
    serde_json::json!({
        "model": JUDGE_GPU_MODEL,
        "from": JUDGE_MODEL,
        "parameters": {
            "num_gpu": JUDGE_GPU_LAYERS,
            "num_ctx": JUDGE_GPU_NUM_CTX,
            "use_mmap": true,
        },
        "stream": false,
    })
}

/// Whether an Ollama `/api/tags` body lists `model`.
///
/// Both the modern and legacy shapes name a model: current Ollama writes `name`, older bodies also
/// carry `model`. Either exact match is a hit; a near-miss tag is not.
#[must_use]
pub fn tags_has_model(body: &Value, model: &str) -> bool {
    body.get("models")
        .and_then(Value::as_array)
        .is_some_and(|models| {
            models.iter().any(|entry| {
                ["name", "model"].iter().any(|key| {
                    entry
                        .get(*key)
                        .and_then(Value::as_str)
                        .is_some_and(|name| name.trim() == model)
                })
            })
        })
}

/// The `/api/show` body for the derived tag.
///
/// Captured from the bundled 0.34.4 client: `ollama show <tag>` sends the tag in `name` and leaves
/// `model` empty. Both keys carry the tag here, so the request is exact for this deployment's
/// server and still names the model for a server that reads `model`.
#[must_use]
pub fn gpu_judge_show_body() -> Value {
    serde_json::json!({
        "name": JUDGE_GPU_MODEL,
        "model": JUDGE_GPU_MODEL,
    })
}

/// The `PARAMETER` map from an `/api/show` body, if the body carries one.
///
/// This runtime returns `parameters` as the Modelfile's PARAMETER lines in ONE string
/// (`"num_gpu 99\nnum_ctx 4096\n"`, verified by feeding that body to the bundled client's
/// `ollama show`); a newer shape may return an object. The `modelfile` string is a fallback when
/// `parameters` is absent or empty. Names are lowercased; values are kept as text.
#[must_use]
pub fn show_parameters(body: &Value) -> Option<std::collections::BTreeMap<String, String>> {
    let mut out = std::collections::BTreeMap::new();
    if let Some(raw) = body.get("parameters") {
        if let Some(text) = raw.as_str() {
            for line in text.lines() {
                let mut parts = line.split_whitespace();
                if let (Some(key), Some(value)) = (parts.next(), parts.next()) {
                    out.insert(key.to_ascii_lowercase(), value.to_string());
                }
            }
        } else if let Some(map) = raw.as_object() {
            for (key, value) in map {
                let text = match value {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                };
                out.insert(key.to_ascii_lowercase(), text);
            }
        }
    }
    if out.is_empty() {
        if let Some(modelfile) = body.get("modelfile").and_then(Value::as_str) {
            for line in modelfile.lines() {
                let mut parts = line.split_whitespace();
                if parts
                    .next()
                    .is_some_and(|directive| directive.eq_ignore_ascii_case("PARAMETER"))
                {
                    if let (Some(key), Some(value)) = (parts.next(), parts.next()) {
                        out.insert(key.to_ascii_lowercase(), value.to_string());
                    }
                }
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Whether a `/api/show` body's parameters match the derived definition.
///
/// A body with no readable parameters does **not** match: the name alone is not the definition, and
/// the caller recreates the tag so a stale derivative cannot survive behind a matching name. The
/// `use_mmap` flag is compared too (#527): a derivative created before this parameter existed reads
/// back `num_gpu`/`num_ctx` exactly while still launching `--no-mmap`, so it must be recreated once.
#[must_use]
pub fn show_parameters_match(body: &Value) -> bool {
    let Some(parameters) = show_parameters(body) else {
        return false;
    };
    let matches = |name: &str, expected: u32| {
        parameters
            .get(name)
            .and_then(|value| value.trim().parse::<u32>().ok())
            == Some(expected)
    };
    let flag = |name: &str| {
        parameters
            .get(name)
            .is_some_and(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "true" | "1"))
    };
    matches("num_gpu", JUDGE_GPU_LAYERS)
        && matches("num_ctx", JUDGE_GPU_NUM_CTX)
        && flag("use_mmap")
}

/// Ensure the derived GPU judge tag exists in the managed Ollama at `base_url`, a
/// `http://host:port` endpoint.
///
/// `Ok(true)` means the tag was created now; `Ok(false)` means it was already present and nothing
/// was written. `Err` is a named reason the caller reports before keeping SAGE's stock model — a
/// create failure is never fatal to the session. The check is a `/api/tags` read plus, when the tag
/// exists, a `/api/show` parameter comparison, so an existing tag costs no model load and is
/// recreated only when its definition is stale. The create itself is the runtime's own
/// `POST /api/create` (never a Jack-side file or engine).
pub fn ensure_gpu_judge_model(base_url: &str, timeout: Duration) -> Result<bool, String> {
    let base = base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err("the managed-Ollama URL is empty".to_string());
    }
    let headers = [("Content-Type".to_string(), "application/json".to_string())];

    let tags_url = format!("{base}{OLLAMA_TAGS_PATH}");
    let tags = crate::http::request_timeout(&tags_url, "GET", &[], b"", timeout)
        .map_err(|e| format!("GET {OLLAMA_TAGS_PATH}: {e}"))?;
    if tags.status != 200 {
        return Err(format!(
            "GET {OLLAMA_TAGS_PATH} answered HTTP {}: {}",
            tags.status,
            snippet(&tags.body_text())
        ));
    }
    let listed: Value = serde_json::from_slice(&tags.body)
        .map_err(|e| format!("GET {OLLAMA_TAGS_PATH} was not JSON: {e}"))?;
    if tags_has_model(&listed, JUDGE_GPU_MODEL) {
        // A matching NAME is not a matching DEFINITION: an older derivative, or one another tool
        // created, must not survive unseen. Compare the parameters and recreate when they differ.
        let show_url = format!("{base}{OLLAMA_SHOW_PATH}");
        let show_body = serde_json::to_vec(&gpu_judge_show_body())
            .map_err(|e| format!("serialize the {JUDGE_GPU_MODEL} show request: {e}"))?;
        let shown = crate::http::request_timeout(&show_url, "POST", &headers, &show_body, timeout)
            .map_err(|e| format!("POST {OLLAMA_SHOW_PATH}: {e}"))?;
        if shown.status != 200 {
            return Err(format!(
                "POST {OLLAMA_SHOW_PATH} answered HTTP {}: {}",
                shown.status,
                snippet(&shown.body_text())
            ));
        }
        let details: Value = serde_json::from_slice(&shown.body)
            .map_err(|e| format!("POST {OLLAMA_SHOW_PATH} was not JSON: {e}"))?;
        if show_parameters_match(&details) {
            return Ok(false);
        }
    }

    let body = serde_json::to_vec(&gpu_judge_create_body())
        .map_err(|e| format!("serialize the {JUDGE_GPU_MODEL} Modelfile: {e}"))?;
    let create_url = format!("{base}{OLLAMA_CREATE_PATH}");
    let created = crate::http::request_timeout(&create_url, "POST", &headers, &body, timeout)
        .map_err(|e| format!("POST {OLLAMA_CREATE_PATH}: {e}"))?;
    if !(200..300).contains(&created.status) {
        return Err(format!(
            "POST {OLLAMA_CREATE_PATH} answered HTTP {}: {}",
            created.status,
            snippet(&created.body_text())
        ));
    }
    // `stream: false` returns one JSON object. A 2xx carrying an `error` is still a failed create:
    // Ollama reports some failures in-band rather than through the status code.
    if let Ok(reply) = serde_json::from_slice::<Value>(&created.body) {
        if let Some(error) = reply.get("error").and_then(Value::as_str) {
            return Err(format!("POST {OLLAMA_CREATE_PATH} failed: {error}"));
        }
    }
    Ok(true)
}

/// The prefix the sentinel's `judge.runtime` carries when the node reports its gate CONFIGURED
/// with ZERO judges behind it (`judge_outcome` writes it, #411).
///
/// A separate prefix from the `judge unavailable:` one on purpose: "the judge could not be asked"
/// and "there is no judge behind the gate" are different states with different evidence and
/// different fixes, and the vitals row must not tell an operator that writes are HELD by a judge
/// that does not exist.
pub const JUDGE_UNJUDGED_RUNTIME_PREFIX: &str = "judge unjudged: ";

/// The prefix the sentinel's `judge.runtime` carries when the gate is configured but its judge
/// cannot answer (`judge_outcome` writes it). Every reader of the unavailable state keys on this
/// one string, so the writer and the readers cannot drift apart.
pub const JUDGE_UNAVAILABLE_RUNTIME_PREFIX: &str = "judge unavailable: ";

/// What the startup reconciliation must say and do about the memory gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JudgeOutcome {
    /// The node runs a gate. Recall still asks for held (`proposed`) rows: a gate that cannot
    /// judge HOLDS writes, so they must stay visible.
    pub active: bool,
    /// The healthy banner may be emitted. False whenever the judge did not prove it can answer.
    pub banner: bool,
    /// The user-facing notice, if any.
    pub notice: Option<String>,
    /// The sentinel's `judge.runtime`. `None` is the healthy `prepare ok`.
    pub runtime: Option<String>,
    /// Why the judge is unavailable; `None` when it answered or was not consulted.
    pub unavailable: Option<String>,
}

/// The pure reconciliation decision: node report + provisioning result + judge health → what Jack
/// may claim. `health` is consulted only when the node reports the gate ON, so a gate that is off
/// (or unreadable) needs no probe.
#[must_use]
pub fn judge_outcome(
    report: Option<GateReport>,
    asked: bool,
    prepared: Result<(), String>,
    health: JudgeHealth,
) -> JudgeOutcome {
    let prepare_runtime = prepared
        .err()
        .map(|reason| format!("prepare failed: {reason}"));
    match report {
        Some(GateReport::On) => match health {
            JudgeHealth::Ready => JudgeOutcome {
                active: true,
                banner: true,
                notice: None,
                runtime: prepare_runtime,
                unavailable: None,
            },
            JudgeHealth::Unavailable(reason) => JudgeOutcome {
                active: true,
                banner: false,
                notice: Some(format!(
                    "Jack: the SAGE node's memory judge is UNAVAILABLE ({reason}). The gate \
                     cannot judge, so every memory write is HELD for review and none becomes \
                     recallable until the judge can load. Facts are NOT being judged."
                )),
                runtime: Some(format!("{JUDGE_UNAVAILABLE_RUNTIME_PREFIX}{reason}")),
                unavailable: Some(reason),
            },
        },
        Some(GateReport::Off) if asked => JudgeOutcome {
            active: false,
            banner: false,
            notice: Some(
                "Jack: the SAGE node reports its memory gate is OFF — facts are being stored \
                 WITHOUT judging. Stop the node (`jack sage stop`) and start it again so SAGE \
                 builds the gate from its managed Ollama."
                    .to_string(),
            ),
            runtime: prepare_runtime,
            unavailable: None,
        },
        Some(GateReport::Off) => JudgeOutcome {
            active: false,
            banner: false,
            notice: None,
            runtime: prepare_runtime,
            unavailable: None,
        },
        // #411: the node says its gate is CONFIGURED with ZERO judges behind it. This is NOT the
        // off arm: an operator who asked for the gate is told the writes are being stored
        // UNJUDGED, and the sentinel carries the state so the vitals row can name it instead of
        // SKIPping as "no gate". `active` stays false because the inert gate holds nothing — the
        // pinned v11.26.1 node quorum-committed a write behind one (#368) — so there is no held
        // lane to surface.
        Some(GateReport::Unjudged) if asked => JudgeOutcome {
            active: false,
            banner: false,
            notice: Some(
                "Jack: the SAGE node reports its memory gate is CONFIGURED but has ZERO judges \
                 behind it — nothing can judge, so facts are being stored UNJUDGED (nothing is \
                 held for review either). Stop the node (`jack sage stop`) and start it again so \
                 SAGE attaches its managed judge to the gate."
                    .to_string(),
            ),
            runtime: Some(format!(
                "{JUDGE_UNJUDGED_RUNTIME_PREFIX}the node reports memory_gate.enabled with zero \
                 judges behind it"
            )),
            unavailable: None,
        },
        // An install that did NOT ask for the gate keeps the #368 reading: a fleet-pin gate with
        // no judge is inert, so it is reported quietly rather than as a fault.
        Some(GateReport::Unjudged) => JudgeOutcome {
            active: false,
            banner: false,
            notice: None,
            runtime: prepare_runtime,
            unavailable: None,
        },
        Some(GateReport::Absent) => JudgeOutcome {
            active: false,
            banner: false,
            notice: Some(
                "Jack: the node's /v1/dashboard/health carries no memory_gate block (an older \
                 node build?) — the gate's state is unverified"
                    .to_string(),
            ),
            runtime: prepare_runtime,
            unavailable: None,
        },
        None => JudgeOutcome {
            active: false,
            banner: false,
            notice: Some(
                "Jack: could not read the node's /v1/dashboard/health — the memory gate's state \
                 is unverified"
                    .to_string(),
            ),
            runtime: prepare_runtime,
            unavailable: None,
        },
    }
}

/// What SAGE's own embeddings-status route reports about the managed Ollama runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OllamaStatus {
    /// The managed runtime archive is installed under the SAGE home.
    pub engine_installed: bool,
    /// `ollama serve` answers its live `/api/tags` probe.
    pub running: bool,
    /// This node build can install a managed runtime at all.
    pub install_supported: bool,
}

/// Parse the managed-Ollama fields of SAGE's status body. A field the node does not send reads as
/// `false`, never as a hopeful default.
#[must_use]
pub fn ollama_status(body: &Value) -> OllamaStatus {
    let flag = |name: &str| body.get(name).and_then(Value::as_bool).unwrap_or(false);
    OllamaStatus {
        engine_installed: flag("ollama_engine_installed"),
        running: flag("ollama_running"),
        install_supported: flag("ollama_install_supported"),
    }
}

/// What [`seed_judge_model_store`] found or did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JudgeSeed {
    /// The pinned manifest and every blob it references are already in this install's store.
    Present,
    /// The pinned entry was placed from `source`; `linked` blobs were hardlinked, `copied` copied.
    Seeded {
        /// The source store the entry was placed from.
        source: PathBuf,
        /// Blobs hardlinked into this install's store.
        linked: usize,
        /// Blobs copied into this install's store (the cross-filesystem fallback).
        copied: usize,
    },
    /// No local source store held the pinned manifest.
    NoSource,
    /// A source held the manifest but its blobs were missing, truncated or failed their digest, so
    /// nothing from that source was linked. SAGE's own download remains the fallback.
    Unusable {
        /// The source store that could not be used.
        source: PathBuf,
        /// What failed in that source (missing/truncated blob, digest mismatch).
        reason: String,
    },
}

/// One content-addressed blob a model manifest references.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BlobRef {
    digest: String,
    size: u64,
}

/// How one blob got into the install store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlobAction {
    Kept,
    Linked,
    Copied,
}

/// This install's managed-Ollama model store (`<SAGE_HOME>/ollama-models`).
#[must_use]
pub fn judge_model_store(home: &Path) -> PathBuf {
    home.join(MANAGED_MODEL_DIR)
}

/// Seed the pinned judge model into THIS install's managed-Ollama store before the node's first
/// boot (#522).
///
/// SAGE's `EnsureJudgeModel` runs at node boot and, when the pinned tag is absent from the managed
/// store, starts a network pull. On a fresh install that pull is redundant when any local store
/// already holds the same content-addressed blobs — and it never finishes inside one turn, so a
/// shutdown cancels it and the judge is lost. This places the pinned entry locally first.
///
/// * `Present`: the canonical manifest and every referenced blob (by declared size) are already
///   in this install's store; nothing is read from a source and nothing is written.
/// * Otherwise each `source` is tried in order. The first whose manifest and blobs are all
///   complete AND whose blobs pass their SHA-256 check is used: blobs are written before the
///   manifest (a reader never sees a manifest pointing at a missing blob), and a source blob
///   whose digest does not match its name is never linked or copied.
/// * Hardlink is attempted first (one filesystem, no second 833 MB copy); a cross-filesystem or
///   otherwise refused link falls back to a copy whose size is re-checked.
///
/// Only the pinned `model` entry is written. Source stores are READ ONLY: nothing under them is
/// created, modified or deleted (a hardlink adds a name in the install store, not content).
#[must_use]
pub fn seed_judge_model_store(install_home: &Path, sources: &[PathBuf], model: &str) -> JudgeSeed {
    let store = judge_model_store(install_home);
    if store_entry_complete(&store, model) {
        return JudgeSeed::Present;
    }
    let mut unusable: Option<(PathBuf, String)> = None;
    for source in sources {
        if source == &store {
            continue;
        }
        let Some(manifest) = source_manifest(source, model) else {
            continue;
        };
        match seed_from_source(source, &manifest, &store, model) {
            Ok((linked, copied)) => {
                return JudgeSeed::Seeded {
                    source: source.clone(),
                    linked,
                    copied,
                }
            }
            Err(reason) => unusable = Some((source.clone(), reason)),
        }
    }
    match unusable {
        Some((source, reason)) => JudgeSeed::Unusable { source, reason },
        None => JudgeSeed::NoSource,
    }
}

/// The canonical on-disk manifest path for `model` inside `store`.
fn manifest_path(store: &Path, model: &str) -> Option<PathBuf> {
    let (name, tag) = model.split_once(':')?;
    let (name, tag) = (name.trim(), tag.trim());
    if name.is_empty() || tag.is_empty() {
        return None;
    }
    Some(
        store
            .join(MANIFESTS_DIR)
            .join(DEFAULT_REGISTRY)
            .join(DEFAULT_NAMESPACE)
            .join(name)
            .join(tag),
    )
}

/// The blob file name for a `sha256:<hex>` digest (`sha256-<hex>`).
fn blob_name(digest: &str) -> Option<String> {
    let (algo, hex) = digest.split_once(':')?;
    if algo != "sha256" || hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!("sha256-{hex}"))
}

/// The blob path for a digest inside `store`.
fn blob_path(store: &Path, digest: &str) -> Option<PathBuf> {
    blob_name(digest).map(|name| store.join(BLOBS_DIR).join(name))
}

/// The blobs a manifest references: its config plus every layer.
fn parse_manifest(bytes: &[u8]) -> Result<Vec<BlobRef>, String> {
    let doc: Value =
        serde_json::from_slice(bytes).map_err(|e| format!("manifest is not JSON: {e}"))?;
    let mut refs: Vec<BlobRef> = Vec::new();
    let mut push = |entry: &Value| -> Result<(), String> {
        let digest = entry
            .get("digest")
            .and_then(Value::as_str)
            .ok_or_else(|| "a manifest entry has no digest".to_string())?;
        if blob_name(digest).is_none() {
            return Err(format!("unsupported blob digest {digest}"));
        }
        let size = entry
            .get("size")
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("blob {digest} has no size"))?;
        refs.push(BlobRef {
            digest: digest.to_string(),
            size,
        });
        Ok(())
    };
    if let Some(config) = doc.get("config") {
        push(config)?;
    }
    if let Some(layers) = doc.get("layers").and_then(Value::as_array) {
        for layer in layers {
            push(layer)?;
        }
    }
    if refs.is_empty() {
        return Err("the manifest references no blobs".to_string());
    }
    refs.sort_by(|a, b| a.digest.cmp(&b.digest));
    refs.dedup_by(|a, b| a.digest == b.digest);
    Ok(refs)
}

/// Whether `store` already holds the pinned entry: the canonical manifest parses and every blob it
/// references exists with the declared size.
///
/// The size check is the cheap no-op witness. Blobs are content-addressed and written only after a
/// digest check (below), so re-hashing an 833 MB blob on every start would buy nothing; a
/// same-size corrupt file is still rejected by the digest check the next time the entry is seeded.
fn store_entry_complete(store: &Path, model: &str) -> bool {
    let Some(path) = manifest_path(store, model) else {
        return false;
    };
    let Ok(bytes) = std::fs::read(&path) else {
        return false;
    };
    let Ok(refs) = parse_manifest(&bytes) else {
        return false;
    };
    refs.iter().all(|blob| {
        blob_path(store, &blob.digest)
            .and_then(|path| std::fs::metadata(path).ok())
            .is_some_and(|meta| meta.is_file() && meta.len() == blob.size)
    })
}

/// Find a manifest under `dir` whose path ends with `suffix` (`<name>/<tag>`).
fn find_manifest(dir: &Path, suffix: &Path, depth: usize) -> Option<PathBuf> {
    if depth > MANIFEST_SCAN_DEPTH {
        return None;
    }
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_manifest(&path, suffix, depth + 1) {
                return Some(found);
            }
        } else if path.ends_with(suffix) {
            return Some(path);
        }
    }
    None
}

/// The pinned model's manifest inside `store`, matched by its `<name>/<tag>` tail.
fn source_manifest(store: &Path, model: &str) -> Option<PathBuf> {
    let (name, tag) = model.split_once(':')?;
    let (name, tag) = (name.trim(), tag.trim());
    if name.is_empty() || tag.is_empty() {
        return None;
    }
    find_manifest(&store.join(MANIFESTS_DIR), &Path::new(name).join(tag), 0)
}

/// Lowercase hex for a digest.
fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// The SHA-256 of a file, streamed (an 833 MB blob must not be read into memory).
fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file =
        std::fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let read = file
            .read(&mut buf)
            .map_err(|e| format!("read {}: {e}", path.display()))?;
        if read == 0 {
            break;
        }
        ctx.update(&buf[..read]);
    }
    Ok(hex_lower(ctx.finish().as_ref()))
}

/// A source blob that exists, has the declared size, and hashes to its digest.
fn verified_source_blob(source: &Path, blob: &BlobRef) -> Result<PathBuf, String> {
    let path = blob_path(source, &blob.digest)
        .ok_or_else(|| format!("unsupported blob digest {}", blob.digest))?;
    let meta =
        std::fs::metadata(&path).map_err(|e| format!("missing blob {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("blob {} is not a regular file", path.display()));
    }
    if meta.len() != blob.size {
        return Err(format!(
            "blob {} is {} bytes, the manifest declares {}",
            path.display(),
            meta.len(),
            blob.size
        ));
    }
    let actual = sha256_file(&path)?;
    let expected = blob
        .digest
        .split_once(':')
        .map(|(_, hex)| hex)
        .unwrap_or_default();
    if !actual.eq_ignore_ascii_case(expected) {
        return Err(format!(
            "blob {} has sha256 {actual}, the manifest declares {expected}",
            path.display()
        ));
    }
    Ok(path)
}

/// Put one verified blob in the install store: kept when already complete, else hardlinked, else
/// copied.
fn place_blob(source: &Path, dest: &Path, blob: &BlobRef) -> Result<BlobAction, String> {
    let src = verified_source_blob(source, blob)?;
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    if let Ok(meta) = std::fs::metadata(dest) {
        if meta.is_file() && meta.len() == blob.size {
            return Ok(BlobAction::Kept);
        }
        // A partial/truncated blob from an interrupted earlier seed: replace it.
        std::fs::remove_file(dest).map_err(|e| format!("remove {}: {e}", dest.display()))?;
    }
    match std::fs::hard_link(&src, dest) {
        Ok(()) => Ok(BlobAction::Linked),
        Err(_) => {
            std::fs::copy(&src, dest)
                .map_err(|e| format!("copy {} -> {}: {e}", src.display(), dest.display()))?;
            let copied = std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
            if copied != blob.size {
                return Err(format!(
                    "copy {} left {copied} of {} bytes",
                    dest.display(),
                    blob.size
                ));
            }
            Ok(BlobAction::Copied)
        }
    }
}

/// Place the pinned entry (blobs, then the manifest last) from one source.
fn seed_from_source(
    source: &Path,
    source_manifest: &Path,
    store: &Path,
    model: &str,
) -> Result<(usize, usize), String> {
    let bytes = std::fs::read(source_manifest)
        .map_err(|e| format!("read {}: {e}", source_manifest.display()))?;
    let refs = parse_manifest(&bytes)?;
    let mut linked = 0usize;
    let mut copied = 0usize;
    for blob in &refs {
        let dest = blob_path(store, &blob.digest)
            .ok_or_else(|| format!("unsupported blob digest {}", blob.digest))?;
        match place_blob(source, &dest, blob)? {
            BlobAction::Kept => {}
            BlobAction::Linked => linked += 1,
            BlobAction::Copied => copied += 1,
        }
    }
    // The manifest goes LAST and atomically, so a reader never sees a tag whose blobs are missing.
    let dest_manifest =
        manifest_path(store, model).ok_or_else(|| format!("{model} is not a name:tag"))?;
    if let Some(parent) = dest_manifest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let mut staging = dest_manifest.clone().into_os_string();
    staging.push(format!(".tmp-{}", std::process::id()));
    let staging = PathBuf::from(staging);
    std::fs::write(&staging, &bytes).map_err(|e| format!("write {}: {e}", staging.display()))?;
    std::fs::rename(&staging, &dest_manifest).map_err(|e| {
        let _ = std::fs::remove_file(&staging);
        format!(
            "rename {} -> {}: {e}",
            staging.display(),
            dest_manifest.display()
        )
    })?;
    Ok((linked, copied))
}

// -------------------------------------------------------------------------------------------
// #524: seeding the pinned managed-Ollama RUNTIME into this install's SAGE home
// -------------------------------------------------------------------------------------------

/// This install's managed-Ollama runtime root (`<SAGE_HOME>/ollama`).
#[must_use]
pub fn managed_engine_root(home: &Path) -> PathBuf {
    home.join(MANAGED_ENGINE_DIR)
}

/// Whether `root` holds a complete managed runtime: the client binary and the runner SAGE spawns.
///
/// This is a layout check, not a version check. A complete install runtime is authoritative — it is
/// what SAGE's own `ollama_engine_installed` reports — so the seeder never replaces it.
#[must_use]
pub fn engine_runtime_complete(root: &Path) -> bool {
    let complete = |rel: &str| {
        std::fs::metadata(root.join(rel)).is_ok_and(|meta| meta.is_file() && meta.len() > 0)
    };
    complete(ENGINE_BIN_REL) && complete(ENGINE_RUNNER_REL)
}

/// The engine version SAGE pins, read from the release URL embedded in its own binary (#524).
///
/// The pin of record is SAGE's (`internal/ollamad/install.go`'s `engineRelease`); Jack must not
/// keep a second copy. `Some("0.31.1")` is the version that binary would install; `None` means the
/// binary records no readable pin, and the caller must NOT seed on a guess.
#[must_use]
pub fn pinned_engine_version(sage_bin_bytes: &[u8]) -> Option<String> {
    let start =
        find_bytes(sage_bin_bytes, ENGINE_RELEASE_URL_PREFIX)? + ENGINE_RELEASE_URL_PREFIX.len();
    let rest = &sage_bin_bytes[start..];
    let end = rest.iter().position(|byte| *byte == b'/')?;
    let version = std::str::from_utf8(&rest[..end]).ok()?;
    is_version_token(version).then(|| version.to_string())
}

/// The version-bearing binary of a runtime carries `version` as a standalone token.
///
/// The Ollama binary embeds its release version as a raw Go string (`0.31.1`). Requiring a
/// standalone token (no adjacent digit or dot) refuses `10.31.1` and `0.31.10`; a binary of another
/// release does not carry the pinned token at all. Nothing is executed: this is a read of the bytes
/// on disk, so a source can be verified without starting an engine.
#[must_use]
pub fn engine_binary_is_version(bin_bytes: &[u8], version: &str) -> bool {
    let needle = version.as_bytes();
    if needle.is_empty() {
        return false;
    }
    let mut from = 0usize;
    while from + needle.len() <= bin_bytes.len() {
        let Some(rel) = find_bytes(&bin_bytes[from..], needle) else {
            return false;
        };
        let at = from + rel;
        let before = at == 0 || !is_version_byte(bin_bytes[at - 1]);
        let after_index = at + needle.len();
        let after = after_index == bin_bytes.len() || !is_version_byte(bin_bytes[after_index]);
        if before && after {
            return true;
        }
        from = at + 1;
    }
    false
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn is_version_byte(byte: u8) -> bool {
    byte.is_ascii_digit() || byte == b'.'
}

fn is_version_token(text: &str) -> bool {
    let mut parts = text.split('.');
    let (Some(major), Some(minor), Some(patch), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    [major, minor, patch]
        .iter()
        .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

/// One local runtime candidate and what the pure selection rule may consider about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineSource {
    /// The candidate runtime root.
    pub path: PathBuf,
    /// `bin/ollama` + `lib/ollama/llama-server` are both present.
    pub complete: bool,
    /// The version-bearing binary carries the SAGE-pinned release version.
    pub carries_version: bool,
}

/// The pure rule's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineSourceChoice {
    /// This candidate has the complete layout at the pinned version.
    Use(PathBuf),
    /// Some candidate was found but none was both complete and the pinned version; the value names
    /// the first refusal and why.
    Unusable {
        /// The first candidate refused.
        source: PathBuf,
        /// Why it was refused.
        reason: String,
    },
    /// No candidate was offered.
    None,
}

/// Decide which local runtime, if any, may be reused (#524). PURE: the caller does the file reads,
/// so the rule is a unit test rather than an assumption about a live filesystem.
///
/// Only a COMPLETE candidate that carries the SAGE-pinned engine version is reused. A complete
/// candidate of another version is refused loudly (never silently preferred), so a stale runtime
/// cannot survive a SAGE pin bump.
#[must_use]
pub fn choose_engine_source(sources: &[EngineSource], expected: &str) -> EngineSourceChoice {
    let mut unusable: Option<(PathBuf, String)> = None;
    for source in sources {
        if source.complete && source.carries_version {
            return EngineSourceChoice::Use(source.path.clone());
        }
        if unusable.is_none() {
            let reason = if source.complete {
                format!(
                    "{} does not carry the pinned engine version {expected}",
                    source.path.display()
                )
            } else {
                format!(
                    "{} has no complete managed-Ollama runtime ({ENGINE_BIN_REL} + \
                     {ENGINE_RUNNER_REL})",
                    source.path.display()
                )
            };
            unusable = Some((source.path.clone(), reason));
        }
    }
    unusable.map_or(EngineSourceChoice::None, |(source, reason)| {
        EngineSourceChoice::Unusable { source, reason }
    })
}

/// What [`seed_managed_ollama_runtime`] found or did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineSeed {
    /// This install already holds a complete runtime; nothing was read or written.
    Present,
    /// The pinned runtime was placed from `source`.
    Seeded {
        /// The source runtime root it was placed from.
        source: PathBuf,
        /// Regular files hardlinked into this install's tree.
        linked: usize,
        /// Regular files copied (the cross-filesystem fallback), digest-verified after writing.
        copied: usize,
        /// Symlinks recreated in this install's tree.
        symlinked: usize,
        /// Bytes of the regular files in the placed tree.
        bytes: u64,
        /// The engine version both trees carry (SAGE's pin).
        version: String,
    },
    /// No local source runtime exists at all.
    NoSource,
    /// A local source exists, but the SAGE binary's engine pin could not be read, so nothing was
    /// reused. The download remains the fallback.
    Unverifiable {
        /// Why the pin could not be established.
        reason: String,
    },
    /// A local source exists but is incomplete or is a different pinned version; it was NOT
    /// reused. The download remains the fallback.
    Unusable {
        /// The refused source.
        source: PathBuf,
        /// Why it was refused.
        reason: String,
    },
}

/// Seed the pinned managed-Ollama runtime into THIS install's SAGE home before the node can ask its
/// `install-ollama` route to download it (#524).
///
/// * `Present` means this install already has `bin/ollama` + `lib/ollama/llama-server`; SAGE's own
///   status will read installed, and nothing is touched.
/// * Otherwise the SAGE binary's own embedded release URL names the pinned version. Every existing
///   source runtime is checked for the complete layout and for that version token in its
///   `bin/ollama`; the first that passes is placed into this install's tree.
/// * Files are hardlinked when the two trees are on one filesystem and copied otherwise; a copy is
///   re-hashed against its source after writing. Symlinks are recreated. Source trees are READ
///   ONLY: a hardlink adds a name here, never content there, and no source file is opened for write.
/// * A source is never this install's own tree, and `OLLAMA_HOME`/`OLLAMA_MODELS` are never
///   repointed (#509).
#[must_use]
pub fn seed_managed_ollama_runtime(
    install_home: &Path,
    sources: &[PathBuf],
    sage_bin: Option<&Path>,
) -> EngineSeed {
    let install_root = managed_engine_root(install_home);
    if engine_runtime_complete(&install_root) {
        return EngineSeed::Present;
    }
    let candidates: Vec<&PathBuf> = sources
        .iter()
        .filter(|source| **source != install_root && source.exists())
        .collect();
    if candidates.is_empty() {
        return EngineSeed::NoSource;
    }
    // Read the pin only once a candidate exists: a complete install is the normal second run, and
    // no local source is the cold install, so neither pays for the SAGE binary read.
    let Some(sage_bin) = sage_bin else {
        return EngineSeed::Unverifiable {
            reason: "the SAGE binary (which carries the engine pin) could not be located"
                .to_string(),
        };
    };
    let bytes = match std::fs::read(sage_bin) {
        Ok(bytes) => bytes,
        Err(error) => {
            return EngineSeed::Unverifiable {
                reason: format!("read {}: {error}", sage_bin.display()),
            }
        }
    };
    let Some(expected) = pinned_engine_version(&bytes) else {
        return EngineSeed::Unverifiable {
            reason: format!(
                "{} carries no readable ollama release pin",
                sage_bin.display()
            ),
        };
    };
    let mut infos: Vec<EngineSource> = Vec::with_capacity(candidates.len());
    for source in candidates {
        let complete = engine_runtime_complete(source);
        let carries_version = complete
            && std::fs::read(source.join(ENGINE_BIN_REL))
                .is_ok_and(|bin| engine_binary_is_version(&bin, &expected));
        infos.push(EngineSource {
            path: source.clone(),
            complete,
            carries_version,
        });
    }
    match choose_engine_source(&infos, &expected) {
        EngineSourceChoice::Use(source) => match place_engine_runtime(&source, &install_root) {
            Ok((linked, copied, symlinked, bytes)) => EngineSeed::Seeded {
                source,
                linked,
                copied,
                symlinked,
                bytes,
                version: expected,
            },
            Err(reason) => EngineSeed::Unusable { source, reason },
        },
        EngineSourceChoice::Unusable { source, reason } => EngineSeed::Unusable { source, reason },
        EngineSourceChoice::None => EngineSeed::NoSource,
    }
}

/// One entry in a runtime tree, relative to its root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EngineEntryKind {
    Dir,
    File,
    Symlink,
}

/// Walk `rel` under `root`, collecting every entry (files, symlinks and directories).
fn collect_engine_entries(
    root: &Path,
    rel: &Path,
    depth: usize,
    out: &mut Vec<(PathBuf, EngineEntryKind)>,
) -> Result<(), String> {
    if depth > ENGINE_TREE_SCAN_DEPTH {
        return Err(format!(
            "runtime tree is deeper than {ENGINE_TREE_SCAN_DEPTH} levels at {}",
            root.join(rel).display()
        ));
    }
    let dir = root.join(rel);
    let mut entries: Vec<std::fs::DirEntry> = std::fs::read_dir(&dir)
        .map_err(|error| format!("read {}: {error}", dir.display()))?
        .flatten()
        .collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let child = rel.join(entry.file_name());
        let file_type = entry
            .file_type()
            .map_err(|error| format!("inspect {}: {error}", entry.path().display()))?;
        if file_type.is_symlink() {
            out.push((child, EngineEntryKind::Symlink));
        } else if file_type.is_dir() {
            out.push((child.clone(), EngineEntryKind::Dir));
            collect_engine_entries(root, &child, depth + 1, out)?;
        } else if file_type.is_file() {
            out.push((child, EngineEntryKind::File));
        }
        // A FIFO/socket/device has no place in a runtime archive and is skipped, never copied.
    }
    Ok(())
}

/// Remove whatever is at `path` (file, symlink or directory), tolerating absence.
fn remove_any(path: &Path) -> Result<(), String> {
    let result = match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("inspect {}: {error}", path.display())),
    };
    result.map_err(|error| format!("remove {}: {error}", path.display()))
}

#[cfg(unix)]
fn create_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn create_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_file(target, link)
}

/// Place one runtime tree under this install's SAGE home, returning `(linked, copied, symlinked,
/// bytes)`. The source tree is only ever read.
fn place_engine_runtime(
    source_root: &Path,
    install_root: &Path,
) -> Result<(usize, usize, usize, u64), String> {
    let mut entries = Vec::new();
    collect_engine_entries(source_root, Path::new(""), 0, &mut entries)?;
    let mut linked = 0usize;
    let mut copied = 0usize;
    let mut symlinked = 0usize;
    let mut bytes = 0u64;
    for (rel, kind) in entries {
        let source = source_root.join(&rel);
        let dest = install_root.join(&rel);
        match kind {
            EngineEntryKind::Dir => {
                std::fs::create_dir_all(&dest)
                    .map_err(|error| format!("create {}: {error}", dest.display()))?;
            }
            EngineEntryKind::Symlink => {
                let target = std::fs::read_link(&source)
                    .map_err(|error| format!("read link {}: {error}", source.display()))?;
                let already = std::fs::symlink_metadata(&dest)
                    .ok()
                    .filter(|meta| meta.file_type().is_symlink())
                    .and_then(|_| std::fs::read_link(&dest).ok())
                    .is_some_and(|existing| existing == target);
                if already {
                    continue;
                }
                remove_any(&dest)?;
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|error| format!("create {}: {error}", parent.display()))?;
                }
                create_symlink(&target, &dest).map_err(|error| {
                    format!(
                        "symlink {} -> {}: {error}",
                        dest.display(),
                        target.display()
                    )
                })?;
                symlinked += 1;
            }
            EngineEntryKind::File => {
                let source_meta = std::fs::metadata(&source)
                    .map_err(|error| format!("stat {}: {error}", source.display()))?;
                bytes += source_meta.len();
                if let Ok(meta) = std::fs::symlink_metadata(&dest) {
                    if !meta.file_type().is_symlink()
                        && meta.is_file()
                        && meta.len() == source_meta.len()
                    {
                        continue;
                    }
                    remove_any(&dest)?;
                }
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|error| format!("create {}: {error}", parent.display()))?;
                }
                match std::fs::hard_link(&source, &dest) {
                    Ok(()) => linked += 1,
                    Err(_) => {
                        std::fs::copy(&source, &dest).map_err(|error| {
                            format!("copy {} -> {}: {error}", source.display(), dest.display())
                        })?;
                        // A copy is the one placement whose bytes travel through user space, so it
                        // is digest-verified against the source (a hardlink is the same inode).
                        let want = sha256_file(&source)?;
                        let got = sha256_file(&dest)?;
                        if !want.eq_ignore_ascii_case(&got) {
                            return Err(format!(
                                "copied {} has sha256 {got}, the source is {want}",
                                dest.display()
                            ));
                        }
                        copied += 1;
                    }
                }
            }
        }
    }
    Ok((linked, copied, symlinked, bytes))
}

/// The managed-Ollama endpoint a status body names, if it names one (#521).
///
/// `start-ollama`'s reply has always carried `url`; a node that also names it on the status route
/// lets the OWNER decide ownership against the endpoint the node itself is talking about, before
/// any start is requested. A body without the field returns `None`, and the caller keeps the #509
/// fallback chain (the sentinel's recorded `judge.url`, then [`DEFAULT_OLLAMA_URL`]), so an older
/// node is unaffected.
#[must_use]
pub fn ollama_status_url(body: &Value) -> Option<&str> {
    body.get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|url| !url.is_empty())
}

/// Whether ANYTHING answers the managed-Ollama endpoint's `/api/tags` route (#521).
///
/// This is the liveness half of the #509 ownership discriminator. "Something answers" is not
/// proof an engine is ours; "nothing answers" **is** proof an absent engine cannot be another
/// instance's, so an isolated install with no pid record may start it. Any complete HTTP answer
/// counts — including a non-2xx from a non-Ollama listener occupying the port — because the
/// question is whether the port is taken, not whether the occupant is healthy. A transport error
/// (no listener, refused connection, timeout) answers `false`.
#[must_use]
pub fn managed_ollama_answers(base_url: &str, timeout: Duration) -> bool {
    let base = base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return false;
    }
    crate::http::request_timeout(
        &format!("{base}{OLLAMA_TAGS_PATH}"),
        "GET",
        &[],
        b"",
        timeout,
    )
    .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    #[test]
    fn the_gate_defaults_on_and_only_an_explicit_off_disables_it() {
        // No env set in the unit-test process is the shipped default; gate_enabled must be true.
        if std::env::var_os(GATE_ENV).is_none() {
            assert!(gate_enabled());
        }
        // The pure switch: explicit falsy words disable, everything else keeps the default on.
        for off in ["0", "off", "false", "no", " OFF "] {
            assert!(!switch_on(off), "{off:?} must disable the gate");
        }
        for on in ["", "1", "on", "true", "yes", "maybe"] {
            assert!(switch_on(on), "{on:?} must keep the gate on");
        }
    }

    /// #448: a default-on switch is not an operator asking for a runtime download. Only an
    /// explicit, non-empty truthy value counts as the ask; unset and empty keep the default but
    /// are NOT explicit, and a falsy value is neither enabled nor requested.
    #[test]
    fn only_an_explicit_switch_counts_as_asking_for_the_gate() {
        assert!(!gate_requested_from(None));
        assert!(!gate_requested_from(Some("")));
        assert!(!gate_requested_from(Some("   ")));
        for on in ["1", "on", "true", "yes", " ON "] {
            assert!(gate_requested_from(Some(on)), "{on:?} is an explicit ask");
        }
        for off in ["0", "off", "false", "no"] {
            assert!(!gate_requested_from(Some(off)), "{off:?} is not an ask");
        }
    }

    /// The verification is a REPORT READ, not a probe: a node that says `enabled: true` is ON, one
    /// that says `false` is OFF, and a body without the block is ABSENT (an old build), never
    /// silently "off".
    #[test]
    fn the_gate_report_distinguishes_on_off_and_absent() {
        assert_eq!(
            gate_report(&json!({ "memory_gate": { "enabled": true } })),
            GateReport::On
        );
        assert_eq!(
            gate_report(&json!({ "memory_gate": { "enabled": false } })),
            GateReport::Off
        );
        assert_eq!(
            gate_report(&json!({ "status": "healthy" })),
            GateReport::Absent
        );
        assert_eq!(
            gate_report(&json!({ "memory_gate": { "judges": 1 } })),
            GateReport::Absent
        );
    }

    /// #368/#411: the pinned v11.26.1 node reports a non-nil `fleet-policy-pin` gate with ZERO
    /// judges even when Jack removed both judge env vars for `JACK_SAGE_MEMORY_GATE=off`. The node
    /// then reports `enabled: true, judges: 0`, which `gate_report` reads as `Unjudged` — NOT
    /// `Off`: the node says the gate is BUILT and Jack says it has no judge (#411), so the judge
    /// probe, the sentinel and the vitals rows can name that state instead of taking the "no gate"
    /// path. A report with NO `judges` field (an older node) keeps the previous `On` reading,
    /// because it cannot prove zero.
    #[test]
    fn a_gate_with_zero_judges_is_unjudged_not_off() {
        assert_eq!(
            gate_report(&json!({
                "memory_gate": {
                    "enabled": true,
                    "judges": 0,
                    "evidence_judges": 0
                }
            })),
            GateReport::Unjudged,
            "a configured gate with no judge behind it is UNJUDGED, never OFF"
        );
        // Control: a report carrying no count keeps the On reading.
        assert_eq!(
            gate_report(&json!({ "memory_gate": { "enabled": true } })),
            GateReport::On
        );
        // Control: a gate WITH a judge stays On, so the zero-judge rule is not "always unjudged".
        assert_eq!(
            gate_report(&json!({
                "memory_gate": { "enabled": true, "judges": 1, "evidence_judges": 0 }
            })),
            GateReport::On
        );
    }

    /// #411: an ASKED-FOR gate with zero judges is loud — the operator is told the writes are
    /// stored UNJUDGED — and the sentinel carries a separate runtime prefix so the vitals row can
    /// name the state rather than mistake it for a gate that is off or a judge that is down.
    #[test]
    fn an_asked_for_zero_judge_gate_is_reported_as_unjudged_and_not_as_held() {
        let outcome = judge_outcome(Some(GateReport::Unjudged), true, Ok(()), JudgeHealth::Ready);
        assert!(
            !outcome.active,
            "the inert zero-judge gate holds nothing (#368), so no held lane is surfaced"
        );
        assert!(
            !outcome.banner,
            "no judge will answer, so no gate-ON banner may be printed"
        );
        let notice = outcome.notice.expect("an unjudged gate must be loud");
        assert!(
            notice.contains("ZERO judges"),
            "the notice must name the defect: {notice}"
        );
        assert!(
            notice.contains("UNJUDGED"),
            "writes are stored unjudged: {notice}"
        );
        assert!(
            !notice.contains("HELD for review"),
            "nothing is held behind a zero-judge gate (#368): {notice}"
        );
        let runtime = outcome.runtime.expect("the sentinel must carry the state");
        assert!(
            runtime.starts_with(JUDGE_UNJUDGED_RUNTIME_PREFIX),
            "unjudged has its own prefix, distinct from `judge unavailable: `: {runtime}"
        );
        assert!(
            !runtime.starts_with("judge unavailable: "),
            "a zero-judge gate is not an unavailable judge: {runtime}"
        );
        assert!(
            outcome.unavailable.is_none(),
            "no judge was asked, so there is no unavailable reason"
        );
    }

    /// #411: an install that did NOT ask for the gate keeps the #368 reading — a fleet-pin gate
    /// with no judge is inert and reported quietly, with no notice and no banner.
    #[test]
    fn an_unasked_zero_judge_gate_stays_quiet() {
        let outcome = judge_outcome(
            Some(GateReport::Unjudged),
            false,
            Ok(()),
            JudgeHealth::Ready,
        );
        assert!(!outcome.active);
        assert!(!outcome.banner);
        assert_eq!(outcome.notice, None);
        assert_eq!(outcome.runtime, None, "None is the sentinel's `prepare ok`");
        assert_eq!(outcome.unavailable, None);
    }

    /// A full CEREBRUM-shaped report also carries `judge_version`; the witness is still `enabled`.
    #[test]
    fn the_full_gate_report_still_reads_enabled() {
        assert_eq!(
            gate_report(&json!({
                "memory_gate": {
                    "enabled": true,
                    "judge_version": "local:abc123",
                    "judges": 1,
                    "include_domains": []
                }
            })),
            GateReport::On
        );
    }

    /// The node's status route is the source of truth for runtime readiness; a missing field is
    /// false, never true.
    #[test]
    fn the_ollama_status_reads_only_the_nodes_own_flags() {
        let status = ollama_status(&json!({
            "ollama_engine_installed": true,
            "ollama_running": true,
            "ollama_install_supported": true
        }));
        assert_eq!(
            status,
            OllamaStatus {
                engine_installed: true,
                running: true,
                install_supported: true
            }
        );
        let empty = ollama_status(&json!({}));
        assert!(!empty.engine_installed && !empty.running && !empty.install_supported);
    }

    /// #521: "something answers" is a complete HTTP answer, even a non-2xx; "nothing answers" is
    /// a refused connection. The liveness probe is the HTTP half of the ownership discriminator,
    /// so both directions are asserted against real scratch listeners.
    #[test]
    fn the_ownership_liveness_probe_reads_an_answer_not_a_health_verdict() {
        let url = serve_once(http_response("200 OK", r#"{"models":[]}"#));
        assert!(managed_ollama_answers(&url, Duration::from_secs(2)));

        // A non-Ollama occupant still occupies the port: a non-2xx answer is an ANSWER.
        let url = serve_once(http_response("404 Not Found", "{}"));
        assert!(managed_ollama_answers(&url, Duration::from_secs(2)));

        // Nothing listens: bind then drop, so the port is provably free at probe time.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a free port");
        let addr = listener.local_addr().expect("free address");
        drop(listener);
        assert!(!managed_ollama_answers(
            &format!("http://{addr}"),
            Duration::from_millis(500)
        ));
        assert!(!managed_ollama_answers("", Duration::from_millis(50)));
    }

    /// #521: the status route's endpoint is used only when the node names one; a body without it
    /// keeps the #509 fallback chain.
    #[test]
    fn the_status_url_is_read_when_the_node_names_one() {
        assert_eq!(
            ollama_status_url(&json!({ "url": " http://127.0.0.1:11555 " })),
            Some("http://127.0.0.1:11555")
        );
        assert_eq!(ollama_status_url(&json!({ "url": "" })), None);
        assert_eq!(ollama_status_url(&json!({ "ollama_running": true })), None);
    }

    /// The model string is SAGE's own tag, not a label Jack can drift.
    #[test]
    fn the_local_judge_model_is_sages_pinned_tag() {
        assert_eq!(JUDGE_MODEL, "sage-memory-judge:v17b");
        assert_eq!(LOCAL_JUDGE_MODEL_ENV, "SAGE_LOCAL_JUDGE_MODEL");
    }

    /// #448: the node's `enabled: true` is not evidence the judge can load. When the health probe
    /// fails, the state is HELD and the healthy banner must not be emitted — the exact lie the real
    /// install printed.
    #[test]
    fn an_unloadable_judge_is_reported_as_held_and_never_as_gate_on() {
        let outcome = judge_outcome(
            Some(GateReport::On),
            true,
            Ok(()),
            JudgeHealth::Unavailable("HTTP 500: failed to allocate compute pp buffers".to_string()),
        );
        assert!(
            outcome.active,
            "recall must still ask for held rows: the gate is running, it just cannot judge"
        );
        assert!(
            !outcome.banner,
            "the gate-ON banner must NOT be printed when the judge cannot load"
        );
        let notice = outcome.notice.expect("an unavailable judge must be loud");
        assert!(
            notice.contains("HELD"),
            "the notice must say writes are held: {notice}"
        );
        assert!(
            !notice.contains("gate ON"),
            "the unavailable notice must not read as a gate ON: {notice}"
        );
        assert_eq!(
            outcome.runtime.as_deref(),
            Some("judge unavailable: HTTP 500: failed to allocate compute pp buffers"),
            "the sentinel must not record `prepare ok`"
        );
        assert!(outcome.unavailable.is_some());
    }

    /// The good path is unchanged: an answering judge still yields the ON banner and the healthy
    /// `prepare ok` sentinel (runtime `None`).
    #[test]
    fn a_healthy_judge_keeps_the_gate_on_banner_and_prepare_ok() {
        let outcome = judge_outcome(Some(GateReport::On), true, Ok(()), JudgeHealth::Ready);
        assert!(outcome.active);
        assert!(outcome.banner, "a judge that answered is a gate ON");
        assert_eq!(outcome.notice, None);
        assert_eq!(outcome.runtime, None, "None is the sentinel's `prepare ok`");
        assert_eq!(outcome.unavailable, None);
    }

    /// The probe must read the managed judge's own answer, and its negative control — a 2xx body
    /// with no choice — must NOT read as ready.
    #[test]
    fn the_judge_probe_needs_an_answer_not_merely_a_2xx() {
        assert_eq!(
            probe_judge(
                &serve_once(http_response(
                    "200 OK",
                    r#"{"choices":[{"message":{"content":"Y"}}]}"#
                )),
                JUDGE_MODEL,
                Duration::from_secs(5),
            ),
            JudgeHealth::Ready
        );
        match probe_judge(
            &serve_once(http_response(
                "500 Internal Server Error",
                r#"{"error":"failed to allocate compute pp buffers"}"#,
            )),
            JUDGE_MODEL,
            Duration::from_secs(5),
        ) {
            JudgeHealth::Unavailable(reason) => {
                assert!(
                    reason.contains("500"),
                    "the reason names the status: {reason}"
                );
                assert!(
                    reason.contains("allocate"),
                    "the node's own error reaches the report: {reason}"
                );
            }
            JudgeHealth::Ready => panic!("a 500 from the judge must never read as ready"),
        }
        assert!(
            matches!(
                probe_judge(
                    &serve_once(http_response("200 OK", r#"{"choices":[]}"#)),
                    JUDGE_MODEL,
                    Duration::from_secs(5)
                ),
                JudgeHealth::Unavailable(_)
            ),
            "a 2xx with no choice is not an answer"
        );
    }

    /// #607: a one-token call whose budget went to a reasoning token comes back with a choice and
    /// NO content, so a verdict-less 2xx must not read as a healthy judge. Measured against the
    /// managed judge: the same body answers `Y`/`N` with `reasoning_effort: "none"` and answers a
    /// reasoning token (empty `content`, `finish_reason: "length"`) without it — so this is the
    /// exact shape a missing/ignored off-switch produces, not a hypothetical.
    #[test]
    fn a_judge_that_answers_without_a_verdict_is_not_ready() {
        // The measured no-verdict shapes: content empty (the budget spent reasoning) and content
        // that is not in SAGE's label alphabet (`Y`/`N`).
        for body in [
            r#"{"choices":[{"message":{"content":""},"finish_reason":"length"}]}"#,
            r#"{"choices":[{"message":{"reasoning":"Thinking"},"finish_reason":"length"}]}"#,
            r#"{"choices":[{"message":{"content":"Thinking"}}]}"#,
        ] {
            match probe_judge(
                &serve_once(http_response("200 OK", body)),
                JUDGE_MODEL,
                Duration::from_secs(5),
            ) {
                JudgeHealth::Unavailable(reason) => assert!(
                    reason.contains("verdict") || reason.contains("content"),
                    "the reason must name what was missing: {reason}"
                ),
                JudgeHealth::Ready => {
                    panic!("a 2xx carrying no Y/N verdict must never read as ready: {body}")
                }
            }
        }
        // The positive control: a real verdict in either label still reads as ready, so the check
        // rejects the absence of a verdict and not the judge's answer.
        for verdict in ["Y", "N"] {
            let body = format!(r#"{{"choices":[{{"message":{{"content":"{verdict}"}}}}]}}"#);
            assert_eq!(
                probe_judge(
                    &serve_once(http_response("200 OK", &body)),
                    JUDGE_MODEL,
                    Duration::from_secs(5)
                ),
                JudgeHealth::Ready,
                "a {verdict} verdict is an answer"
            );
        }
    }

    /// #798 item 4: the probability is read from `logprobs` and is symmetric between the letters,
    /// so the two bars are applied to the same quantity rather than to whichever letter happened
    /// to come first.
    #[test]
    fn the_verdict_probability_reads_logprobs_both_ways() {
        // The measured shape from the managed judge: `N` accepted at lp -0.21, `Y` at -1.68.
        // The answer is N and the probability of yes is therefore the SMALLER one (~0.19).
        let no_answer = serde_json::json!({
            "choices": [{
                "message": { "content": "N" },
                "logprobs": { "content": [{ "token": "N", "logprob": -0.21, "top_logprobs": [
                    { "token": "N", "logprob": -0.21 },
                    { "token": "Y", "logprob": -1.677 },
                ]}]}
            }]
        });
        let p = verdict_probability(&no_answer).expect("a measured reply has a probability");
        assert!(
            (p - 0.1875).abs() < 0.005,
            "p_yes should be about 0.19 (the complement of the accepted N), got {p}"
        );

        // The same alternatives with the letters swapped must give the complement, so the reading
        // cannot depend on position.
        let swapped = serde_json::json!({
            "choices": [{
                "message": { "content": "N" },
                "logprobs": { "content": [{ "token": "N", "logprob": -0.21, "top_logprobs": [
                    { "token": "Y", "logprob": -0.21 },
                    { "token": "N", "logprob": -1.677 },
                ]}]}
            }]
        });
        let q = verdict_probability(&swapped).expect("order does not matter");
        assert!(
            (p + q - 1.0).abs() < 1e-9,
            "p={p} and q={q} must be complements"
        );

        // A confident Y is well past the accept bar; a confident N is under the reject bar.
        let strong = |yes: f64, no: f64| {
            serde_json::json!({"choices": [{ "logprobs": { "content": [{
            "token": "Y", "top_logprobs": [
                { "token": "Y", "logprob": yes }, { "token": "N", "logprob": no },
            ]}]}}]})
        };
        assert!(verdict_probability(&strong(-0.01, -5.0)).unwrap() > 0.99);
        assert!(verdict_probability(&strong(-5.0, -0.01)).unwrap() < 0.01);
    }

    /// #798 item 4: a reply with no readable verdict is not judged, and NOT read as a confident
    /// answer — that is what keeps the row held instead of settling it on a guess.
    #[test]
    fn a_reply_without_a_verdict_score_is_unjudged() {
        for body in [
            // No logprobs at all: the letter alone carries no probability.
            r#"{"choices":[{"message":{"content":"Y"}}]}"#,
            // Logprobs, but only one letter present — no ratio to take.
            r#"{"choices":[{"logprobs":{"content":[{"token":"Y","top_logprobs":[{"token":"Y","logprob":-0.1}]}]}}]}"#,
            // A token outside the alphabet.
            r#"{"choices":[{"logprobs":{"content":[{"token":"Maybe","top_logprobs":[{"token":"Maybe","logprob":-0.1},{"token":"Y","logprob":-1.0}]}]}}]}"#,
            // A 2xx with no choices at all.
            r#"{"choices":[]}"#,
        ] {
            let value: Value = serde_json::from_str(body).expect("the fixture is JSON");
            assert_eq!(verdict_probability(&value), None, "{body}");
        }
        // Token CASE is not a mismatch: the alphabet is trimmed and case-folded like SAGE's.
        let upper = serde_json::json!({"choices": [{"logprobs": {"content": [{
        "token": "Y", "top_logprobs": [
            { "token": "y", "logprob": -0.1 }, { "token": "n", "logprob": -2.0 },
        ]}]}}]});
        assert!(verdict_probability(&upper).unwrap() > 0.5);
    }

    /// #798 item 4, over the wire: a judge that answers is SCORED, a judge that is not there is
    /// UNJUDGED, and the request carries the `logprobs` the probability needs — asserted on the
    /// body the stub actually received, not assumed.
    #[test]
    fn a_scored_answer_is_read_and_a_dead_judge_is_unjudged() {
        let body = r#"{"choices":[{"message":{"content":"Y"},"logprobs":{"content":[{"token":"Y","logprob":-0.01,"top_logprobs":[{"token":"Y","logprob":-0.01},{"token":"N","logprob":-4.6}]}]}}]}"#;
        let (base, seen) = serve_many(vec![http_response("200 OK", body)]);
        let answer =
            ask_judge_probability(&base, JUDGE_MODEL, "is it lasting?", Duration::from_secs(5));
        match answer {
            RejudgeAnswer::Scored(p) => assert!(p > 0.98, "a strong Y scores high: {p}"),
            other => panic!("a real verdict must be scored, got {other:?}"),
        }
        let request = seen.lock().expect("the stub recorded a request").join("\n");
        assert!(
            request.contains("logprobs"),
            "the probability must be requested: {request}"
        );
        assert!(
            request.contains("is it lasting?"),
            "the prompt is forwarded: {request}"
        );
        assert!(
            request.contains(JUDGE_MODEL),
            "the pinned model is used: {request}"
        );

        // Nothing listening: the row stays held with a reason, and settlement never guesses.
        let closed = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a free port");
            let addr = listener.local_addr().expect("address");
            drop(listener);
            format!("http://{addr}")
        };
        match ask_judge_probability(&closed, JUDGE_MODEL, "x", Duration::from_secs(2)) {
            RejudgeAnswer::Unjudged(why) => assert!(why.contains("unreachable"), "{why}"),
            other => panic!("a dead judge must be unjudged, got {other:?}"),
        }

        // A 2xx with no verdict is unjudged too, rather than scored at a default.
        let (base, _) = serve_many(vec![http_response("200 OK", r#"{"choices":[]}"#)]);
        assert!(matches!(
            ask_judge_probability(&base, JUDGE_MODEL, "x", Duration::from_secs(5)),
            RejudgeAnswer::Unjudged(_)
        ));
    }

    /// #798 item 4: a judge that accepts the connection and then hangs is a TIMEOUT, not a hang —
    /// the sweep's own deadline applies, and the row stays held.
    #[test]
    fn a_hanging_judge_times_out_and_stays_unjudged() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a holding stub");
        let addr = listener.local_addr().expect("address");
        // Accept the connection and never answer it.
        std::thread::spawn(move || {
            let held = listener.accept();
            std::thread::sleep(Duration::from_secs(30));
            drop(held);
        });
        let started = std::time::Instant::now();
        match ask_judge_probability(
            &format!("http://{addr}"),
            JUDGE_MODEL,
            "x",
            Duration::from_millis(400),
        ) {
            RejudgeAnswer::Unjudged(why) => assert!(why.contains("unreachable"), "{why}"),
            other => panic!("a hanging judge must be unjudged, got {other:?}"),
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the call's own deadline bounds it, took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn the_warm_up_asks_for_the_effective_tag_and_reports_the_load() {
        let (url, seen) = serve_many(vec![http_response(
            "200 OK",
            r#"{"choices":[{"message":{"content":"Y"}}]}"#,
        )]);
        match warm_judge(&url, JUDGE_GPU_MODEL, Duration::from_secs(5)) {
            JudgeWarm::Warmed(_) => {}
            other => panic!("an answering judge must read as warmed, got {other:?}"),
        }
        let requests = seen.lock().expect("request log").clone();
        let body: Value = serde_json::from_str(
            requests
                .first()
                .and_then(|request| request.split_once("\r\n\r\n").map(|(_, body)| body))
                .expect("the warm-up carries a body"),
        )
        .expect("request JSON");
        assert_eq!(
            body.get("model").and_then(Value::as_str),
            Some(JUDGE_GPU_MODEL),
            "the warm-up must carry the derived tag, not the stock one: {body}"
        );
        assert_eq!(
            body.get("messages")
                .and_then(Value::as_array)
                .and_then(|messages| messages.first())
                .and_then(|message| message.get("content"))
                .and_then(Value::as_str),
            Some(JUDGE_WARM_PROMPT),
            "the warm-up prompt is Jack's tiny one: {body}"
        );
        assert_eq!(
            body.get("max_tokens").and_then(Value::as_u64),
            Some(1),
            "the warm-up asks for one token, like the health probe: {body}"
        );
        let line = judge_warm_line(
            JUDGE_GPU_MODEL,
            &JudgeWarm::Warmed(Duration::from_millis(62_000)),
        );
        assert!(
            line.contains("warmed in 62000 ms"),
            "the normal line names the measured load: {line}"
        );
    }

    /// #525: a call that does not arrive inside the bound is "still loading", not a broken judge.
    #[test]
    fn a_held_warm_up_is_reported_as_still_loading() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a holding stub");
        let addr = listener.local_addr().expect("stub address");
        std::thread::spawn(move || {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            use std::io::Read as _;
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf);
            std::thread::sleep(Duration::from_millis(300));
        });
        let outcome = warm_judge(
            &format!("http://{addr}"),
            JUDGE_GPU_MODEL,
            Duration::from_millis(100),
        );
        match &outcome {
            JudgeWarm::TimedOut(_) => {}
            other => panic!("a held request must read as still loading, got {other:?}"),
        }
        let line = judge_warm_line(JUDGE_GPU_MODEL, &outcome);
        assert!(
            line.contains("still loading") && line.contains("first judged write may be slow"),
            "the operator must be told the first call may be slow: {line}"
        );
    }

    /// #525: a non-2xx (the runner's own allocation error) is a warm FAILURE — never dressed up as
    /// a loaded model — and the line names it so "broken" is distinguishable from "slow".
    #[test]
    fn a_failed_warm_up_is_named_and_is_not_a_loaded_model() {
        let outcome = warm_judge(
            &serve_once(http_response(
                "500 Internal Server Error",
                r#"{"error":"failed to allocate compute pp buffers"}"#,
            )),
            JUDGE_GPU_MODEL,
            Duration::from_secs(5),
        );
        match &outcome {
            JudgeWarm::Failed(reason) => {
                assert!(
                    reason.contains("500"),
                    "the line names the status: {reason}"
                );
                assert!(
                    reason.contains("allocate"),
                    "the node's own error reaches the line: {reason}"
                );
            }
            other => panic!("a 500 must never read as warmed, got {other:?}"),
        }
        let line = judge_warm_line(JUDGE_GPU_MODEL, &outcome);
        assert!(
            line.contains("warm-up failed") && line.contains("may be HELD"),
            "a broken warm-up is named: {line}"
        );
    }

    /// #798: a judge answering inside the gate's budget is quiet, one near the deadline is not, and
    /// the line names BOTH figures — `73 s` alone would say nothing about lateness.
    #[test]
    fn a_judge_near_the_gate_deadline_is_reported_with_both_figures() {
        let deadline = JUDGE_GATE_DEADLINE;
        // Warm: no line at all, so the healthy transcript gains nothing.
        assert_eq!(
            judge_latency_line(Duration::from_millis(1200), deadline, "m"),
            None
        );

        // Just inside the threshold is still quiet; at it and beyond, the line appears.
        assert_eq!(
            judge_latency_line(Duration::from_secs(20), deadline, "m"),
            None
        );
        let line = judge_latency_line(Duration::from_secs(21), deadline, "m")
            .expect("at 70 % of the budget the warning must fire");
        assert!(
            line.contains("21 s"),
            "the measured round-trip is named: {line}"
        );
        assert!(
            line.contains("30 s"),
            "the deadline it races is named: {line}"
        );
        assert!(line.contains("70%"), "how close it is, is named: {line}");
        assert!(line.contains("be held"), "the consequence is named: {line}");
        assert!(line.contains('m'), "the model is named: {line}");

        // A zero deadline cannot be a ratio of anything.
        assert_eq!(
            judge_latency_line(Duration::from_secs(5), Duration::ZERO, "m"),
            None
        );
    }

    /// #798: the probe that keeps the round-trip measures the SAME call the health probe makes, so
    /// a slow-but-answering judge is distinguishably slow rather than merely `Ready`.
    #[test]
    fn a_timed_probe_keeps_the_round_trip_it_measured() {
        let url = serve_once(http_response(
            "200 OK",
            r#"{"choices":[{"message":{"content":"Y"}}]}"#,
        ));
        let call = probe_judge_timed(&url, JUDGE_GPU_MODEL, Duration::from_secs(5));
        assert_eq!(call.health, JudgeHealth::Ready);
        assert!(
            call.elapsed <= Duration::from_secs(5),
            "the measurement is the real round-trip: {:?}",
            call.elapsed
        );
    }

    /// #798: a ping that answers at resident speed is quiet; one that had to RELOAD is a warning,
    /// because it means the keeper keeps losing the race with the unload it exists to prevent.
    #[test]
    fn a_keep_ping_is_silent_unless_the_model_had_to_reload() {
        let url = serve_once(http_response(
            "200 OK",
            r#"{"choices":[{"message":{"content":"Y"}}]}"#,
        ));
        let outcome = keep_judge(&url, JUDGE_GPU_MODEL, Duration::from_secs(5));
        match outcome {
            JudgeKeep::Resident(elapsed) => assert!(
                elapsed < JUDGE_RESIDENT_CEILING,
                "a stub answering at once is resident, not a reload: {elapsed:?}"
            ),
            other => panic!("a fast answer must read as resident, got {other:?}"),
        }
        // The healthy case is silent: the keeper would otherwise write a line every ten minutes.
        assert_eq!(judge_keep_line(JUDGE_GPU_MODEL, &outcome), None);

        // The threshold itself: just under is resident, at/over is a reload.
        let fast = JudgeKeep::Resident(JUDGE_RESIDENT_CEILING - Duration::from_millis(1));
        assert_eq!(judge_keep_line(JUDGE_GPU_MODEL, &fast), None);
        let slow = JudgeKeep::Reloaded(JUDGE_RESIDENT_CEILING);
        let line = judge_keep_line(JUDGE_GPU_MODEL, &slow).expect("a reload is reported");
        assert!(line.contains("RELOAD"), "the reload is named: {line}");
        assert!(line.contains(JUDGE_GPU_MODEL), "the model is named: {line}");
        assert!(
            line.contains("cold load"),
            "the consequence is named: {line}"
        );
    }

    /// #798: a held or failed ping is reported too — silence would read as a healthy keeper while
    /// the judge is wedged.
    #[test]
    fn a_held_or_failed_keep_ping_is_reported() {
        for outcome in [
            JudgeKeep::TimedOut(Duration::from_secs(120)),
            JudgeKeep::Failed("HTTP 500".to_string()),
        ] {
            assert!(
                judge_keep_line(JUDGE_GPU_MODEL, &outcome).is_some(),
                "{outcome:?} must not be silent"
            );
        }
    }

    /// #798: the keep pace must stay INSIDE the keep-alive, or the keeper fires at the very edge of
    /// the window it is meant to guard.
    ///
    /// The value is now `-1` (never unload, #798's residency half), so the window is unbounded and
    /// the "inside" claim is trivially true. The pace is still bounded on purpose: an unlimited
    /// window is a reason to ping LESS often, not a licence to stop, because a ping is also the only
    /// per-interval evidence the model is there at all. The 10-minute pace therefore survives the
    /// keep-alive going infinite, and this pins that the two agree either way.
    #[test]
    fn the_keep_pace_is_inside_the_keep_alive() {
        // `-1` is the runtime's word for "infinite" (#798); anything else is a Go duration whose
        // only unit here is minutes, so the suffix is asserted rather than parsed generically.
        if OLLAMA_KEEP_ALIVE != "-1" {
            let minutes: u64 = OLLAMA_KEEP_ALIVE
                .strip_suffix('m')
                .expect("the keep-alive is minutes, or -1 for infinite")
                .parse()
                .expect("the keep-alive is a number of minutes");
            let keep_alive = Duration::from_secs(minutes * 60);
            assert!(
                JUDGE_KEEP_RESIDENT_INTERVAL < keep_alive,
                "a {JUDGE_KEEP_RESIDENT_INTERVAL:?} pace cannot guard a {keep_alive:?} window"
            );
            // With room to spare, not merely under it.
            assert!(
                JUDGE_KEEP_RESIDENT_INTERVAL * 2 <= keep_alive,
                "the pace must be at most half the window"
            );
        }
        // True under either encoding: a keeper never sleeps longer than it takes the runtime to
        // release an idle model, so `-1` costs nothing in staleness.
        assert!(
            JUDGE_KEEP_RESIDENT_INTERVAL <= Duration::from_secs(30 * 60),
            "even the old 30m window was wider than this pace"
        );
    }

    /// #452/#474/#505: an ADOPTED engine's own environment is the cheapest authoritative backend
    /// witness, compared against the PLANNED library. A GPU engine under a GPU plan is the plan
    /// (#505 — the Mismatch arm must not drag it back to the CPU); a CPU engine under a GPU plan,
    /// or the reverse, is a real mismatch. The #474 cost knobs are checked in every arm.
    #[test]
    fn an_adopted_engines_environment_names_its_runner_library_and_cost_knobs() {
        let cpu = b"PATH=/bin\0OLLAMA_HOST=127.0.0.1:11434\0OLLAMA_LLM_LIBRARY=cpu\0OLLAMA_KEEP_ALIVE=-1\0LLAMA_ARG_THREADS=4\0";
        assert_eq!(
            adopted_backend_from_environ(cpu, Some(OLLAMA_CPU_LIBRARY)),
            AdoptedBackend::MatchesPlan
        );
        // #505: the plan placed the judge on the GPU, and the adopted engine is the GPU runner.
        // That IS the plan; restarting it towards the CPU would fight the ruling.
        let gpu = b"PATH=/bin\0OLLAMA_HOST=127.0.0.1:11434\0OLLAMA_LLM_LIBRARY=cuda_v12\0OLLAMA_KEEP_ALIVE=-1\0LLAMA_ARG_THREADS=4\0";
        assert_eq!(
            adopted_backend_from_environ(gpu, Some("cuda_v12")),
            AdoptedBackend::MatchesPlan
        );
        // The fit calculation placed the judge on the CPU (it does not fit), so the GPU engine is
        // the defect #452 named: it must be restarted towards the planned backend.
        assert_eq!(
            adopted_backend_from_environ(gpu, Some(OLLAMA_CPU_LIBRARY)),
            AdoptedBackend::Mismatch
        );
        // THE #452 DEFECT on a CPU plan: an engine orphaned from a boot without the pin.
        let unpinned = b"PATH=/bin\0OLLAMA_HOST=127.0.0.1:11434\0";
        assert_eq!(
            adopted_backend_from_environ(unpinned, Some(OLLAMA_CPU_LIBRARY)),
            AdoptedBackend::Mismatch
        );
        // An unprobeable inventory plans no library: the engine's own choice stands, because
        // there is no fit calculation to contradict it.
        assert_eq!(
            adopted_backend_from_environ(gpu, None),
            AdoptedBackend::MatchesPlan
        );
        // THE #474 DEFECT: the library alone is not the plan — the engine keeps Ollama's 5m
        // default and every core. Each missing/different cost knob is a mismatch.
        let old_keep_alive = b"OLLAMA_HOST=127.0.0.1:11434\0OLLAMA_LLM_LIBRARY=cpu\0OLLAMA_KEEP_ALIVE=5m\0LLAMA_ARG_THREADS=4\0";
        assert_eq!(
            adopted_backend_from_environ(old_keep_alive, Some(OLLAMA_CPU_LIBRARY)),
            AdoptedBackend::Mismatch
        );
        let no_threads =
            b"OLLAMA_HOST=127.0.0.1:11434\0OLLAMA_LLM_LIBRARY=cpu\0OLLAMA_KEEP_ALIVE=-1\0";
        assert_eq!(
            adopted_backend_from_environ(no_threads, Some(OLLAMA_CPU_LIBRARY)),
            AdoptedBackend::Mismatch
        );
        // Not an engine SAGE launched (a recycled pid): never signal on a guess.
        let foreign = b"PATH=/bin\0OLLAMA_LLM_LIBRARY=cpu\0";
        assert_eq!(
            adopted_backend_from_environ(foreign, Some(OLLAMA_CPU_LIBRARY)),
            AdoptedBackend::Unknown
        );
        // BSD `ps -E` separates the same variables with whitespace, not NULs.
        let bsd = b"ollama serve OLLAMA_HOST=127.0.0.1:11434 OLLAMA_LLM_LIBRARY=cpu OLLAMA_KEEP_ALIVE=-1 LLAMA_ARG_THREADS=4\n";
        assert_eq!(
            adopted_backend_from_environ(bsd, Some(OLLAMA_CPU_LIBRARY)),
            AdoptedBackend::MatchesPlan
        );
    }

    /// #505: the derived tag is a PRODUCT definition — source, explicit offload, context — and the
    /// wire body is the same definition in the shape the bundled Ollama client sends.
    #[test]
    fn the_gpu_judge_definition_names_the_stock_source_and_explicit_parameters() {
        assert_ne!(
            JUDGE_GPU_MODEL, JUDGE_MODEL,
            "the derivative must not shadow SAGE's stock tag"
        );
        assert_eq!(
            gpu_judge_modelfile(),
            "FROM sage-memory-judge:v17b\nPARAMETER num_gpu 99\nPARAMETER num_ctx 4096\n\
             PARAMETER use_mmap true\n"
        );
        assert_eq!(
            gpu_judge_create_body(),
            json!({
                "model": "sage-memory-judge:v17b-gpu",
                "from": "sage-memory-judge:v17b",
                "parameters": { "num_gpu": 99, "num_ctx": 4096, "use_mmap": true },
                "stream": false,
            })
        );
        assert_eq!(JUDGE_GPU_LAYERS, 99);
        assert_eq!(JUDGE_GPU_NUM_CTX, 4096);
    }

    /// #527: the parameter the pinned runtime reads. A tag with the same `num_gpu`/`num_ctx` but
    /// no `use_mmap` still launches `--no-mmap`, so it is NOT the current definition.
    #[test]
    fn a_gpu_judge_tag_without_use_mmap_is_not_the_current_definition() {
        assert!(show_parameters_match(&json!({
            "parameters": "num_gpu 99\nnum_ctx 4096\nuse_mmap true\n"
        })));
        assert!(!show_parameters_match(&json!({
            "parameters": "num_gpu 99\nnum_ctx 4096\n"
        })));
        assert!(!show_parameters_match(&json!({
            "parameters": "num_gpu 99\nnum_ctx 4096\nuse_mmap false\n"
        })));
        // A newer body may report the parameters as an object; a JSON bool reads as "true".
        assert!(show_parameters_match(&json!({
            "parameters": { "num_gpu": 99, "num_ctx": 4096, "use_mmap": true }
        })));
        assert!(!show_parameters_match(&json!({
            "parameters": { "num_gpu": 99, "num_ctx": 4096, "use_mmap": false }
        })));
    }

    #[test]
    fn only_the_derived_tag_reads_back_as_derived() {
        assert_eq!(JudgeModel::from_name(JUDGE_GPU_MODEL), JudgeModel::Derived);
        assert_eq!(
            JudgeModel::from_name(" sage-memory-judge:v17b-gpu "),
            JudgeModel::Derived
        );
        assert_eq!(JudgeModel::from_name(JUDGE_MODEL), JudgeModel::Stock);
        assert_eq!(JudgeModel::from_name("something-else"), JudgeModel::Stock);
        assert_eq!(JudgeModel::from_name(""), JudgeModel::Stock);
    }

    fn gpu_device(index: u32, total_mib: u64, free_mib: u64) -> crate::placement::GpuDevice {
        crate::placement::GpuDevice {
            index,
            name: format!("test-gpu-{index}"),
            backend: crate::placement::Backend::Cuda,
            total_mib,
            free_mib,
            compute: Some((5, 0)),
        }
    }

    fn judge_plan(
        devices: &[crate::placement::GpuDevice],
        inventory: crate::placement::Inventory,
    ) -> crate::placement::Plan {
        crate::placement::plan(
            &[crate::placement::ModelKind::Judge.request()],
            devices,
            inventory,
            &crate::placement::Overrides::none(),
        )
    }

    /// #505: a GPU fit derives the explicit-offload tag; a CPU fit and an unprobeable inventory
    /// keep SAGE's stock tag, each with the reason that made it so.
    #[test]
    fn the_judge_model_follows_the_placement_fit() {
        let gpu = judge_plan(
            &[gpu_device(0, 2048, 2048)],
            crate::placement::Inventory::Probed,
        );
        let choice = judge_model_choice(&gpu);
        assert_eq!(choice.model, JudgeModel::Derived);
        assert_eq!(choice.name(), JUDGE_GPU_MODEL);
        assert!(
            choice.reason.contains("GPU"),
            "the GPU reason must name the placement: {}",
            choice.reason
        );

        // 942 MiB of judge does not fit a 512 MiB card.
        let cpu = judge_plan(
            &[gpu_device(0, 512, 512)],
            crate::placement::Inventory::Probed,
        );
        let choice = judge_model_choice(&cpu);
        assert_eq!(choice.model, JudgeModel::Stock);
        assert_eq!(choice.name(), JUDGE_MODEL);
        assert!(
            choice.reason.contains("off the GPU"),
            "the CPU reason must say why stock won: {}",
            choice.reason
        );

        let unknown = judge_plan(&[], crate::placement::Inventory::Unavailable);
        let choice = judge_model_choice(&unknown);
        assert_eq!(choice.model, JudgeModel::Stock);
        assert!(
            choice.reason.contains("could not be probed"),
            "the unprobeable reason must name the missing inventory: {}",
            choice.reason
        );
    }

    #[test]
    fn an_operator_gpu_override_also_derives_the_tag() {
        let plan = crate::placement::plan(
            &[crate::placement::ModelKind::Judge.request()],
            &[gpu_device(0, 512, 512)],
            crate::placement::Inventory::Probed,
            &crate::placement::Overrides::none().set(
                crate::placement::ModelKind::Judge,
                crate::placement::Target::Gpu,
            ),
        );
        let choice = judge_model_choice(&plan);
        assert_eq!(
            choice.model,
            JudgeModel::Derived,
            "an explicit GPU placement is a GPU placement: {}",
            choice.reason
        );
    }

    #[test]
    fn the_tags_body_matches_the_tag_exactly() {
        assert!(tags_has_model(
            &json!({ "models": [{ "name": JUDGE_GPU_MODEL }] }),
            JUDGE_GPU_MODEL
        ));
        // Older bodies name the entry with `model`.
        assert!(tags_has_model(
            &json!({ "models": [{ "model": JUDGE_GPU_MODEL }] }),
            JUDGE_GPU_MODEL
        ));
        assert!(!tags_has_model(&json!({ "models": [] }), JUDGE_GPU_MODEL));
        assert!(!tags_has_model(&json!({}), JUDGE_GPU_MODEL));
        // A near-miss tag is not the derived model.
        assert!(!tags_has_model(
            &json!({ "models": [{ "name": "sage-memory-judge:v17b-gpu2" }] }),
            JUDGE_GPU_MODEL
        ));
    }

    /// A JSON HTTP response with the body's own `Content-Length`.
    fn http_response(status: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        )
    }

    /// #798: an engine with an UNLOADED judge whose chat route is slow (a cold load).
    ///
    /// `/api/ps` lists no model until a chat has finished, and every chat request holds the
    /// connection for `load` before answering `Y` — exactly the shape of the bug: a caller with a
    /// shorter deadline gives up while the load is still running behind it. Each connection is
    /// handled on its own thread, so a caller that abandons its socket cannot block the request
    /// behind it. Returns the base URL, every request seen, and a count of chat requests served.
    fn serve_cold_and_slow(
        load: Duration,
    ) -> (
        String,
        std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a cold judge stub");
        let addr = listener.local_addr().expect("stub address");
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = std::sync::Arc::clone(&seen);
        let chats = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = std::sync::Arc::clone(&chats);
        let loaded = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        std::thread::spawn(move || {
            for sock in listener.incoming() {
                let Ok(mut sock) = sock else { return };
                let recorded = std::sync::Arc::clone(&recorded);
                let counted = std::sync::Arc::clone(&counted);
                let loaded = std::sync::Arc::clone(&loaded);
                std::thread::spawn(move || {
                    let mut raw = Vec::new();
                    let mut chunk = [0u8; 4096];
                    while sock.read(&mut chunk).map(|n| n > 0).unwrap_or(false) {
                        raw.extend_from_slice(&chunk);
                        if raw.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    let head = String::from_utf8_lossy(&raw).into_owned();
                    recorded
                        .lock()
                        .expect("stub request log")
                        .push(head.clone());
                    let response = if head.starts_with("GET /api/ps") {
                        // A model is listed only once it has actually finished loading; while the
                        // load runs the engine lists nothing, so the caller must not read the
                        // in-flight load as "already loaded".
                        if loaded.load(Ordering::Acquire) {
                            http_response(
                                "200 OK",
                                r#"{"models":[{"name":"sage-memory-judge:v17b-gpu","size":1,"size_vram":1}]}"#,
                            )
                        } else {
                            http_response("200 OK", r#"{"models":[]}"#)
                        }
                    } else {
                        counted.fetch_add(1, Ordering::AcqRel);
                        std::thread::sleep(load);
                        loaded.store(true, Ordering::Release);
                        http_response(
                            "200 OK",
                            r#"{"choices":[{"message":{"content":"Y"},"finish_reason":"stop"}]}"#,
                        )
                    };
                    let _ = sock.write_all(response.as_bytes());
                    let _ = sock.flush();
                });
            }
        });
        (format!("http://{addr}"), seen, chats)
    }

    /// #798: the caller that arrives on an UNLOADED judge must not take the load down with it.
    ///
    /// The sequence is the bug verbatim: an unloaded judge, a caller with the gate's short
    /// deadline, and the next caller. Before the fix the short caller owned the load, so its
    /// expiry aborted it (HTTP 499, `timed out waiting for llama-server to start: context
    /// canceled`) and the next caller started the same doomed load — the judge never came back.
    /// Now the load is handed to a detached request with its own long deadline, so the short
    /// caller still fails (it must, the judge is genuinely not up) while the load finishes behind
    /// it and the next call succeeds.
    ///
    /// The stub pins the SHAPE, not the timing: `load` stands in for the measured 11-13 s CPU
    /// load, and `/api/ps` lists nothing until a chat actually finishes. It cannot prove the real
    /// engine honours `keep_alive: -1` or that a real `context canceled` behaves this way — only
    /// the pinned engine's own source says that.
    #[test]
    fn a_short_deadline_on_an_unloaded_judge_leaves_the_load_running() {
        // The latch is process-wide, so another test's in-flight load must be done before this one.
        let waited = std::time::Instant::now();
        while JUDGE_LOAD_IN_FLIGHT.load(Ordering::Acquire) && waited.elapsed().as_secs() < 10 {
            std::thread::sleep(Duration::from_millis(20));
        }

        let load = Duration::from_millis(600);
        let (url, _seen, chats) = serve_cold_and_slow(load);

        // The gate's own deadline: far shorter than the load, so it MUST expire.
        let short = probe_judge_placement(
            &url,
            JUDGE_GPU_MODEL,
            Target::Unverified,
            Duration::from_millis(150),
            Duration::from_secs(2),
        );
        assert!(
            matches!(short.health, JudgeHealth::Unavailable(_)),
            "the short caller must fail, the judge is genuinely not loaded: {:?}",
            short.health
        );
        assert_eq!(short.load, LoadCheck::NotRun, "nothing was measured");

        // The load outlives the caller that tripped it: wait for it, then ask again.
        let deadline = std::time::Instant::now() + load * 8;
        let mut next = probe_judge(&url, JUDGE_GPU_MODEL, Duration::from_secs(5));
        while !matches!(next, JudgeHealth::Ready) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
            next = probe_judge(&url, JUDGE_GPU_MODEL, Duration::from_secs(5));
        }
        assert_eq!(
            next,
            JudgeHealth::Ready,
            "the next caller must find the judge loaded, not re-trigger a cold load"
        );
        assert!(
            chats.load(Ordering::Acquire) >= 1,
            "the detached load must actually have been issued"
        );
    }

    /// Serve one request and return the loopback base URL.
    fn serve_once(response: String) -> String {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a judge stub");
        let addr = listener.local_addr().expect("stub address");
        std::thread::spawn(move || {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf);
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        });
        format!("http://{addr}")
    }

    /// Serve `responses.len()` requests in order and return the loopback base URL plus every
    /// request the stub saw (head and body), so the wire body is asserted, not assumed.
    fn serve_many(
        responses: Vec<String>,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a judge stub");
        let addr = listener.local_addr().expect("stub address");
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = std::sync::Arc::clone(&seen);
        std::thread::spawn(move || {
            for response in responses {
                let Ok((mut sock, _)) = listener.accept() else {
                    return;
                };
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    match sock.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => raw.extend_from_slice(&chunk[..n]),
                        Err(_) => break,
                    }
                    if let Some(sep) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&raw[..sep]).to_ascii_lowercase();
                        let len = head
                            .lines()
                            .find_map(|line| {
                                line.strip_prefix("content-length:")
                                    .and_then(|value| value.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if raw.len() >= sep + 4 + len {
                            break;
                        }
                    }
                }
                recorded
                    .lock()
                    .expect("stub request log")
                    .push(String::from_utf8_lossy(&raw).into_owned());
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
                drop(sock);
            }
        });
        (format!("http://{addr}"), seen)
    }

    /// The parameter parser reads this runtime's newline string, an object, and the Modelfile
    /// fallback; a body with none of them is unverifiable, never "matches".
    #[test]
    fn the_show_parameters_are_read_from_every_shape_this_runtime_produces() {
        let params = show_parameters(&json!({
            "parameters": "num_gpu 99\nnum_ctx 4096\n"
        }))
        .expect("the client-verified string shape");
        assert_eq!(params.get("num_gpu").map(String::as_str), Some("99"));
        assert_eq!(params.get("num_ctx").map(String::as_str), Some("4096"));

        let params = show_parameters(&json!({
            "parameters": { "num_gpu": 99, "num_ctx": 4096, "use_mmap": true }
        }))
        .expect("an object shape");
        assert_eq!(params.get("num_gpu").map(String::as_str), Some("99"));
        assert_eq!(params.get("use_mmap").map(String::as_str), Some("true"));

        let params = show_parameters(&json!({
            "modelfile": "FROM sage-memory-judge:v17b\nPARAMETER num_gpu 99\nPARAMETER num_ctx 4096\n"
        }))
        .expect("the Modelfile fallback");
        assert_eq!(params.get("num_ctx").map(String::as_str), Some("4096"));

        assert!(show_parameters(&json!({})).is_none());
        assert!(!show_parameters_match(&json!({})));
        assert!(show_parameters_match(&json!({
            "parameters": "num_gpu 99\nnum_ctx 4096\nuse_mmap true\n"
        })));
        assert!(!show_parameters_match(&json!({
            "parameters": "num_gpu 8\nnum_ctx 4096\nuse_mmap true\n"
        })));
        assert!(!show_parameters_match(&json!({
            "parameters": "num_gpu 99\nuse_mmap true\n"
        })));
        assert!(
            !show_parameters_match(&json!({
                "parameters": "num_gpu 99\nnum_ctx 4096\n"
            })),
            "a pre-#527 derivative must be recreated, not trusted on its matching name"
        );
    }

    /// #505 review fix 2: an existing tag with the CURRENT parameters costs one tags read and one
    /// tags/details read, and writes nothing.
    #[test]
    fn a_matching_gpu_judge_tag_is_not_recreated() {
        let (url, seen) = serve_many(vec![
            http_response(
                "200 OK",
                r#"{"models":[{"name":"sage-memory-judge:v17b-gpu"}]}"#,
            ),
            http_response(
                "200 OK",
                r#"{"parameters":"num_gpu 99\nnum_ctx 4096\nuse_mmap true\n"}"#,
            ),
        ]);
        assert_eq!(
            ensure_gpu_judge_model(&url, Duration::from_secs(5)),
            Ok(false)
        );
        let requests = seen.lock().expect("request log").clone();
        assert_eq!(requests.len(), 2, "tags read + show; no create");
        assert!(requests[0].starts_with("GET /api/tags "));
        assert!(
            requests[1].starts_with("POST /api/show "),
            "{:?}",
            requests[1]
        );
        let show_body = requests[1]
            .split_once("\r\n\r\n")
            .map(|(_, body)| body)
            .expect("the show request carries a body");
        let show_body: Value = serde_json::from_str(show_body).expect("the show body is JSON");
        assert_eq!(
            show_body.get("name").and_then(Value::as_str),
            Some(JUDGE_GPU_MODEL),
            "the bundled client sends the tag in `name`"
        );
    }

    /// #505 review fix 2: a same-named tag with DIFFERENT parameters is recreated, so the
    /// derivative cannot go stale.
    #[test]
    fn a_stale_gpu_judge_tag_is_recreated() {
        let (url, seen) = serve_many(vec![
            http_response(
                "200 OK",
                r#"{"models":[{"name":"sage-memory-judge:v17b-gpu"}]}"#,
            ),
            http_response("200 OK", r#"{"parameters":"num_gpu 8\nnum_ctx 4096\n"}"#),
            http_response("200 OK", r#"{"status":"success"}"#),
        ]);
        assert_eq!(
            ensure_gpu_judge_model(&url, Duration::from_secs(5)),
            Ok(true)
        );
        let requests = seen.lock().expect("request log").clone();
        assert_eq!(requests.len(), 3, "tags, show, then create");
        assert!(requests[0].starts_with("GET /api/tags "));
        assert!(requests[1].starts_with("POST /api/show "));
        assert!(
            requests[2].starts_with("POST /api/create "),
            "{:?}",
            requests[2]
        );
    }

    /// #527: a derivative created before `use_mmap true` existed still carries the matching
    /// `num_gpu`/`num_ctx`; it launches `--no-mmap`, so a matching NAME and those two values are not
    /// enough. The tag is recreated so the new parameter takes effect.
    #[test]
    fn a_gpu_judge_tag_without_use_mmap_is_recreated() {
        let (url, seen) = serve_many(vec![
            http_response(
                "200 OK",
                r#"{"models":[{"name":"sage-memory-judge:v17b-gpu"}]}"#,
            ),
            http_response("200 OK", r#"{"parameters":"num_gpu 99\nnum_ctx 4096\n"}"#),
            http_response("200 OK", r#"{"status":"success"}"#),
        ]);
        assert_eq!(
            ensure_gpu_judge_model(&url, Duration::from_secs(5)),
            Ok(true)
        );
        assert_eq!(
            seen.lock().expect("request log").len(),
            3,
            "tags, show, then a create for the missing use_mmap"
        );
    }

    /// A same-named tag whose definition cannot be read is recreated, not trusted.
    #[test]
    fn a_gpu_judge_tag_with_no_readable_parameters_is_recreated() {
        let (url, seen) = serve_many(vec![
            http_response(
                "200 OK",
                r#"{"models":[{"name":"sage-memory-judge:v17b-gpu"}]}"#,
            ),
            http_response("200 OK", r#"{}"#),
            http_response("200 OK", r#"{"status":"success"}"#),
        ]);
        assert_eq!(
            ensure_gpu_judge_model(&url, Duration::from_secs(5)),
            Ok(true)
        );
        assert_eq!(seen.lock().expect("request log").len(), 3);
    }

    /// A failed details read is a named error, never "the tag exists".
    #[test]
    fn a_failed_gpu_judge_show_is_an_error() {
        let (url, seen) = serve_many(vec![
            http_response(
                "200 OK",
                r#"{"models":[{"name":"sage-memory-judge:v17b-gpu"}]}"#,
            ),
            http_response("500 Internal Server Error", r#"{"error":"no such model"}"#),
        ]);
        let error = ensure_gpu_judge_model(&url, Duration::from_secs(5))
            .expect_err("a failed show must not read as an up-to-date tag");
        assert!(error.contains("no such model"), "{error}");
        assert_eq!(
            seen.lock().expect("request log").len(),
            2,
            "a failed show must not fall through to a create"
        );
    }

    /// #505: an absent tag is created with the exact body the bundled Ollama client sends.
    #[test]
    fn a_missing_gpu_judge_tag_is_created_with_the_derived_parameter_body() {
        let (url, seen) = serve_many(vec![
            http_response("200 OK", r#"{"models":[]}"#),
            http_response("200 OK", r#"{"status":"success"}"#),
        ]);
        assert_eq!(
            ensure_gpu_judge_model(&url, Duration::from_secs(5)),
            Ok(true)
        );
        let requests = seen.lock().expect("request log").clone();
        assert_eq!(requests.len(), 2);
        assert!(requests[0].starts_with("GET /api/tags "));
        assert!(
            requests[1].starts_with("POST /api/create "),
            "{:?}",
            requests[1]
        );
        let body = requests[1]
            .split_once("\r\n\r\n")
            .map(|(_, body)| body)
            .expect("the create request carries a body");
        let body: Value = serde_json::from_str(body).expect("the create body is JSON");
        assert_eq!(body, gpu_judge_create_body());
        assert_eq!(
            body.get("parameters").and_then(|p| p.get("num_gpu")),
            Some(&json!(99)),
            "the explicit PARAMETER is the point of the derivative"
        );
        assert_eq!(
            body.get("parameters").and_then(|p| p.get("use_mmap")),
            Some(&json!(true)),
            "#527: the derived tag maps the weights instead of copying them into host RAM"
        );
    }

    /// A failed create is a named error, never a silent "the tag exists".
    #[test]
    fn a_failed_gpu_judge_create_is_an_error() {
        let (url, _) = serve_many(vec![
            http_response("200 OK", r#"{"models":[]}"#),
            http_response("500 Internal Server Error", r#"{"error":"disk full"}"#),
        ]);
        let error = ensure_gpu_judge_model(&url, Duration::from_secs(5))
            .expect_err("a 500 must not read as a created tag");
        assert!(error.contains("disk full"), "{error}");
    }

    // --- #522: seeding the pinned judge model into this install's store -------------------------

    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_SEED_DIR: AtomicU64 = AtomicU64::new(0);

    fn scratch_seed(tag: &str) -> PathBuf {
        let n = NEXT_SEED_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("jack522-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
        ctx.update(bytes);
        hex_lower(ctx.finish().as_ref())
    }

    /// Write a complete store entry for `model`, returning its manifest path. `note` makes the
    /// bytes differ while the manifest stays valid.
    fn write_store_entry(
        store: &Path,
        model: &str,
        config: &[u8],
        weights: &[u8],
        note: Option<&str>,
    ) -> PathBuf {
        let config_digest = format!("sha256:{}", sha256_hex(config));
        let weights_digest = format!("sha256:{}", sha256_hex(weights));
        let blobs = store.join(BLOBS_DIR);
        std::fs::create_dir_all(&blobs).expect("blobs dir");
        std::fs::write(
            blobs.join(blob_name(&config_digest).expect("config digest")),
            config,
        )
        .expect("config blob");
        std::fs::write(
            blobs.join(blob_name(&weights_digest).expect("weights digest")),
            weights,
        )
        .expect("weights blob");
        let mut manifest = json!({
            "schemaVersion": 2,
            "config": {"digest": config_digest, "size": config.len()},
            "layers": [{"digest": weights_digest, "size": weights.len()}],
        });
        if let Some(note) = note {
            manifest["note"] = json!(note);
        }
        let path = manifest_path(store, model).expect("a name:tag");
        std::fs::create_dir_all(path.parent().expect("manifest parent")).expect("manifest dir");
        std::fs::write(&path, serde_json::to_vec(&manifest).expect("serialise")).expect("manifest");
        path
    }

    /// Write a manifest that declares the real digest of `weights`, but put different bytes in the
    /// blob file. Returns `(manifest, corrupt blob path)`.
    fn write_corrupt_store_entry(store: &Path, model: &str) -> (PathBuf, PathBuf) {
        let config = b"config";
        let weights = b"weights";
        let config_digest = format!("sha256:{}", sha256_hex(config));
        let weights_digest = format!("sha256:{}", sha256_hex(weights));
        let blobs = store.join(BLOBS_DIR);
        std::fs::create_dir_all(&blobs).expect("blobs dir");
        std::fs::write(
            blobs.join(blob_name(&config_digest).expect("config digest")),
            config,
        )
        .expect("config blob");
        let corrupt = blobs.join(blob_name(&weights_digest).expect("weights digest"));
        // SAME SIZE, different bytes: the refusal must come from the SHA-256 check, not the size.
        std::fs::write(&corrupt, b"weightz").expect("corrupt blob");
        assert_eq!(
            std::fs::metadata(&corrupt).expect("corrupt metadata").len(),
            weights.len() as u64
        );
        let manifest = json!({
            "schemaVersion": 2,
            "config": {"digest": config_digest, "size": config.len()},
            "layers": [{"digest": weights_digest, "size": weights.len()}],
        });
        let path = manifest_path(store, model).expect("a name:tag");
        std::fs::create_dir_all(path.parent().expect("manifest parent")).expect("manifest dir");
        std::fs::write(&path, serde_json::to_vec(&manifest).expect("serialise")).expect("manifest");
        (path, corrupt)
    }

    /// #522: a complete local source places the pinned entry (config + every layer) in this
    /// install's store, and only that entry.
    #[test]
    fn a_complete_local_source_seeds_only_the_pinned_entry() {
        let source = scratch_seed("source");
        let home = scratch_seed("home");
        let src_manifest = write_store_entry(&source, JUDGE_MODEL, b"config", b"weights", None);
        // A different model in the same source must not be copied.
        write_store_entry(&source, "other-model:v1", b"other-c", b"other-w", None);

        let outcome = seed_judge_model_store(&home, std::slice::from_ref(&source), JUDGE_MODEL);
        let store = judge_model_store(&home);
        let (linked, copied) = match outcome {
            JudgeSeed::Seeded {
                source: from,
                linked,
                copied,
            } => {
                assert_eq!(from, source, "the outcome names the store it seeded from");
                (linked, copied)
            }
            other => panic!("a complete source must seed, got {other:?}"),
        };
        assert_eq!(linked + copied, 2, "the config and the model layer");
        // The scratch source and the install live on one filesystem, so the seed must LINK.
        #[cfg(unix)]
        assert_eq!(copied, 0, "one filesystem must hardlink, not copy");

        let installed = manifest_path(&store, JUDGE_MODEL).expect("canonical manifest");
        assert_eq!(
            std::fs::read(&installed).expect("installed manifest"),
            std::fs::read(&src_manifest).expect("source manifest"),
            "the pinned manifest is placed byte-for-byte"
        );
        for bytes in [b"config".as_slice(), b"weights".as_slice()] {
            let digest = format!("sha256:{}", sha256_hex(bytes));
            let path = blob_path(&store, &digest).expect("blob path");
            assert_eq!(std::fs::read(&path).expect("installed blob"), bytes);
        }
        assert!(
            !manifest_path(&store, "other-model:v1")
                .expect("canonical path")
                .exists(),
            "only the pinned entry is seeded"
        );
        assert!(
            !std::fs::read(&src_manifest)
                .expect("source manifest")
                .is_empty(),
            "the source store is left intact"
        );
        // A second start is a no-op.
        assert_eq!(
            seed_judge_model_store(&home, &[source], JUDGE_MODEL),
            JudgeSeed::Present
        );
    }

    /// #522: an already-complete install store is not touched, even when a different source exists.
    #[test]
    fn an_already_seeded_store_is_not_touched() {
        let home = scratch_seed("present-home");
        let store = judge_model_store(&home);
        let seeded = write_store_entry(&store, JUDGE_MODEL, b"config", b"weights", None);
        let before = std::fs::read(&seeded).expect("seeded manifest");

        let source = scratch_seed("present-source");
        write_store_entry(
            &source,
            JUDGE_MODEL,
            b"different-config",
            b"different-weights",
            Some("a second store must not replace the first"),
        );
        assert_eq!(
            seed_judge_model_store(&home, &[source], JUDGE_MODEL),
            JudgeSeed::Present
        );
        assert_eq!(
            std::fs::read(&seeded).expect("manifest after"),
            before,
            "a complete entry is a no-op"
        );
    }

    /// #522: a source blob whose bytes do not hash to its name is NEVER linked or copied, and no
    /// manifest is written (so the fallback is SAGE's own download, not a broken tag).
    #[test]
    fn a_corrupt_source_blob_is_never_linked() {
        let source = scratch_seed("corrupt-source");
        let home = scratch_seed("corrupt-home");
        write_corrupt_store_entry(&source, JUDGE_MODEL);

        let outcome = seed_judge_model_store(&home, &[source], JUDGE_MODEL);
        let store = judge_model_store(&home);
        assert!(
            matches!(outcome, JudgeSeed::Unusable { .. }),
            "a corrupt source is reported unusable, got {outcome:?}"
        );
        assert!(
            !manifest_path(&store, JUDGE_MODEL)
                .expect("canonical path")
                .exists(),
            "a manifest must never point at an unverified blob"
        );
        // The corrupt blob's destination is absent: it was never placed.
        let digest = format!("sha256:{}", sha256_hex(b"weights"));
        assert!(
            !blob_path(&store, &digest).expect("blob path").exists(),
            "a blob that fails its digest must not appear in this install's store"
        );
    }

    /// #522: a source with no manifest for the pinned tag is `NoSource`, not an error.
    #[test]
    fn a_source_without_the_pinned_tag_is_no_source() {
        let source = scratch_seed("absent-source");
        write_store_entry(&source, "other-model:v1", b"config", b"weights", None);
        let home = scratch_seed("absent-home");
        assert_eq!(
            seed_judge_model_store(&home, &[source], JUDGE_MODEL),
            JudgeSeed::NoSource
        );
        assert!(!judge_model_store(&home).join(MANIFESTS_DIR).exists());
    }

    // --- #524: seeding the pinned managed-Ollama runtime ---------------------------------------

    fn engine_source(path: &str, complete: bool, carries_version: bool) -> EngineSource {
        EngineSource {
            path: PathBuf::from(path),
            complete,
            carries_version,
        }
    }

    /// #524: only a complete candidate that carries the SAGE-pinned version may be reused; a
    /// same-named-but-stale tree is refused rather than preferred, and an empty candidate list is
    /// `None` (the download fallback).
    #[test]
    fn the_engine_source_rule_reuses_only_a_complete_same_version_runtime() {
        let expected = "0.31.1";
        let good = engine_source("/good", true, true);
        let stale = engine_source("/stale", true, false);
        let partial = engine_source("/partial", false, false);

        assert_eq!(
            choose_engine_source(&[stale.clone(), good.clone()], expected),
            EngineSourceChoice::Use(good.path.clone()),
            "a later complete, pinned source wins over an earlier stale one"
        );
        match choose_engine_source(std::slice::from_ref(&stale), expected) {
            EngineSourceChoice::Unusable { source, reason } => {
                assert_eq!(source, stale.path);
                assert!(
                    reason.contains(expected),
                    "the refusal must name the pin: {reason}"
                );
            }
            other => panic!("a complete but stale source must be refused, got {other:?}"),
        }
        assert!(
            matches!(
                choose_engine_source(std::slice::from_ref(&partial), expected),
                EngineSourceChoice::Unusable { .. }
            ),
            "an incomplete tree is not a runtime"
        );
        assert_eq!(
            choose_engine_source(&[], expected),
            EngineSourceChoice::None
        );
    }

    /// #524: the pin of record is read from the SAGE binary's embedded release URL — never a
    /// second constant Jack maintains. A non-version or absent segment yields `None`, so the
    /// caller refuses to seed on a guess.
    #[test]
    fn the_engine_pin_is_read_from_the_sage_binarys_release_url() {
        let pinned = b"prefixhttps://github.com/ollama/ollama/releases/download/v0.31.1/\
                       ollama-linux-amd64.tar.zst"
            .as_slice();
        assert_eq!(pinned_engine_version(pinned).as_deref(), Some("0.31.1"));
        assert_eq!(pinned_engine_version(b"no pin in this binary"), None);
        assert_eq!(
            pinned_engine_version(b"https://github.com/ollama/ollama/releases/download/vnext/"),
            None,
            "a non-numeric release segment is not a version"
        );
        assert_eq!(
            pinned_engine_version(b"https://github.com/ollama/ollama/releases/download/v0.31/"),
            None,
            "a two-component segment is not this pin's version"
        );
    }

    /// #524: the version token must stand alone, so `10.31.1` and `0.31.10` cannot masquerade as
    /// the pinned `0.31.1`, and another release's binary does not carry it at all.
    #[test]
    fn the_source_binary_version_token_must_stand_alone() {
        assert!(engine_binary_is_version(b"\x00\x060.31.1\x00", "0.31.1"));
        assert!(engine_binary_is_version(
            b"ollama version is 0.31.1\n",
            "0.31.1"
        ));
        assert!(!engine_binary_is_version(b"10.31.1", "0.31.1"));
        assert!(!engine_binary_is_version(b"0.31.10", "0.31.1"));
        assert!(!engine_binary_is_version(b"0.34.4", "0.31.1"));
        assert!(!engine_binary_is_version(b"", "0.31.1"));
    }

    /// #524: a runtime is complete only when BOTH the client binary and the runner are present —
    /// a lone `llama-server` (a partial/aborted install) is not a reusable runtime.
    #[test]
    fn a_runtime_requires_both_the_client_binary_and_the_runner() {
        let home = scratch_seed("engine-complete");
        let root = managed_engine_root(&home);
        assert!(
            !engine_runtime_complete(&root),
            "an absent tree is not complete"
        );
        let runner = root.join(ENGINE_RUNNER_REL);
        std::fs::create_dir_all(runner.parent().expect("runner parent")).expect("dirs");
        std::fs::write(&runner, b"runner").expect("runner");
        assert!(
            !engine_runtime_complete(&root),
            "the runner alone is a partial install, not a runtime"
        );
        let bin = root.join(ENGINE_BIN_REL);
        std::fs::create_dir_all(bin.parent().expect("bin parent")).expect("dirs");
        std::fs::write(&bin, b"client").expect("client");
        assert!(engine_runtime_complete(&root));
    }

    /// #524: the seeder writes only into this install's SAGE home, leaves the source tree intact,
    /// and the placed tree verifies file-for-file (the source here is on one filesystem, so the
    /// regular files are hardlinked — a content change in either name would show in both).
    #[test]
    fn a_complete_source_runtime_is_placed_into_this_installs_sage_home() {
        let source_home = scratch_seed("engine-source");
        let source_root = managed_engine_root(&source_home);
        let bin = source_root.join(ENGINE_BIN_REL);
        std::fs::create_dir_all(bin.parent().expect("bin parent")).expect("bin dir");
        std::fs::write(&bin, b"\x000.31.1\x00client").expect("source binary");
        let runner = source_root.join(ENGINE_RUNNER_REL);
        std::fs::create_dir_all(runner.parent().expect("runner parent")).expect("runner dir");
        std::fs::write(&runner, b"runner").expect("source runner");
        let lib = runner
            .parent()
            .expect("runner parent")
            .join("libggml.so.1.0");
        std::fs::write(&lib, b"library bytes").expect("source library");
        #[cfg(unix)]
        {
            let link = runner.parent().expect("runner parent").join("libggml.so.1");
            std::os::unix::fs::symlink("libggml.so.1.0", &link).expect("source symlink");
        }

        // A SAGE binary that records the same release pin the source carries.
        let sage_bin = source_home.join("sage-gui");
        std::fs::write(
            &sage_bin,
            b"https://github.com/ollama/ollama/releases/download/v0.31.1/",
        )
        .expect("sage bin");

        let install_home = scratch_seed("engine-install");
        let outcome = seed_managed_ollama_runtime(
            &install_home,
            std::slice::from_ref(&source_root),
            Some(&sage_bin),
        );
        let install_root = managed_engine_root(&install_home);
        match outcome {
            EngineSeed::Seeded {
                source,
                linked,
                copied,
                bytes,
                version,
                ..
            } => {
                assert_eq!(source, source_root);
                assert_eq!(version, "0.31.1");
                assert!(bytes > 0);
                #[cfg(unix)]
                assert_eq!(copied, 0, "one filesystem must hardlink, not copy");
                let _ = (linked, copied);
            }
            other => panic!("a complete pinned source must seed, got {other:?}"),
        }
        assert!(engine_runtime_complete(&install_root));
        assert_eq!(
            std::fs::read(install_root.join(ENGINE_BIN_REL)).expect("installed binary"),
            b"\x000.31.1\x00client"
        );
        assert_eq!(
            std::fs::read(install_root.join(ENGINE_RUNNER_REL)).expect("installed runner"),
            b"runner"
        );
        #[cfg(unix)]
        assert_eq!(
            std::fs::read_link(
                install_root
                    .join(ENGINE_RUNNER_REL)
                    .parent()
                    .expect("runner parent")
                    .join("libggml.so.1")
            )
            .expect("installed symlink"),
            PathBuf::from("libggml.so.1.0"),
            "the relative symlink is recreated, not followed"
        );
        // The source tree is untouched and the second start is a no-op.
        assert_eq!(
            std::fs::read(&bin).expect("source binary after"),
            b"\x000.31.1\x00client"
        );
        assert_eq!(
            seed_managed_ollama_runtime(&install_home, &[source_root], Some(&sage_bin)),
            EngineSeed::Present
        );
    }

    /// #524: a complete source of a DIFFERENT pinned version is never reused; with no other source
    /// the result is `Unusable` (the download fallback), and nothing is placed.
    #[test]
    fn a_different_pinned_version_is_not_reused() {
        let source_home = scratch_seed("engine-stale");
        let source_root = managed_engine_root(&source_home);
        let bin = source_root.join(ENGINE_BIN_REL);
        std::fs::create_dir_all(bin.parent().expect("bin parent")).expect("bin dir");
        std::fs::write(&bin, b"client version is 0.34.4").expect("stale binary");
        let runner = source_root.join(ENGINE_RUNNER_REL);
        std::fs::create_dir_all(runner.parent().expect("runner parent")).expect("runner dir");
        std::fs::write(&runner, b"runner").expect("stale runner");
        let sage_bin = source_home.join("sage-gui");
        std::fs::write(
            &sage_bin,
            b"https://github.com/ollama/ollama/releases/download/v0.31.1/",
        )
        .expect("sage bin");

        let install_home = scratch_seed("engine-stale-install");
        let outcome = seed_managed_ollama_runtime(
            &install_home,
            std::slice::from_ref(&source_root),
            Some(&sage_bin),
        );
        assert!(
            matches!(outcome, EngineSeed::Unusable { .. }),
            "a different engine version must be refused, got {outcome:?}"
        );
        assert!(
            !engine_runtime_complete(&managed_engine_root(&install_home)),
            "a refused source leaves no runtime behind"
        );
    }

    /// #524: with no local source, no read of the SAGE binary is needed and the answer is the
    /// download fallback.
    #[test]
    fn no_local_runtime_is_the_download_fallback() {
        let install_home = scratch_seed("engine-nosource");
        assert_eq!(
            seed_managed_ollama_runtime(&install_home, &[], None),
            EngineSeed::NoSource
        );
        assert!(!engine_runtime_complete(&managed_engine_root(
            &install_home
        )));
    }

    /// #581: `/api/ps` is the judge's own statement of where the model lives. The measured CPU
    /// signature is `size_vram: 0` with a non-zero `size`; the measured GPU signature has
    /// `size_vram` of the same order as `size`. Anything else must NOT be called CPU.
    #[test]
    fn ps_residency_reads_the_measured_gpu_and_cpu_signatures_and_refuses_to_guess() {
        let cpu = json!({"models": [{
            "name": "jack-judge-v17b:latest",
            "size": 987_548_875_u64,
            "size_vram": 0_u64,
        }]});
        assert_eq!(
            ps_residency(&cpu, "jack-judge-v17b"),
            Residency::Cpu {
                offloaded: 0,
                layers: 0
            }
        );

        let gpu = json!({"models": [{
            "name": "jack-judge-v17b",
            "size": 987_548_875_u64,
            "size_vram": 933_400_000_u64,
        }]});
        // `vram < size` is a PARTIAL offload — the host still holds layers, which
        // `parse_load_residency` also refuses to call GPU-resident.
        assert!(!ps_residency(&gpu, "jack-judge-v17b").is_gpu());

        let fully = json!({"models": [{
            "name": "jack-judge-v17b",
            "size": 933_400_000_u64,
            "size_vram": 933_400_000_u64,
        }]});
        assert!(ps_residency(&fully, "jack-judge-v17b").is_gpu());

        // Not loaded at all is an ABSENCE of a load, not evidence of a CPU one.
        assert_eq!(
            ps_residency(&json!({"models": []}), "jack-judge-v17b"),
            Residency::Unknown
        );
        // A missing `size_vram` proves nothing, and must not demote a healthy engine.
        assert_eq!(
            ps_residency(
                &json!({"models": [{"name": "jack-judge-v17b", "size": 42}]}),
                "j"
            ),
            Residency::Unknown
        );
        // A zero total cannot make `0 >= 0` read as GPU-resident.
        assert_eq!(
            ps_residency(
                &json!({"models": [{"name": "jack-judge-v17b", "size": 0, "size_vram": 0}]}),
                "jack-judge-v17b"
            ),
            Residency::Unknown
        );
        // A body with no `models` array at all is unreadable, not a verdict.
        assert_eq!(
            ps_residency(&json!({"error": "loading"}), "jack-judge-v17b"),
            Residency::Unknown
        );
    }

    /// #581: a matched tag must not be lost to the implicit `:latest` spelling, or a real GPU
    /// observation would degrade to `Unknown` and the check would gather nothing.
    #[test]
    fn an_implicit_latest_tag_still_matches_the_loaded_model() {
        let listed = json!({"models": [{
            "name": "jack-judge-v17b:latest",
            "size": 900_u64,
            "size_vram": 900_u64,
        }]});
        assert!(ps_residency(&listed, "jack-judge-v17b").is_gpu());
        let wanted_latest = json!({"models": [{
            "name": "jack-judge-v17b",
            "size": 900_u64,
            "size_vram": 900_u64,
        }]});
        assert!(ps_residency(&wanted_latest, "jack-judge-v17b:latest").is_gpu());
    }

    /// #581: a judge that never answered makes no residency claim.
    #[test]
    fn a_judge_that_never_answered_claims_nothing_about_residency() {
        let probe = JudgeProbe::not_run(JudgeHealth::Unavailable("nothing listens".to_string()));
        assert_eq!(probe.load, LoadCheck::NotRun);
        assert!(!probe.load.is_demoted_to_cpu());
        assert!(!probe.load.is_verified());
    }
}
