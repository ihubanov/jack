//! The local reranker tier for Jack's SAGE node (#436 S1, #505).
//!
//! Two ownership shapes share one engine:
//!
//! * **Managed (CPU)** — SAGE's `rerankd` starts one llama.cpp sidecar on loopback
//!   [`MANAGED_PORT`] (8082), adopts a healthy one across node restarts, and re-starts a
//!   **managed** sidecar at each node boot (a stored `reranker_managed=1` preference). Jack asks
//!   the node's own setup routes for status, has SAGE install/download/start it on first run, and
//!   calls `start` again when the node's probe says the sidecar is down (SAGE never restarts a
//!   dead one by itself). This remains the fallback for every model that does not fit a GPU.
//!
//! * **Jack-owned (GPU, #505)** — when the placement grants the reranker a device and
//!   `<prefix>/etc/jack/rerank-engine.json` names a launchable engine + pinned GGUF, Jack starts
//!   the same llama.cpp binary itself on a **dynamic** loopback port (never 8082), with `-ngl 99`,
//!   and waits for a real rerank answer. SAGE is then pointed at it as a **manual/unmanaged**
//!   endpoint: the env triple at node spawn plus the dashboard's signed settings route (which
//!   writes `reranker_managed=0` and the stored endpoint), verified from the node's own report.
//!   Jack owns start/stop for this server; `stop`/teardown reaps it by pid + start time.
//!
//! This module keeps the one probe worth sharing: a real rerank call in llama.cpp's dialect
//! (`POST /v1/rerank`). A server that answers HTTP but returns the embedding shape, a wrong-width
//! result set, or an unordered pair is rejected with the reason, so "running" cannot mean "answers
//! something else". The measured latency is reported beside SAGE's `SAGE_RERANK_TIMEOUT_MS` budget
//! so a slow model is visible rather than silently degrading every recall.

use crate::embed_server::{free_port, pick_engines, resolve, InstallRecord};
use crate::embed_tier::EmbedTier;
use crate::http;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// The loopback port SAGE's managed sidecar binds (`internal/rerankd.DefaultPort`).
pub const MANAGED_PORT: u16 = 8082;

/// The sidecar log SAGE writes under its own home (`<SAGE_HOME>/rerankd.log`).
pub const SIDECAR_LOG: &str = "rerankd.log";

/// The log Jack's own reranker writes under the node's home. Separate from [`SIDECAR_LOG`]:
/// SAGE's and Jack's servers can both exist on a shared device (SAGE's on 8082 for the operator's
/// node), and the recall witness must read the one that belongs to THIS node.
pub const JACK_SIDECAR_LOG: &str = "jack-rerankd.log";

/// The model label SAGE's managed sidecar reports (`internal/rerankd.ModelDisplayName`).
pub const MANAGED_MODEL: &str = "bge-reranker-v2-m3 (Q8_0)";

/// The model label Jack's own server is configured with (`SAGE_RERANK_MODEL`). llama.cpp ignores
/// it (one model per process), but the node ECHOES it on `/v1/dashboard/health` — and it is
/// deliberately distinct from [`MANAGED_MODEL`] so that report can tell Jack's endpoint from
/// SAGE's managed sidecar even though both serve the same underlying GGUF.
pub const JACK_MODEL: &str = "BAAI/bge-reranker-v2-m3";

/// The budget line for the **warm** ten-document probe: the steady shape a real SAGE recall sends,
/// compared with `SAGE_RERANK_TIMEOUT_MS`.
///
/// A cold first answer (model load, Vulkan pipeline warm-up) measures in seconds and is not this
/// check; the caller labels that separately as `cold`. Shared by the managed and Jack-owned paths
/// so the two cannot disagree about what "the budget check" means (#505).
#[must_use]
pub fn warm_budget_line(warm_ms: u128, budget_ms: u128) -> String {
    if warm_ms > budget_ms {
        format!("warm 10-doc probe {warm_ms} ms EXCEEDS SAGE_RERANK_TIMEOUT_MS={budget_ms}")
    } else {
        format!("warm 10-doc probe {warm_ms} ms vs SAGE_RERANK_TIMEOUT_MS={budget_ms}")
    }
}

/// The dashboard route that hot-swaps **and persists** the manual reranker settings. It is behind
/// the node's Ed25519 auth, and a save writes `reranker_managed=0` (stopping SAGE's managed
/// sidecar) plus the supplied `enabled`/`url`/`model`/`kind`. This is the only supported way to
/// make the stored preference agree with an endpoint Jack owns.
pub const SETTINGS_PATH: &str = "/v1/dashboard/settings/reranker";

/// The rerank dialect SAGE selects with `SAGE_RERANK_KIND` (llama.cpp's `POST /v1/rerank`).
pub const KIND_LLAMACPP: &str = "llamacpp";

/// The install record `install.sh` writes for the reranker, resolved from `<exe_dir>/..`. The
/// scheduler's engine list and GGUF are the SAME verified assets as the embedder's; only the model
/// differs, so no new pin is invented here.
pub const MANIFEST_REL: &str = "../etc/jack/rerank-engine.json";

/// How long a fresh server may take to answer its first rerank call (model load dominates).
pub const STARTUP_TIMEOUT: Duration = Duration::from_secs(120);

/// Poll interval while waiting for readiness.
pub const POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Layers offloaded for the GPU tier (all of them), mirroring the embedder's profile and the
/// operator's measured MX130 run.
pub const GPU_LAYERS: &str = "99";

/// Layers for the CPU tier. Jack only ever starts a GPU tier itself; this mirrors the managed
/// sidecar's argv for tests and for a future explicit CPU mode.
pub const CPU_LAYERS: &str = "0";

/// Context size. A rerank request is one query plus the fused candidate list; 2048 is the window
/// the operator's measured run used (`--rerank -c 2048`).
pub const CONTEXT_SIZE: &str = "2048";

/// One probe call's socket budget. Short on purpose: the sidecar either answers a 2-document
/// rerank quickly or is still loading, and the caller decides whether to ask SAGE to start it.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// The fixed query the readiness probe scores, constant so every tier is asked the SAME question.
const PROBE_QUERY: &str = "jack rerank tier probe";

