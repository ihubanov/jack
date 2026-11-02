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
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// The model label SAGE records (`SAGE_RERANK_MODEL`). llama.cpp ignores it (one model per
/// process); it is informational, and the upstream default keeps the node's `/health` comparable.
pub const MODEL_NAME: &str = "BAAI/bge-reranker-v2-m3";

/// The pinned reranker GGUF's GGUF path override; the pair rule is the embedder's — set BOTH this
/// and [`crate::embed_server::BIN_ENV`], or neither.
pub const GGUF_ENV: &str = "JACK_RERANK_GGUF";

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
        decode_scores(&response.body)
    }
}

/// Read `results[{index, relevance_score}]` from a llama.cpp rerank body and require a sane set:
/// one score for every document position, each finite and inside `[0, 1]` (bge's sigmoid output).
///
/// A server in the wrong dialect tends to answer 200 with an embedding-shaped body; that decodes
/// to "no `results` array" and is rejected here rather than accepted as a zero-scored pass.
fn decode_scores(body: &[u8]) -> Result<Vec<f32>, String> {
    let parsed: serde_json::Value =
        serde_json::from_slice(body).map_err(|e| format!("malformed /v1/rerank response: {e}"))?;
    let results = parsed
        .get("results")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "response had no `results` array (wrong rerank dialect?)".to_string())?;
    let mut scores = vec![f32::NAN; PROBE_DOCUMENTS.len()];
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
        if !score.is_finite() || !(0.0..=1.0).contains(&score) {
            return Err(format!(
                "relevance_score {score} is not a finite [0,1] score"
            ));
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
}

impl LocalRerankServer {
    /// Start the first local tier that answers a sane rerank probe, GPU before CPU.
    ///
    /// # Errors
    ///
    /// One reason naming every tier's rejection when neither came up.
    pub fn start<P: RerankProbe>(loc: &RerankLocation, probe: &P) -> Result<Self, String> {
        Self::start_within(loc, probe, STARTUP_TIMEOUT)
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
            let mut child = match spawn(loc, tier, port) {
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

/// Spawn `llama-server` on one loopback port, output discarded like the node child's.
fn spawn(loc: &RerankLocation, tier: EmbedTier, port: u16) -> Result<Child, String> {
    let bin = loc.bin_for(tier);
    Command::new(bin)
        .args(launch_args(&loc.gguf, tier, port))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| {
            format!(
                "could not start {} ({} tier): {e}",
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
                "the server exited before answering the rerank probe ({status})"
            ));
        }
        match probe.rerank(url, MODEL_NAME) {
            Ok(_) => return Ok(()),
            Err(reason) => {
                // Not ready is the loop's business; a malformed ANSWER is the server's, so a
                // wrong-dialect response fails at once instead of burning the startup budget.
                if reason.starts_with("response had no") || reason.starts_with("a result had") {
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

        let out_of_range =
            decode_scores(br#"{"results":[{"index":0,"relevance_score":7.5}]}"#).unwrap_err();
        assert!(
            out_of_range.contains("not a finite [0,1] score"),
            "{out_of_range}"
        );

        let missing =
            decode_scores(br#"{"results":[{"index":0,"relevance_score":0.5}]}"#).unwrap_err();
        assert!(
            missing.contains("no score was returned for document 1"),
            "{missing}"
        );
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
