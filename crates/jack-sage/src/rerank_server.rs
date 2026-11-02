//! Local reranker tier for Jack's SAGE node (#436 S1).
//!
//! SAGE reranks hybrid-recall candidates only when `SAGE_RERANK_ENABLED` + `SAGE_RERANK_URL` are
//! set, and any rerank failure falls back to RRF ordering **silently**. The upstream default
//! dialect is TEI (`POST /rerank`); `SAGE_RERANK_KIND=llamacpp` selects llama.cpp's
//! `POST /v1/rerank` shape, which is what a local `llama-server` speaks. This module starts that
//! second server on loopback, the way [`embed_server`](crate::embed_server) starts the embedder:
//! the SAME installed prebuilt engines, one extra pinned GGUF, GPU → CPU by probe.
//!
//! The probe is a real rerank call, not a health ping: a server that answers HTTP but returns the
//! embedding shape (or a wrong-width result set) is rejected with the reason, so "started" cannot
//! mean "answers something else". The measured first-answer latency is reported next to SAGE's
//! `SAGE_RERANK_TIMEOUT_MS` budget so a slow model is visible rather than degrading every recall.
//!
//! Like the embedder this module is **spawning only**. Which env var carries the URL to the node,
//! the sentinel record, the stored-preference reconciliation and teardown live in
//! `jack-cli`'s `sage_node.rs`.

use crate::embed_server::{env_path, free_port, pick_engines, resolve, InstallRecord};
use crate::embed_tier::EmbedTier;
use crate::http;
use serde_json::json;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// The model label SAGE records (`SAGE_RERANK_MODEL`). llama.cpp ignores it (one model per
/// process); it is informational, and the upstream default keeps the node's `/health` comparable.
pub const MODEL_NAME: &str = "BAAI/bge-reranker-v2-m3";

/// The pinned reranker GGUF's GGUF path override; the pair rule is the embedder's — set BOTH this
/// and [`crate::embed_server::BIN_ENV`], or neither.
pub const GGUF_ENV: &str = "JACK_RERANK_GGUF";

/// The sidecar's own log file, relative to the node's config home.
///
/// llama.cpp at its DEFAULT verbosity (3) logs every slot task and logs a client disconnect as
/// `stop: cancel task` (measured on the pinned b11510: a twenty-document call the node abandoned at
/// its 2 s deadline produced sixteen such lines 2.012 s after the tasks started). That makes this
/// file the only in-band witness of whether the node's OWN rerank call finished or fell back —
/// the node's REST response carries neither a score nor a flag. The file is truncated on each
/// spawn, so its growth is bounded by one node's lifetime.
pub const LOG_FILE_NAME: &str = "rerank-sidecar.log";

/// The install record `install.sh` writes for the reranker, resolved from `<exe_dir>/..`.
const MANIFEST_REL: &str = "../etc/jack/rerank-engine.json";

/// How long a fresh server may take to answer its first rerank call. Model load dominates and is
/// tens of seconds for a 635 MB Q8_0 file on CPU.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(120);

/// Poll interval while waiting for readiness.
const POLL_INTERVAL: Duration = Duration::from_millis(200);

/// One probe call's socket budget. Short on purpose: the loopback child either answers a 2-document
/// rerank quickly or is still loading, and the caller's own startup timeout bounds the retries.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// The fixed query the readiness probe scores, constant so every tier is asked the SAME question.
const PROBE_QUERY: &str = "jack rerank tier probe";

/// The fixed documents: one that names the probe, one that cannot match it. A server that swaps
/// query and documents, or returns the embedding shape, cannot produce this result set.
const PROBE_DOCUMENTS: [&str; 2] = [
    "the pinned reranker answered the jack rerank tier probe",
    "an unrelated sentence about weather and trains",
];

/// Layers offloaded for the GPU tier (all of them), mirroring the embedder's profile.
const GPU_LAYERS: &str = "99";

/// Layers for the CPU tier.
const CPU_LAYERS: &str = "0";

/// Context size. A rerank request is one query plus a candidate list; 2048 covers SAGE's
/// oversample pool (top-K × 2, capped at 1000) without reserving more RAM than the tier needs.
const CONTEXT_SIZE: &str = "2048";