/// The fixed documents: one that names the probe, one that cannot match it. A server that swaps
/// query and documents, or returns the embedding shape, cannot produce this result set.
const PROBE_DOCUMENTS: [&str; 2] = [
    "the pinned reranker answered the jack rerank tier probe",
    "an unrelated sentence about weather and trains",
];

/// The candidate list a STEADY-STATE measurement sends: Jack's own hybrid recall asks for
/// `top_k = 5` and SAGE's default oversample is 2 (`internal/embedding/reranker.go`,
/// `defaultRerankerOversample = 2`), so a real call scores 10 documents. The two-document
/// readiness pair says nothing about that cost: measured on the 2 GB laptop the pair answered in
/// ~120 ms on the GPU tier while ten documents took ~1.5 s — the steady cost grows with the
/// candidate list and is the number the node's timeout actually meets.
const PROBE_CANDIDATES: [&str; 10] = [
    "memory record 0 about jack and sage recall pipelines, decisions, and gates",
    "memory record 1 about jack and sage recall pipelines, decisions, and gates",
    "memory record 2 about jack and sage recall pipelines, decisions, and gates",
    "memory record 3 about jack and sage recall pipelines, decisions, and gates",
    "memory record 4 about jack and sage recall pipelines, decisions, and gates",
    "memory record 5 about jack and sage recall pipelines, decisions, and gates",
    "memory record 6 about jack and sage recall pipelines, decisions, and gates",
    "memory record 7 about jack and sage recall pipelines, decisions, and gates",
    "memory record 8 about jack and sage recall pipelines, decisions, and gates",
    "memory record 9 about jack and sage recall pipelines, decisions, and gates",
];

/// One steady-state measurement's socket budget. Deliberately several times SAGE's default
/// 2000 ms rerank timeout: a host slower than THIS is not a candidate, and a value just over the
/// timeout is more useful to the operator than a truncated "timed out".
pub const STEADY_PROBE_TIMEOUT: Duration = Duration::from_secs(8);

/// Anything that can ask a reranker for scores — the real HTTP call, or a test double.
///
/// Returns one score per document position, or a human-readable reason. The shape/range checks
/// live in the implementation so a probe failure names what was wrong, not just "bad answer".
pub trait RerankProbe {
    /// Score [`PROBE_DOCUMENTS`] against [`PROBE_QUERY`] at `base_url` (e.g.
    /// `http://127.0.0.1:8082`; the probe appends `/v1/rerank`).
    ///
    /// # Errors
    ///
    /// Any transport or protocol failure, as a human-readable string.
    fn rerank(&self, base_url: &str, model: &str) -> Result<Vec<f32>, String>;

    /// Score [`PROBE_CANDIDATES`] against [`PROBE_QUERY`] — the shape of a REAL SAGE call, timed
    /// separately from the readiness pair. Only the set's sanity is checked (one finite score per
    /// document); the readiness pair owns the "did it actually rank this query" order check.
    ///
    /// # Errors
    ///
    /// Any transport or protocol failure, as a human-readable string.
    fn rerank_many(&self, base_url: &str, model: &str) -> Result<Vec<f32>, String>;
}

/// The real probe: one blocking `POST /v1/rerank` in llama.cpp's dialect.
#[derive(Debug, Clone, Copy, Default)]
pub struct HttpRerankProbe;

impl RerankProbe for HttpRerankProbe {
    fn rerank(&self, base_url: &str, model: &str) -> Result<Vec<f32>, String> {
        let scores = self.score(
            base_url,
            model,
            &PROBE_DOCUMENTS,
            PROBE_TIMEOUT,
            PROBE_DOCUMENTS.len(),
        )?;
        // Structure alone does not prove the server RANKED this query: a server that swaps query
        // and documents, ignores the query, or answers for the wrong model returns the same
        // shape. The probe's two documents are chosen so that only a real ranking orders them —
        // the one naming the probe must outrank the unrelated one.
        // decode_scores guarantees both are finite, so `<=` is exactly "not strictly ordered".
        if scores[0] <= scores[1] {
            return Err(format!(
                "the results do not order the probe documents (the pinned document scored \
                 {:.4}, the unrelated one {:.4})",
                scores[0], scores[1]
            ));
        }
        Ok(scores)
    }

    fn rerank_many(&self, base_url: &str, model: &str) -> Result<Vec<f32>, String> {
        self.score(
            base_url,
            model,
            &PROBE_CANDIDATES,
            STEADY_PROBE_TIMEOUT,
            PROBE_CANDIDATES.len(),
        )
    }
}

impl HttpRerankProbe {
    /// One blocking `POST /v1/rerank` for `documents`, timed by the caller when it needs a
    /// latency. Only the response's SHAPE is checked here; what the scores must MEAN is the
    /// caller's business (the readiness pair requires an ordering, the steady call does not).
    fn score(
        &self,
        base_url: &str,
        model: &str,
        documents: &[&str],
        timeout: Duration,
        expected: usize,
    ) -> Result<Vec<f32>, String> {
        let url = format!("{}/v1/rerank", base_url.trim_end_matches('/'));
        let body = serde_json::to_vec(&json!({
            "model": model,
            "query": PROBE_QUERY,
            "documents": documents,
        }))
        .map_err(|e| format!("encode rerank probe: {e}"))?;
        let headers = vec![("Content-Type".to_string(), "application/json".to_string())];
        let response = http::request_timeout(&url, "POST", &headers, &body, timeout)?;
        if response.status != 200 {
            return Err(format!(
                "HTTP {} (a TEI /rerank or an embedding server does not answer this shape)",
                response.status
            ));
        }
        decode_scores(&response.body, expected)
    }
}

/// Read `results[{index, relevance_score}]` from a llama.cpp rerank body and require a sane set:
/// one **finite** score for every document position.
///
/// These values are raw cross-encoder **logits**, not probabilities. Measured on the pinned
/// b11510 + `bge-reranker-v2-m3-Q8_0` (spec page §6): the probe pair scores `-0.083 / -10.64`,
/// and a real candidate list spans about `-11.0 … 10.65`. An earlier `[0, 1]` range check
/// therefore rejected every answer a healthy server gives, and a working reranker read as "did
/// not start". Only finiteness is required here; that the server ranked THIS query is the
/// probe's ordering check, not a value range.
///
/// A server in the wrong dialect tends to answer 200 with an embedding-shaped body; that decodes
/// to "no `results` array" and is rejected here rather than accepted as a zero-scored pass.
///
/// `expected` is the number of documents the caller sent; every one of them must come back once.
fn decode_scores(body: &[u8], expected: usize) -> Result<Vec<f32>, String> {
    let parsed: serde_json::Value =
        serde_json::from_slice(body).map_err(|e| format!("malformed /v1/rerank response: {e}"))?;
    let results = parsed
        .get("results")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "response had no `results` array (wrong rerank dialect?)".to_string())?;
    let mut scores = vec![f32::NAN; expected];
    for item in results {
        let index =
            item.get("index")
                .and_then(serde_json::Value::as_u64)
                .ok_or_else(|| "a result had no integer `index`".to_string())? as usize;
        let score = item
            .get("relevance_score")
            .and_then(serde_json::Value::as_f64)
            .ok_or_else(|| "a result had no numeric `relevance_score`".to_string())?;
        if index >= scores.len() {
            return Err(format!(
                "a result pointed at document {index}, but {} were sent",
                scores.len()
            ));
        }
        if !score.is_finite() {
            return Err(format!("relevance_score {score} is not finite"));
        }
        if !scores[index].is_nan() {
            return Err(format!("document {index} was scored twice"));
        }
        scores[index] = score as f32;
    }
    if let Some(missing) = scores.iter().position(|s| s.is_nan()) {
        return Err(format!("no score was returned for document {missing}"));
    }
    Ok(scores)
}

/// Where Jack's reranker server and its model live, once the install record resolves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RerankLocation {
    /// The GPU-preferred prebuilt `llama-server` (the same binary the embedder tier uses).
    pub bin: PathBuf,
    /// The CPU engine when the install shipped a separate one.
    pub cpu_bin: Option<PathBuf>,
    /// The pinned reranker GGUF.
    pub gguf: PathBuf,
}

impl RerankLocation {
    /// Build a location from known paths (tests, and callers that resolved the record themselves).
    #[must_use]
    pub fn new(bin: impl Into<PathBuf>, gguf: impl Into<PathBuf>) -> Self {
        Self {
            bin: bin.into(),
            cpu_bin: None,
            gguf: gguf.into(),
        }
    }

    /// The binary a tier launches: the CPU engine for the CPU tier when the install shipped one.
    #[must_use]
    pub fn bin_for(&self, tier: EmbedTier) -> &Path {
        match tier {
            EmbedTier::Cpu => self.cpu_bin.as_deref().unwrap_or(&self.bin),
            _ => &self.bin,
        }
    }

    /// Find the reranker the way a running Jack sees it: the install record under
    /// `<jack-exe>/../etc/jack/rerank-engine.json`.
    ///
    /// Deliberately **no** new environment override: the self-map artifact scans `JACK_*` literals,
    /// and the record is the install's own answer. A missing record is a named reason — never a
    /// guessed path — and the caller falls back to SAGE's managed CPU sidecar.
    ///
    /// # Errors
    ///
    /// A named reason when the record is absent/malformed or names files that are not there.
    pub fn locate() -> Result<Self, String> {
        let exe = std::env::current_exe()
            .map_err(|e| format!("could not locate jack's own executable: {e}"))?;
        let dir = exe.parent().ok_or_else(|| {
            "jack's executable has no parent directory to resolve the reranker record".to_string()
        })?;
        Self::locate_from(dir)
    }

    /// Find the reranker from an executable directory, reading only the install record. Split out
    /// from [`Self::locate`] so the record rule is provable without touching the real env.
    ///
    /// # Errors
    ///
    /// A named reason when the record is absent/malformed or names files that are not there.
    pub fn locate_from(exe_dir: &Path) -> Result<Self, String> {
        let manifest = exe_dir.join(MANIFEST_REL);
        if !manifest.is_file() {
            return Err(format!(
                "no local reranker record at {} (the installer skipped it, or this install \
                 predates it)",
                manifest.display()
            ));
        }
        let text = std::fs::read_to_string(&manifest)
            .map_err(|e| format!("read {}: {e}", manifest.display()))?;
        let record: InstallRecord = serde_json::from_str(&text)
            .map_err(|e| format!("parse {}: {e}", manifest.display()))?;
        // Paths in the record are relative to the install prefix, i.e. `<exe_dir>/..`.
        let prefix = exe_dir.parent().unwrap_or(exe_dir);
        let (bin, cpu_bin) = pick_engines(&record.engines, prefix)
            .map_err(|e| format!("{}: {e}", manifest.display()))?;
        Self {
            bin,
            cpu_bin,
            gguf: resolve(prefix, record.model.path.as_str()),
        }
        .verified()
    }

    /// Assert both files exist, naming the missing one. A record that points at nothing is a loud
    /// failure, not a server Jack pretends to have.
    fn verified(self) -> Result<Self, String> {
        if !self.bin.is_file() {
            return Err(format!(
                "the reranker's llama-server is missing at {} (install may have been skipped)",
                self.bin.display()
            ));
        }
        if !self.gguf.is_file() {
            return Err(format!(
                "the pinned reranker GGUF is missing at {} (install may have been skipped)",
                self.gguf.display()
            ));
        }
        Ok(self)
    }
}

/// A running Jack-owned reranker server.
///
/// Dropping it `kill` + `wait`s the child, so a server that never gets handed to the node's reaper
/// cannot leak. [`Self::stop`] returns the reaped status explicitly.
#[derive(Debug)]
pub struct LocalRerankServer {
    child: Option<Child>,
    tier: EmbedTier,
    /// Base URL (`http://127.0.0.1:<port>`), without the `/v1/rerank` path.
    url: String,
    port: u16,
    model: String,
    log: PathBuf,
    /// Time from spawn to the first answered rerank probe — the **cold** number (model load and
    /// engine warm-up included). The readiness probe is discarded as a timing witness; this is
    /// reported labelled `cold` only, never as the budget check.
    startup: Duration,
    /// The measured **warm** ten-document rerank, taken after the readiness probe has already
    /// loaded the model and answered once. This is the number compared with SAGE's rerank budget:
    /// the operator's first Vulkan probe took 5,463 ms while a warm call was ~750 ms, so a cold
    /// start must not be presented as the steady cost.
    warm: Duration,
}