/// Where the reranker server and its model live, once found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RerankLocation {
    /// The GPU-preferred prebuilt `llama-server` (the SAME binary the embedder tier uses).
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

    /// The binary a tier launches.
    #[must_use]
    pub fn bin_for(&self, tier: EmbedTier) -> &Path {
        match tier {
            EmbedTier::Cpu => self.cpu_bin.as_deref().unwrap_or(&self.bin),
            _ => &self.bin,
        }
    }

    /// Find the reranker the way a running Jack sees it: the env pair
    /// (`JACK_LLAMA_SERVER_BIN` + [`GGUF_ENV`]) wins; otherwise the install record under
    /// `<jack-exe>/../etc/jack/rerank-engine.json`.
    ///
    /// # Errors
    ///
    /// A named reason — never a guessed path. "No reranker installed" is reported (recall then
    /// keeps RRF ordering), not invented.
    pub fn locate() -> Result<Self, String> {
        let bin = env_path(crate::embed_server::BIN_ENV);
        let gguf = env_path(GGUF_ENV);
        match (bin, gguf) {
            (Some(bin), Some(gguf)) => Self::new(bin, gguf).verified(),
            (None, None) => {
                let exe = std::env::current_exe()
                    .map_err(|e| format!("could not locate jack's own executable: {e}"))?;
                let dir = exe.parent().ok_or_else(|| {
                    "jack's executable has no parent directory to resolve the reranker record"
                        .to_string()
                })?;
                Self::locate_from(dir)
            }
            _ => Err(format!(
                "set BOTH {} and {GGUF_ENV}, or neither (one was set); refusing to mix an \
                 override with the install record",
                crate::embed_server::BIN_ENV
            )),
        }
    }

    /// Find the reranker from an executable directory, reading only the install record.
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

    /// Assert both files exist, naming the missing one.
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

/// A candidate that was tried and did not win, with the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    /// The tier that was skipped.
    pub tier: EmbedTier,
    /// Why (unreachable, an exited child, or a response that is not a llama.cpp rerank reply).
    pub reason: String,
}

/// Anything that can ask a reranker for scores — the real HTTP call, or a test double.
///
/// Returns one score per document position, or a human-readable reason. The shape/range checks
/// live in the implementation so a probe failure names what was wrong, not just "bad answer".
pub trait RerankProbe {
    /// Score [`PROBE_DOCUMENTS`] against [`PROBE_QUERY`] at `base_url` (e.g.
    /// `http://127.0.0.1:9501`; the probe appends `/v1/rerank`).
    ///
    /// # Errors
    ///
    /// Any transport or protocol failure, as a human-readable string.
    fn rerank(&self, base_url: &str, model: &str) -> Result<Vec<f32>, String>;
}

/// The real probe: one blocking `POST /v1/rerank` in llama.cpp's dialect.
#[derive(Debug, Clone, Copy, Default)]
pub struct HttpRerankProbe;