impl LocalRerankServer {
    /// Start **one** tier (the placement's chosen one) and wait for a real rerank answer.
    ///
    /// The caller decides GPU vs CPU; there is no silent GPU → CPU retry here, because a GPU plan
    /// that fails readiness must return to SAGE's managed CPU sidecar rather than leave a second
    /// server to be discovered. The child is reaped on failure.
    ///
    /// # Errors
    ///
    /// The spawn/readiness reason. The child is always killed and waited before returning it.
    pub fn start_tier<P: RerankProbe>(
        loc: &RerankLocation,
        tier: EmbedTier,
        probe: &P,
        timeout: Duration,
        log: &Path,
    ) -> Result<Self, String> {
        let port = pick_rerank_port()?;
        let url = format!("http://127.0.0.1:{port}");
        let started = Instant::now();
        let mut child = spawn(loc, tier, port, log)?;
        match wait_ready(&mut child, &url, probe, timeout) {
            Ok(()) => {
                let startup = started.elapsed();
                // The readiness pair above is the DISCARDED warm-up: it loaded the model and made
                // the engine answer once. Measure the shape a real SAGE recall sends (ten
                // documents) after it, so the budget number is warm. A cold first answer must not
                // be reported as the steady check (#505).
                let warm_started = Instant::now();
                match probe.rerank_many(&url, JACK_MODEL) {
                    Ok(_) => Ok(Self {
                        child: Some(child),
                        tier,
                        url,
                        port,
                        model: JACK_MODEL.to_string(),
                        log: log.to_path_buf(),
                        startup,
                        warm: warm_started.elapsed(),
                    }),
                    Err(reason) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        Err(format!(
                            "answered the readiness probe but not a warm ten-document rerank: \
                             {reason}"
                        ))
                    }
                }
            }
            Err(reason) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(reason)
            }
        }
    }

    /// The tier actually serving (`gpu` or `cpu`).
    #[must_use]
    pub fn tier(&self) -> &'static str {
        self.tier.as_str()
    }

    /// The base URL to hand SAGE (`SAGE_RERANK_URL`).
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The dynamic loopback port this server bound (never [`MANAGED_PORT`]).
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The model label handed to SAGE (`SAGE_RERANK_MODEL`).
    #[must_use]
    pub fn model(&self) -> &str {
        &self.model
    }

    /// The child's pid, for the node's reaper.
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    /// The server log the recall witness reads (llama.cpp slot lines).
    #[must_use]
    pub fn log(&self) -> &Path {
        &self.log
    }

    /// Time from spawn to the first answered probe (the **cold** number, model load included).
    #[must_use]
    pub fn startup(&self) -> Duration {
        self.startup
    }

    /// The measured **warm** ten-document probe — the number compared with SAGE's rerank budget.
    #[must_use]
    pub fn warm(&self) -> Duration {
        self.warm
    }

    /// Has the child already exited? Used after SAGE's read-back, so a server the node booted
    /// alongside the managed sidecar (a 2 GB card) cannot stay reported as serving when it OOMed.
    pub fn exited(&mut self) -> Option<ExitStatus> {
        self.child.as_mut()?.try_wait().unwrap_or_default()
    }

    /// The tier in use, the cold first-answer latency, and the measured warm ten-document cost.
    ///
    /// Both numbers are labelled: the cold one includes model load and engine warm-up, and the warm
    /// one is the shape a real recall sends. Only the warm number is a budget check (the caller
    /// pairs it with [`warm_budget_line`]).
    #[must_use]
    pub fn report(&self) -> String {
        format!(
            "{}: cold readiness {} ms (model load included), warm 10-doc probe {} ms",
            self.tier.as_str(),
            self.startup.as_millis(),
            self.warm.as_millis()
        )
    }

    /// Hand the child to a caller that owns its own reaper (the node's pid+starttime teardown).
    pub fn into_child(mut self) -> Option<Child> {
        self.child.take()
    }

    /// `kill` + `wait` the child and return its reaped status.
    pub fn stop(mut self) -> Option<ExitStatus> {
        let mut child = self.child.take()?;
        let _ = child.kill();
        child.wait().ok()
    }
}

impl Drop for LocalRerankServer {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// The argv Jack launches, minus the program itself. Split out so the load-bearing flags are
/// asserted without a server.
#[must_use]
pub fn launch_args(gguf: &Path, tier: EmbedTier, port: u16) -> Vec<String> {
    let layers = match tier {
        EmbedTier::Cpu => CPU_LAYERS,
        _ => GPU_LAYERS,
    };
    vec![
        "--model".to_string(),
        gguf.display().to_string(),
        "--host".to_string(),
        "127.0.0.1".to_string(),
        "--port".to_string(),
        port.to_string(),
        "--embedding".to_string(),
        "--pooling".to_string(),
        "rank".to_string(),
        "--rerank".to_string(),
        "-ngl".to_string(),
        layers.to_string(),
        "-c".to_string(),
        CONTEXT_SIZE.to_string(),
    ]
}

/// A dynamic port for Jack's server, refusing SAGE's managed one.
///
/// `free_port` binds port 0 and reads the OS's choice; in principle that choice could be 8082,
/// which is SAGE's shared sidecar port. The exclusion makes "never 8082" a property of the code
/// rather than of the moment's port table.
///
/// # Errors
///
/// No free port after [`PORT_ATTEMPTS`] tries, with the reason.
pub fn pick_rerank_port() -> Result<u16, String> {
    const PORT_ATTEMPTS: u32 = 16;
    for _ in 0..PORT_ATTEMPTS {
        let port = free_port()?;
        if is_acceptable_rerank_port(port) {
            return Ok(port);
        }
    }
    Err(format!(
        "could not pick a reranker port other than SAGE's managed {MANAGED_PORT} after \
         {PORT_ATTEMPTS} attempts"
    ))
}

/// Whether a dynamic port may be used for Jack's reranker. Split out so the exclusion is a pure
/// unit test rather than a property of the host's port table.
#[must_use]
pub fn is_acceptable_rerank_port(port: u16) -> bool {
    port != MANAGED_PORT
}

/// Spawn `llama-server` on one loopback port, with its stderr appended to `log` so the recall
/// witness (`classify_log`) can read the node's own call outcomes.
///
/// On Linux the child carries `PR_SET_PDEATHSIG` (SIGKILL), the same backstop the embedder uses
/// (#489): a SIGKILLed Jack runs no teardown, and a 635 MB model must not outlive its owner. The
/// graceful path remains [`LocalRerankServer::stop`] / the node's pid+starttime teardown.
fn spawn(loc: &RerankLocation, tier: EmbedTier, port: u16, log: &Path) -> Result<Child, String> {
    let bin = loc.bin_for(tier);
    let mut command = Command::new(bin);
    command
        .args(launch_args(&loc.gguf, tier, port))
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
    {
        Ok(file) => {
            command.stderr(Stdio::from(file));
        }
        Err(_) => {
            command.stderr(Stdio::null());
        }
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: the hook runs between `fork` and `exec`, where only async-signal-safe calls are
        // allowed. `prctl`/`getppid` are single syscalls and `_exit` is async-signal-safe.
        unsafe {
            command.pre_exec(|| {
                if libc::prctl(
                    libc::PR_SET_PDEATHSIG,
                    libc::SIGKILL as libc::c_ulong,
                    0,
                    0,
                    0,
                ) != 0
                {
                    libc::_exit(127);
                }
                if libc::getppid() == 1 {
                    libc::_exit(126);
                }
                Ok(())
            });
        }
    }
    command.spawn().map_err(|e| {
        format!(
            "could not start {} ({} reranker tier): {e}",
            bin.display(),
            tier.as_str()
        )
    })
}

/// Poll the probe until the server answers, exits, or the timeout elapses.
fn wait_ready<P: RerankProbe>(
    child: &mut Child,
    url: &str,
    probe: &P,
    timeout: Duration,
) -> Result<(), String> {
    let started = Instant::now();
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!(
                "the reranker server exited before answering the probe ({status})"
            ));
        }
        match probe.rerank(url, JACK_MODEL) {
            Ok(_) => return Ok(()),
            Err(reason) => {
                // Not-yet-ready is the loop's business; an ANSWER in the wrong dialect or the
                // wrong order is the server's, so fail at once instead of burning the timeout.
                if reason.starts_with("response had no")
                    || reason.starts_with("a result had")
                    || reason.starts_with("the results do not order")
                {
                    return Err(reason);
                }
                if started.elapsed() >= timeout {
                    return Err(format!(
                        "did not answer a rerank probe within {timeout:?} (last: {reason})"
                    ));
                }
            }
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

/// POST the dashboard's manual reranker settings, **signed as the node's operator identity**.
///
/// This route is the only supported headless way to clear an EXISTING stored `reranker_managed=1`
/// preference. The node's check is `isCEREBRUMOperatorRequest`: the request must carry
/// `X-Agent-ID` equal to the node's own `NodeOperatorAgentID` (the CEREBRUM Root identity, whose
/// key lives at `<SAGE_HOME>/agent.key`) with a valid SAGE signature. Jack's **companion** key
/// (`agents/jack/agent.key`) is an ordinary agent, not the operator, and is refused 403. The body
/// is what the dashboard form saves:
/// `{"enabled":true,"url":…,"model":…,"kind":"llamacpp"}` (or `{"enabled":false}` to turn it off).
/// A successful save probes the URL, stops SAGE's managed sidecar, and writes `reranker_managed=0`,
/// which is what makes the stored preference agree with the env triple on the next boot.
///
/// A FRESH node does not need this call at all: nothing writes `reranker_managed=1` except
/// `POST …/setup/start`, so the unmanaged path must never call that route. The caller verifies the
/// node's own report either way.
///
/// # Errors
///
/// A transport/signing reason, or the HTTP status (the caller also reads the node's reports back).
pub fn post_reranker_settings(
    addr: &str,
    key_path: &Path,
    enabled: bool,
    endpoint: Option<(&str, &str)>,
    timeout: Duration,
) -> Result<(u16, String), String> {
    let body = match endpoint {
        Some((url, model)) if enabled => json!({
            "enabled": true,
            "url": url,
            "model": model,
            "kind": KIND_LLAMACPP,
        }),
        _ => json!({ "enabled": false }),
    };
    let payload =
        serde_json::to_vec(&body).map_err(|e| format!("encode reranker settings: {e}"))?;
    let seed = std::fs::read(key_path)
        .map_err(|e| format!("read the SAGE client key at {}: {e}", key_path.display()))?;
    let signer = crate::wire::SageSigner::from_seed(&seed)
        .map_err(|e| format!("sign the reranker settings: {e}"))?;
    let signed = signer
        .sign("POST", SETTINGS_PATH, &payload)
        .map_err(|e| format!("sign the reranker settings: {e}"))?;
    let headers = vec![
        ("Content-Type".to_string(), "application/json".to_string()),
        ("X-Agent-Id".to_string(), signed.agent_id),
        ("X-Nonce".to_string(), signed.nonce),
        ("X-Timestamp".to_string(), signed.timestamp.to_string()),
        ("X-Signature".to_string(), signed.signature),
    ];
    let url = format!("http://{addr}{SETTINGS_PATH}");
    let response = http::request_timeout(&url, "POST", &headers, &payload, timeout)?;
    Ok((response.status, response.body_text()))
}

/// What SAGE's sidecar log says happened to the calls appended during one recall's window.
///
/// The classification reads ONLY the lines appended after an offset the caller took before issuing
/// the recall, so startup probes and earlier recalls cannot leak in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RerankCall {
    /// A task finished (`slot release: … stop processing:`).
    Completed,
    /// The node abandoned its call (`stop: cancel task`) — its deadline fired, recall kept RRF.
    Cancelled,
    /// Both lines appear in the window: two recalls overlapped, so attribution is impossible.
    Mixed,
    /// A task started but has not produced either terminal line yet.
    InFlight,
    /// No task touched the reranker in the window.
    NoCall,
}