impl RerankProbe for HttpRerankProbe {
    fn rerank(&self, base_url: &str, model: &str) -> Result<Vec<f32>, String> {
        let url = format!("{}/v1/rerank", base_url.trim_end_matches('/'));
        let body = serde_json::to_vec(&json!({
            "model": model,
            "query": PROBE_QUERY,
            "documents": PROBE_DOCUMENTS,
        }))
        .map_err(|e| format!("encode rerank probe: {e}"))?;
        let headers = vec![("Content-Type".to_string(), "application/json".to_string())];
        let response = http::request_timeout(&url, "POST", &headers, &body, PROBE_TIMEOUT)?;
        if response.status != 200 {
            return Err(format!(
                "HTTP {} (a TEI /rerank or an embedding server does not answer this shape)",
                response.status
            ));
        }
        let scores = decode_scores(&response.body)?;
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
fn decode_scores(body: &[u8]) -> Result<Vec<f32>, String> {
    let expected = PROBE_DOCUMENTS.len();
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

/// Whether a probe reason means the server ANSWERED — wrongly — rather than "still loading".
///
/// Only transport failures and non-answers are worth retrying; a body in the wrong dialect or a
/// score set that does not order the probe documents is this server's final word, and retrying it
/// until the startup budget runs out would replace the real reason with a timeout.
fn is_fatal_probe_reason(reason: &str) -> bool {
    reason.starts_with("response had")
        || reason.starts_with("a result had")
        || reason.starts_with("the results do not order")
        || reason.starts_with("no score was returned")
}

/// A running local reranker, with the tier it serves and every loser's reason.
///
/// Dropping it `kill` + `wait`s the child, so a server that never gets handed to the node reaper
/// cannot leak.
#[derive(Debug)]
pub struct LocalRerankServer {
    /// The live child; `None` once stopped or handed off.
    child: Option<Child>,
    /// The tier actually serving.
    tier: EmbedTier,
    /// Base URL (`http://127.0.0.1:<port>`), without the `/v1/rerank` path.
    url: String,
    /// The model label sent with each request.
    model: String,
    /// Tiers tried and rejected before the winner.
    skipped: Vec<Skipped>,
    /// Time from spawn to the first answered probe (model load included).
    startup: Duration,
    /// The file the child's log was redirected to, when the caller wanted a witness.
    log: Option<PathBuf>,
}

impl LocalRerankServer {
    /// Start the first local tier that answers a sane rerank probe, GPU before CPU.
    ///
    /// `log` is where the child's stderr is written (created/truncated). Passing a path is what
    /// makes the node's own rerank calls observable later; `None` keeps the child silent.
    ///
    /// # Errors
    ///
    /// One reason naming every tier's rejection when neither came up.
    pub fn start<P: RerankProbe>(
        loc: &RerankLocation,
        probe: &P,
        log: Option<&Path>,
    ) -> Result<Self, String> {
        Self::start_within(loc, probe, STARTUP_TIMEOUT, log)
    }

    /// [`Self::start`] with an explicit readiness timeout (tests use a short one).
    ///
    /// # Errors
    ///
    /// As [`Self::start`].
    pub fn start_within<P: RerankProbe>(
        loc: &RerankLocation,
        probe: &P,
        timeout: Duration,
        log: Option<&Path>,
    ) -> Result<Self, String> {
        let mut skipped = Vec::new();
        for tier in [EmbedTier::Gpu, EmbedTier::Cpu] {
            let port = match free_port() {
                Ok(port) => port,
                Err(reason) => {
                    skipped.push(Skipped { tier, reason });
                    continue;
                }
            };
            let url = format!("http://127.0.0.1:{port}");
            let started = Instant::now();
            let mut child = match spawn(loc, tier, port, log) {
                Ok(child) => child,
                Err(reason) => {
                    skipped.push(Skipped { tier, reason });
                    continue;
                }
            };
            match wait_ready(&mut child, &url, probe, timeout) {
                Ok(()) => {
                    return Ok(Self {
                        child: Some(child),
                        tier,
                        url,
                        model: MODEL_NAME.to_string(),
                        skipped,
                        startup: started.elapsed(),
                        log: log.map(Path::to_path_buf),
                    });
                }
                Err(reason) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    skipped.push(Skipped { tier, reason });
                }
            }
        }
        let detail = skipped
            .iter()
            .map(|s| format!("{}: {}", s.tier.as_str(), s.reason))
            .collect::<Vec<_>>()
            .join("; ");
        Err(format!(
            "no local reranker tier answered a rerank probe ({detail})"
        ))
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

    /// The model label to hand SAGE (`SAGE_RERANK_MODEL`).
    #[must_use]
    pub fn model(&self) -> &str {
        &self.model
    }

    /// The child's pid, for the node's reaper.
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    /// Time from spawn to the first answered probe — compare with `SAGE_RERANK_TIMEOUT_MS` (a
    /// steady-state request is shorter; this is the load-inclusive worst case on this host).
    #[must_use]
    pub fn startup(&self) -> Duration {
        self.startup
    }

    /// The file the child's log is written to, when this server was started with a witness.
    #[must_use]
    pub fn log_path(&self) -> Option<&Path> {
        self.log.as_deref()
    }

    /// The tier in use and why every other candidate lost — always non-empty.
    #[must_use]
    pub fn report(&self) -> String {
        let mut parts = vec![format!(
            "{}: answered a llama.cpp rerank probe in {} ms",
            self.tier.as_str(),
            self.startup.as_millis()
        )];
        for s in &self.skipped {
            parts.push(format!("{}: {}", s.tier.as_str(), s.reason));
        }
        parts.join("; ")
    }

    /// Hand the child to a caller that owns its own reaper.
    pub fn into_child(mut self) -> Option<Child> {
        self.child.take()
    }

    /// Stop the server explicitly (`kill` + `wait`, so the child is reaped).
    pub fn stop(mut self) -> Option<std::process::ExitStatus> {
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

/// The argv this module launches, minus the program itself. Split out so the load-bearing flags
/// are asserted without a server.
fn launch_args(gguf: &Path, tier: EmbedTier, port: u16) -> Vec<String> {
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

/// Spawn `llama-server` on one loopback port. stdout is discarded like the node child's; stderr —
/// where llama.cpp writes its slot log — goes to `log` when the caller asked for a witness.
fn spawn(
    loc: &RerankLocation,
    tier: EmbedTier,
    port: u16,
    log: Option<&Path>,
) -> Result<Child, String> {
    let bin = loc.bin_for(tier);
    let mut cmd = Command::new(bin);
    cmd.args(launch_args(&loc.gguf, tier, port))
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    match log {
        Some(path) => {
            // The witness must never be the reason the tier fails to start: create the parent and
            // fall back to a silent child if the file cannot be opened.
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            // Truncate on EVERY spawn attempt: lines from a previous node must never sit in the
            // window a recall reads.
            if let Ok(file) = File::create(path) {
                cmd.stderr(Stdio::from(file));
            } else {
                cmd.stderr(Stdio::null());
            }
        }
        None => {
            cmd.stderr(Stdio::null());
        }
    }
    cmd.spawn().map_err(|e| {
        format!(
            "could not start {} ({} tier): {e}",
            bin.display(),
            tier.as_str()
        )
    })
}

/// The log file a sidecar writes under `home`, truncated at spawn when it is already oversized.
pub fn log_path(home: &Path) -> PathBuf {
    home.join(LOG_FILE_NAME)
}

/// What the reranker's own log says happened to the calls appended during one recall's window.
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
        // Measured b11510 default-verbosity lines (see LOG_FILE_NAME).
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
                "the server exited before answering the rerank probe ({status})"
            ));
        }
        match probe.rerank(url, MODEL_NAME) {
            Ok(_) => return Ok(()),
            Err(reason) => {
                // Not ready is the loop's business; a malformed ANSWER is the server's, so a
                // wrong-dialect response fails at once instead of burning the startup budget.
                if is_fatal_probe_reason(&reason) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn launch_argv_carries_the_rank_flags() {
        let joined = launch_args(Path::new("/models/bge.gguf"), EmbedTier::Gpu, 9502).join(" ");
        assert!(joined.contains("--model /models/bge.gguf"), "{joined}");
        assert!(joined.contains("--host 127.0.0.1"), "{joined}");
        assert!(joined.contains("--port 9502"), "{joined}");
        assert!(joined.contains("--embedding"), "{joined}");
        assert!(joined.contains("--pooling rank"), "{joined}");
        assert!(joined.contains("--rerank"), "{joined}");
        assert!(joined.contains("-ngl 99"), "{joined}");
        assert!(joined.contains("-c 2048"), "{joined}");
    }

    #[test]
    fn cpu_tier_runs_with_no_gpu_layers() {
        let joined = launch_args(Path::new("/m.gguf"), EmbedTier::Cpu, 9503).join(" ");
        assert!(joined.contains("-ngl 0"), "{joined}");
    }

    #[test]
    fn record_resolves_both_engines_and_the_reranker_gguf() {
        let dir = unique_scratch("record");
        let etc = dir.join("etc").join("jack");
        std::fs::create_dir_all(&etc).unwrap();
        std::fs::write(
            etc.join("rerank-engine.json"),
            r#"{"schema":1,"pin":"b11510",
                "model":{"path":"lib/jack/models/bge-reranker-v2-m3-Q8_0.gguf","sha256":"x","bytes":1},
                "engines":[{"backend":"vulkan","path":"lib/jack/llama/vulkan/llama-server"},
                           {"backend":"cpu","path":"lib/jack/llama/cpu/llama-server"}]}"#,
        )
        .unwrap();
        for p in [
            "lib/jack/llama/vulkan/llama-server",
            "lib/jack/llama/cpu/llama-server",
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
    fn absent_record_is_a_named_error_not_a_guess() {
        let dir = unique_scratch("absent");
        let err = RerankLocation::locate_from(&dir).unwrap_err();
        assert!(err.contains("no local reranker record"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn score_decoder_requires_one_finite_score_per_document() {
        let ok = decode_scores(
            br#"{"results":[{"index":0,"relevance_score":0.93},
                            {"index":1,"relevance_score":0.02}]}"#,
        )
        .expect("sane set");
        assert!((ok[0] - 0.93).abs() < 1e-6);
        assert!((ok[1] - 0.02).abs() < 1e-6);

        let embedding_shape = decode_scores(br#"{"data":[{"embedding":[0.1,0.2]}]}"#).unwrap_err();
        assert!(
            embedding_shape.contains("no `results` array"),
            "{embedding_shape}"
        );

        // The measured b11510 answer for the probe pair: raw logits, negative, never a
        // probability. This is the exact shape that used to be rejected as "out of range".
        let measured = decode_scores(
            br#"{"results":[{"index":0,"relevance_score":-0.08315254747867584},
                            {"index":1,"relevance_score":-10.643598556518555}]}"#,
        )
        .expect("raw logits are a sane set");
        assert!(measured[0] > measured[1], "{measured:?}");
        let wide = decode_scores(
            br#"{"results":[{"index":0,"relevance_score":10.65},
                            {"index":1,"relevance_score":-11.04}]}"#,
        )
        .expect("the measured full-range scores are accepted");
        assert!(wide[0] > wide[1], "{wide:?}");

        let missing =
            decode_scores(br#"{"results":[{"index":0,"relevance_score":0.5}]}"#).unwrap_err();
        assert!(
            missing.contains("no score was returned for document 1"),
            "{missing}"
        );

        let wrong_index =
            decode_scores(br#"{"results":[{"index":2,"relevance_score":0.5}]}"#).unwrap_err();
        assert!(
            wrong_index.contains("pointed at document 2"),
            "{wrong_index}"
        );

        let twice = decode_scores(
            br#"{"results":[{"index":0,"relevance_score":-1.0},
                            {"index":0,"relevance_score":-2.0}]}"#,
        )
        .unwrap_err();
        assert!(twice.contains("scored twice"), "{twice}");

        let not_numeric =
            decode_scores(br#"{"results":[{"index":0,"relevance_score":"high"}]}"#).unwrap_err();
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
            .rerank(&url, MODEL_NAME)
            .expect_err("an unranked pair must not pass the probe");
        assert!(err.contains("do not order the probe documents"), "{err}");
        assert!(
            is_fatal_probe_reason(&err),
            "the reason must stop the retry loop, not burn the budget: {err}"
        );

        // Equal scores are not evidence of ranking either.
        let tied = serve_once(
            r#"{"results":[{"index":0,"relevance_score":-3.0},
                            {"index":1,"relevance_score":-3.0}]}"#,
        );
        let err = HttpRerankProbe
            .rerank(&tied, MODEL_NAME)
            .expect_err("a tie is not a ranking");
        assert!(err.contains("do not order the probe documents"), "{err}");
    }

    #[test]
    fn real_stub_server_answers_the_llamacpp_shape() {
        let url = serve_once(
            r#"{"results":[{"index":0,"relevance_score":0.9},{"index":1,"relevance_score":0.1}]}"#,
        );
        let scores = HttpRerankProbe
            .rerank(&url, MODEL_NAME)
            .expect("stub answers");
        assert_eq!(scores.len(), 2);
        assert!(scores[0] > scores[1]);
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

    fn unique_scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jack436-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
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
}