/// Classify the lines appended to the sidecar log during one recall.
#[must_use]
pub fn classify_log(tail: &str) -> RerankCall {
    let mut completed = false;
    let mut cancelled = false;
    let mut started = false;
    for line in tail.lines() {
        // Measured b11510 default-verbosity lines (the same llama.cpp in SAGE's sidecar).
        if line.contains("stop: cancel task") {
            cancelled = true;
        } else if line.contains("release:") && line.contains("stop processing:") {
            completed = true;
        } else if line.contains("new prompt") || line.contains("launch_slot_") {
            started = true;
        }
    }
    match (completed, cancelled) {
        (true, true) => RerankCall::Mixed,
        (false, true) => RerankCall::Cancelled,
        (true, false) => RerankCall::Completed,
        (false, false) if started => RerankCall::InFlight,
        (false, false) => RerankCall::NoCall,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn score_decoder_requires_one_finite_score_per_document() {
        let ok = decode_scores(
            br#"{"results":[{"index":0,"relevance_score":0.93},
                            {"index":1,"relevance_score":0.02}]}"#,
            2,
        )
        .expect("sane set");
        assert!((ok[0] - 0.93).abs() < 1e-6);
        assert!((ok[1] - 0.02).abs() < 1e-6);

        let embedding_shape =
            decode_scores(br#"{"data":[{"embedding":[0.1,0.2]}]}"#, 1).unwrap_err();
        assert!(
            embedding_shape.contains("no `results` array"),
            "{embedding_shape}"
        );

        // The measured b11510 answer for the probe pair: raw logits, negative, never a
        // probability. This is the exact shape that used to be rejected as "out of range".
        let measured = decode_scores(
            br#"{"results":[{"index":0,"relevance_score":-0.08315254747867584},
                            {"index":1,"relevance_score":-10.643598556518555}]}"#,
            2,
        )
        .expect("raw logits are a sane set");
        assert!(measured[0] > measured[1], "{measured:?}");
        let wide = decode_scores(
            br#"{"results":[{"index":0,"relevance_score":10.65},
                            {"index":1,"relevance_score":-11.04}]}"#,
            2,
        )
        .expect("the measured full-range scores are accepted");
        assert!(wide[0] > wide[1], "{wide:?}");

        let missing =
            decode_scores(br#"{"results":[{"index":0,"relevance_score":0.5}]}"#, 2).unwrap_err();
        assert!(
            missing.contains("no score was returned for document 1"),
            "{missing}"
        );

        let wrong_index =
            decode_scores(br#"{"results":[{"index":2,"relevance_score":0.5}]}"#, 2).unwrap_err();
        assert!(
            wrong_index.contains("pointed at document 2"),
            "{wrong_index}"
        );

        let twice = decode_scores(
            br#"{"results":[{"index":0,"relevance_score":-1.0},
                            {"index":0,"relevance_score":-2.0}]}"#,
            2,
        )
        .unwrap_err();
        assert!(twice.contains("scored twice"), "{twice}");

        let not_numeric =
            decode_scores(br#"{"results":[{"index":0,"relevance_score":"high"}]}"#, 1).unwrap_err();
        assert!(
            not_numeric.contains("no numeric `relevance_score`"),
            "{not_numeric}"
        );
    }

    #[test]
    fn a_probe_that_does_not_rank_the_documents_is_rejected() {
        // Right shape, wrong order: the unrelated sentence outranks the one naming the probe, so
        // the server is not ranking this query (swapped arguments, ignored query, wrong model).
        let url = serve_once(
            r#"{"results":[{"index":0,"relevance_score":-10.64},
                            {"index":1,"relevance_score":-0.083}]}"#,
        );
        let err = HttpRerankProbe
            .rerank(&url, MANAGED_MODEL)
            .expect_err("an unranked pair must not pass the probe");
        assert!(err.contains("do not order the probe documents"), "{err}");

        // Equal scores are not evidence of ranking either.
        let tied = serve_once(
            r#"{"results":[{"index":0,"relevance_score":-3.0},
                            {"index":1,"relevance_score":-3.0}]}"#,
        );
        let err = HttpRerankProbe
            .rerank(&tied, MANAGED_MODEL)
            .expect_err("a tie is not a ranking");
        assert!(err.contains("do not order the probe documents"), "{err}");
    }

    #[test]
    fn the_sidecar_log_says_finished_or_cancelled() {
        // MEASURED b11510 lines, default verbosity 3. A twenty-document call that the node lets
        // run: one release per slot task.
        let finished = "\
0.03.592.154 I slot      release: id  2 | task 1 | stop processing: n_tokens = 41, truncated = 0
0.03.593.354 I slot      release: id  3 | task 0 | stop processing: n_tokens = 190, truncated = 0
";
        assert_eq!(classify_log(finished), RerankCall::Completed);

        // The MEASURED fallback: a twenty-document call the node abandoned at its 2000 ms deadline
        // (proxy wall 2011.6 ms, client_cancelled). llama.cpp logs one cancel per batch task.
        let cancelled = "\
11.17.037.713 I slot   operator(): id  0 | task 20 | new prompt, n_ctx_slot = 2048, n_keep = 0, task.n_tokens = 30
11.19.049.420 W srv          stop: cancel task, id_task = 37
11.19.049.461 W srv          stop: cancel task, id_task = 36
";
        assert_eq!(classify_log(cancelled), RerankCall::Cancelled);

        // A window that holds one of each cannot be attributed to a single recall.
        assert_eq!(
            classify_log(&format!("{finished}{cancelled}")),
            RerankCall::Mixed
        );

        // A task that started and has produced no terminal line yet (a long prompt logs
        // `launch_slot_` rather than `new prompt`), and a window with no call at all.
        assert_eq!(
            classify_log("5.43.808.553 I slot launch_slot_: id  1 | task 512 | processing task\n"),
            RerankCall::InFlight
        );
        assert_eq!(classify_log(""), RerankCall::NoCall);
        assert_eq!(
            classify_log("0.00.100.344 I srv  llama_server: initializing ...\n"),
            RerankCall::NoCall
        );
    }

    #[test]
    fn real_stub_server_answers_the_llamacpp_shape() {
        let url = serve_once(
            r#"{"results":[{"index":0,"relevance_score":0.9},{"index":1,"relevance_score":0.1}]}"#,
        );
        let scores = HttpRerankProbe
            .rerank(&url, MANAGED_MODEL)
            .expect("stub answers");
        assert_eq!(scores.len(), 2);
        assert!(scores[0] > scores[1]);
    }

    /// Serve exactly one JSON response and return the base URL (no path).
    fn serve_once(body: &str) -> String {
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            let _ = sock.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = sock.set_write_timeout(Some(Duration::from_secs(2)));
            let mut scratch = [0u8; 4096];
            // Drain the request, then write, half-close and drain to EOF (FIN, never RST).
            let mut request = Vec::new();
            let mut head_end = None;
            let mut body_len = 0usize;
            while request.len() < 64 * 1024 {
                match sock.read(&mut scratch) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&scratch[..n]),
                }
                if head_end.is_none() {
                    if let Some(pos) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        head_end = Some(pos + 4);
                        body_len = content_length(&request[..pos]);
                    }
                }
                if let Some(end) = head_end {
                    if request.len() >= end + body_len {
                        break;
                    }
                }
            }
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
            let _ = sock.shutdown(std::net::Shutdown::Write);
            loop {
                match sock.read(&mut scratch) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        });
        format!("http://127.0.0.1:{}", addr.port())
    }

    fn content_length(head: &[u8]) -> usize {
        let head = String::from_utf8_lossy(head);
        for line in head.split("\r\n").skip(1) {
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    return value.trim().parse().unwrap_or(0);
                }
            }
        }
        0
    }

    fn unique_scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jack-505-rerank-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The launch profile is the operator's measured one: the rank flags, the GPU offload and the
    /// 2048 context. A wrong flag here would start a server SAGE cannot route to.
    #[test]
    fn launch_argv_carries_the_rank_flags_and_the_gpu_offload() {
        let gpu = launch_args(Path::new("/models/bge.gguf"), EmbedTier::Gpu, 9502).join(" ");
        for expected in [
            "--model /models/bge.gguf",
            "--host 127.0.0.1",
            "--port 9502",
            "--embedding",
            "--pooling rank",
            "--rerank",
            "-ngl 99",
            "-c 2048",
        ] {
            assert!(gpu.contains(expected), "missing `{expected}`: {gpu}");
        }
        let cpu = launch_args(Path::new("/m.gguf"), EmbedTier::Cpu, 9503).join(" ");
        assert!(cpu.contains("-ngl 0"), "{cpu}");
    }

    /// SAGE's managed port is a sharing hazard; Jack's dynamic port must never be it.
    #[test]
    fn sages_managed_port_is_never_a_jack_reranker_port() {
        assert!(!is_acceptable_rerank_port(MANAGED_PORT));
        assert!(is_acceptable_rerank_port(MANAGED_PORT + 1));
        assert!(is_acceptable_rerank_port(1));
    }

    /// The install record is the reranker's own (`rerank-engine.json`), with the SAME engines as
    /// the embedder and the reranker GGUF. No new pin is read or invented.
    #[test]
    fn the_install_record_resolves_the_same_engines_and_the_reranker_gguf() {
        let dir = unique_scratch("record");
        let etc = dir.join("etc").join("jack");
        std::fs::create_dir_all(&etc).unwrap();
        std::fs::write(
            etc.join("rerank-engine.json"),
            r#"{"schema":1,"pin":"b11510",
                "model":{"path":"lib/jack/models/bge-reranker-v2-m3-Q8_0.gguf","sha256":"x","bytes":1},
                "engines":[{"backend":"vulkan","path":"lib/jack/llama/b11510/vulkan/llama-server"},
                           {"backend":"cpu","path":"lib/jack/llama/b11510/cpu/llama-server"}]}"#,
        )
        .unwrap();
        for p in [
            "lib/jack/llama/b11510/vulkan/llama-server",
            "lib/jack/llama/b11510/cpu/llama-server",
        ] {
            std::fs::create_dir_all(dir.join(p).parent().unwrap()).unwrap();
            std::fs::write(dir.join(p), b"bin").unwrap();
        }
        std::fs::create_dir_all(dir.join("lib/jack/models")).unwrap();
        std::fs::write(
            dir.join("lib/jack/models/bge-reranker-v2-m3-Q8_0.gguf"),
            b"g",
        )
        .unwrap();
        let exe_dir = dir.join("bin");
        std::fs::create_dir_all(&exe_dir).unwrap();
        let loc = RerankLocation::locate_from(&exe_dir).expect("record resolves");
        assert!(loc.gguf.ends_with("bge-reranker-v2-m3-Q8_0.gguf"));
        assert_eq!(loc.bin_for(EmbedTier::Gpu), loc.bin.as_path());
        assert!(loc.cpu_bin.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_absent_reranker_record_is_a_named_error_not_a_guess() {
        let dir = unique_scratch("absent");
        let err = RerankLocation::locate_from(&dir).unwrap_err();
        assert!(err.contains("no local reranker record"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A child that exits before answering is reported at once, not after the whole timeout.
    #[cfg(unix)]
    #[test]
    fn a_server_that_exits_before_answering_fails_readiness_immediately() {
        let mut child = Command::new("sh").arg("-c").arg("exit 3").spawn().unwrap();
        let started = Instant::now();
        let err = wait_ready(
            &mut child,
            "http://127.0.0.1:1",
            &HttpRerankProbe,
            Duration::from_secs(30),
        )
        .unwrap_err();
        assert!(err.contains("exited before answering"), "{err}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "an exited child must not burn the readiness window"
        );
    }

    /// The manual save is the only supported way to write `reranker_managed=0`; it lives behind the
    /// node's Ed25519 auth, so all four observed headers and the exact body are load-bearing.
    #[test]
    fn the_manual_save_is_signed_and_carries_the_endpoint() {
        let (addr, captured) = capture_one();
        let key = unique_scratch("key").join("agent.key");
        std::fs::write(&key, [7u8; 32]).unwrap();
        let (status, _) = post_reranker_settings(
            &addr,
            &key,
            true,
            Some(("http://127.0.0.1:9501", MANAGED_MODEL)),
            Duration::from_secs(3),
        )
        .expect("the manual save posts");
        assert_eq!(status, 200);

        let request = captured.recv().expect("captured request");
        assert!(
            request.starts_with("POST /v1/dashboard/settings/reranker HTTP/1.1\r\n"),
            "{request}"
        );
        for header in [
            "X-Agent-Id: ",
            "X-Nonce: ",
            "X-Timestamp: ",
            "X-Signature: ",
        ] {
            assert!(request.contains(header), "missing {header}: {request}");
        }
        // The agent id is derived from the key the caller supplied — the node compares it with its
        // own NodeOperatorAgentID, so signing with the wrong (companion) key is the #505 403.
        let expected_id = crate::wire::SageSigner::from_seed(&[7u8; 32])
            .expect("seed")
            .agent_id()
            .to_string();
        assert!(
            request.contains(&format!("X-Agent-Id: {expected_id}\r\n")),
            "the save must carry the operator key's agent id: {request}"
        );
        assert!(request.contains("\"enabled\":true"), "{request}");
        assert!(request.contains("\"kind\":\"llamacpp\""), "{request}");
        assert!(
            request.contains("\"url\":\"http://127.0.0.1:9501\""),
            "{request}"
        );
        let _ = std::fs::remove_dir_all(key.parent().unwrap());
    }

    /// Turning the manual endpoint off is the fallback: one field, so no stale URL/model survives.
    #[test]
    fn the_disabling_save_sends_only_enabled_false() {
        let (addr, captured) = capture_one();
        let key = unique_scratch("key-off").join("agent.key");
        std::fs::write(&key, [9u8; 32]).unwrap();
        let _ = post_reranker_settings(&addr, &key, false, None, Duration::from_secs(3));
        let request = captured.recv().expect("captured request");
        assert!(request.contains("\"enabled\":false"), "{request}");
        assert!(!request.contains("\"url\""), "{request}");
        assert!(!request.contains("\"model\""), "{request}");
        let _ = std::fs::remove_dir_all(key.parent().unwrap());
    }

    /// The node can refuse the save (403, wrong operator identity / encryption). The status and
    /// body must come back intact so the caller can report it and fall back loudly instead of
    /// treating the refused write as a success.
    #[test]
    fn a_refused_settings_save_returns_its_status_and_body() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            let _ = sock.set_read_timeout(Some(Duration::from_secs(2)));
            let mut scratch = [0u8; 4096];
            let mut request = Vec::new();
            let mut head_end = None;
            let mut body_len = 0usize;
            // Drain the whole request before answering: a half-read body plus a close races the
            // client's write and can turn the expected 403 into a transport error.
            while request.len() < 64 * 1024 {
                match sock.read(&mut scratch) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&scratch[..n]),
                }
                if head_end.is_none() {
                    if let Some(pos) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        head_end = Some(pos + 4);
                        body_len = content_length(&request[..pos]);
                    }
                }
                if let Some(end) = head_end {
                    if request.len() >= end + body_len {
                        break;
                    }
                }
            }
            let body = "This CEREBRUM resource requires operator authority";
            let _ = sock.write_all(
                format!(
                    "HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\
                     Connection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            );
        });
        let key = unique_scratch("key-403").join("agent.key");
        std::fs::write(&key, [11u8; 32]).unwrap();
        let (status, body) = post_reranker_settings(
            &format!("127.0.0.1:{}", addr.port()),
            &key,
            true,
            Some(("http://127.0.0.1:9501", JACK_MODEL)),
            Duration::from_secs(3),
        )
        .expect("the refusal is a response, not a transport error");
        assert_eq!(status, 403);
        assert!(body.contains("operator authority"), "{body}");
        let _ = std::fs::remove_dir_all(key.parent().unwrap());
    }

    /// #505: the budget line is the WARM ten-document number, and it is labelled. A cold
    /// first-answer figure (the measured 5,463 ms Vulkan startup) must never wear this label.
    #[test]
    fn the_budget_line_names_the_warm_ten_document_probe() {
        let over = warm_budget_line(750, 2000);
        assert!(over.starts_with("warm 10-doc probe 750 ms"), "{over}");
        assert!(over.contains("vs SAGE_RERANK_TIMEOUT_MS=2000"), "{over}");
        let exceed = warm_budget_line(2500, 2000);
        assert!(exceed.contains("EXCEEDS"), "{exceed}");
        // A cold figure has a different label and is not produced by this helper.
        assert!(!over.contains("cold"), "{over}");
    }

    /// #505: `report()` keeps the cold and warm numbers apart and labels both.
    #[test]
    fn the_report_labels_cold_startup_and_the_warm_probe_separately() {
        let server = LocalRerankServer {
            child: None,
            tier: EmbedTier::Gpu,
            url: "http://127.0.0.1:9502".to_string(),
            port: 9502,
            model: JACK_MODEL.to_string(),
            log: PathBuf::from("/tmp/jack-rerankd.log"),
            startup: Duration::from_millis(5463),
            warm: Duration::from_millis(750),
        };
        let report = server.report();
        assert!(report.contains("cold readiness 5463 ms"), "{report}");
        assert!(report.contains("warm 10-doc probe 750 ms"), "{report}");
    }

    /// Serve exactly one request, answer 200, and hand the raw request text to the caller.
    fn capture_one() -> (String, std::sync::mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            let _ = sock.set_read_timeout(Some(Duration::from_secs(3)));
            let mut scratch = [0u8; 4096];
            let mut request = Vec::new();
            let mut head_end = None;
            let mut body_len = 0usize;
            while request.len() < 64 * 1024 {
                match sock.read(&mut scratch) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&scratch[..n]),
                }
                if head_end.is_none() {
                    if let Some(pos) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        head_end = Some(pos + 4);
                        body_len = content_length(&request[..pos]);
                    }
                }
                if let Some(end) = head_end {
                    if request.len() >= end + body_len {
                        break;
                    }
                }
            }
            let text = String::from_utf8_lossy(&request).into_owned();
            let _ = tx.send(text);
            let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}";
            let _ = sock.write_all(response.as_bytes());
        });
        (format!("127.0.0.1:{}", addr.port()), rx)
    }
}
