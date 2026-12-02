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
//!   a llama.cpp server itself on a **dynamic** loopback port (never 8082), with `-ngl 99`, and
//!   gets a real rerank answer. On a CUDA device it launches Ollama's bundled engine with the
//!   CUDA backend environment (the operator measured ~750 ms warm on the MX130 vs 2,556 ms on the
//!   prebuilt Vulkan engine); a FRESH SAGE home has no Ollama yet, so the install record's pinned
//!   `cuda/` prebuilt is the next candidate; Vulkan is the fallback and CPU the last resort. The
//!   start is two-phase ([`WarmingRerank`]): the URL is handed to the node as soon as the child is
//!   spawned, and readiness plus the warm budget check run in the caller's background thread. An
//!   engine whose warm ten-document probe exceeds `SAGE_RERANK_TIMEOUT_MS` is killed and the next
//!   candidate is tried. SAGE is then pointed at the winner as a **manual/unmanaged** endpoint:
//!   the env triple at node spawn plus the dashboard's signed settings route (which writes
//!   `reranker_managed=0` and the stored endpoint), verified from the node's effective settings
//!   report.
//!   Jack owns start/stop for this server; `stop`/teardown reaps it by pid + start time.
//!
//! This module keeps the one probe worth sharing: a real rerank call in llama.cpp's dialect
//! (`POST /v1/rerank`). A server that answers HTTP but returns the embedding shape, a wrong-width
//! result set, or an unordered pair is rejected with the reason, so "running" cannot mean "answers
//! something else". The measured latency is reported beside SAGE's `SAGE_RERANK_TIMEOUT_MS` budget
//! so a slow model is visible rather than silently degrading every recall.

use crate::embed_server::{free_port, is_gpu_backend, resolve, InstallRecord};
use crate::embed_tier::EmbedTier;
use crate::http;
use crate::placement::{classify_load, LoadCheck, Target};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// The loopback port SAGE's managed sidecar binds (`internal/rerankd.DefaultPort`).
pub const MANAGED_PORT: u16 = 8082;

/// The sidecar log SAGE writes under its own home (`<SAGE_HOME>/rerankd.log`).
pub const SIDECAR_LOG: &str = "rerankd.log";

/// The pid record SAGE's `rerankd` writes under its own home (`<SAGE_HOME>/rerankd.pid`) when it
/// **spawns** the managed sidecar. It is the adopt-or-spawn identity across node restarts, and it
/// is the ownership witness: a sidecar another install started has no live record under THIS
/// SAGE home (#509).
pub const RERANK_PID_FILE: &str = "rerankd.pid";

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
/// The TEI dialect SAGE selects with `SAGE_RERANK_KIND=tei` (`POST /rerank` with
/// `{query,texts}`, answering a bare `[{index,score}]` array). The shared KAI endpoint at
/// `172.30.40.9:9501` speaks this shape, whatever request body it is handed.
pub const KIND_TEI: &str = "tei";

/// The remote reranker's wire dialect (#676 follow-up).
///
/// The dialect is not cosmetic: the same healthy endpoint answers one shape or the other, and a
/// decoder for the wrong one rejects every answer as "wrong rerank dialect?". Default
/// [`Self::LlamaCpp`] so an install that only sets `JACK_RERANK_URL` behaves exactly as #676
/// shipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RerankKind {
    /// llama.cpp: `POST /v1/rerank`, `{model,query,documents}`,
    /// `{results:[{index,relevance_score}]}`.
    #[default]
    LlamaCpp,
    /// TEI: `POST /rerank`, `{query,texts}`, `[{index,score}]`.
    Tei,
}

impl RerankKind {
    /// Parse the operator's spelling. Only `tei` selects TEI; anything else (including the
    /// historical `managed`) keeps the llama.cpp default, so a typo cannot silently change an
    /// existing install's dialect.
    #[must_use]
    pub fn from_value(raw: &str) -> Self {
        if raw.trim().eq_ignore_ascii_case(KIND_TEI) {
            Self::Tei
        } else {
            Self::LlamaCpp
        }
    }

    /// The value written to `SAGE_RERANK_KIND` and recorded in the sentinel.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LlamaCpp => KIND_LLAMACPP,
            Self::Tei => KIND_TEI,
        }
    }
}

/// Ollama's CPU runner name (`OLLAMA_LLM_LIBRARY=cpu`). The same operator override the judge
/// already honours selects the reranker's CPU engine here.
const CPU_ENGINE_LABEL: &str = "cpu";

/// The install record `install.sh` writes for the reranker, resolved from `<exe_dir>/..`. The
/// scheduler's engine list and GGUF are the SAME verified assets as the embedder's; only the model
/// differs, so no new pin is invented here.
pub const MANIFEST_REL: &str = "../etc/jack/rerank-engine.json";

/// How long a fresh server may take to answer its first rerank call (model load dominates).
pub const STARTUP_TIMEOUT: Duration = Duration::from_secs(120);

/// How long the SESSION path waits for a spawned engine to become ready AND meet the warm budget
/// before detaching the rest to a background thread (#505 gap 3).
///
/// This is a bound, not the model's cost: a warm page cache answers well inside it, so the common
/// start finishes synchronously; the measured cold CUDA load (33,979 ms) does not, so a slow cold
/// start never stalls a turn. A bounded 3 s is the tradeoff between "the reranker is usable now"
/// and "a first run after install does not wait for the model".
pub const READY_GRACE: Duration = Duration::from_secs(3);

/// Poll interval while waiting for readiness.
pub const POLL_INTERVAL: Duration = Duration::from_millis(200);

/// How many times a spawn is retried on a fresh port when the child dies before answering.
///
/// `free_port` releases the port it probed before the child can bind it, so a concurrent process
/// can take it inside that window (#575). Retrying on a new port is the only fix that does not
/// require holding the port across the child's `bind`.
const PORT_COLLISION_RETRIES: u32 = 3;

/// Whether a readiness failure is the loopback-port collision of #575 rather than a real fatal.
///
/// The signature is a child that exited BEFORE answering anything at all: its `bind` failed because
/// another process held the port `free_port` had just released. A genuine failure — wrong dialect,
/// missing binary, an engine that answered and then exceeded the budget — never looks like this, so
/// this predicate cannot absorb a real rejection.
fn is_port_collision(reason: &str) -> bool {
    reason.starts_with("the reranker server exited before answering the probe")
}

/// `ETXTBSY` from `execve` — the write fd reaching the exec.
const ETXTBSY: i32 = 26;

/// How many times [`spawn`] retries a **transient** `ETXTBSY` before reporting it. With the
/// doubling backoff below that is five sleeps (~155 ms) — far inside [`READY_GRACE`] (3 s) and
/// [`STARTUP_TIMEOUT`] (120 s), so a busy binary can never eat the caller's readiness window.
const ETXTBSY_RETRIES: u32 = 5;

/// #665: how many `execve` refusals [`spawn`] has had, process-wide.
///
/// Only bumped on a REFUSED attempt, so a healthy spawn touches it not at all. It exists so a test
/// can synchronise on the product's own behaviour instead of guessing a wall-clock delay: the
/// release that clears a planted writer is fired when this count moves, which is the first moment
/// the retry is actually under way.
static BUSY_REFUSALS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Whether a spawn error is the transient `ETXTBSY` ("Text file busy") of #575, and only that.
///
/// `execve` refuses a target that still has a write end open somewhere — an installer replacing
/// the engine binary, or a sibling `fork` inheriting a write descriptor before its own `exec`. The
/// refusal clears the moment that writer closes, so it is a retry signal and nothing else. Every
/// other error (a missing binary, an absent interpreter, a permission denial) is a real answer
/// about the engine and must surface on the FIRST attempt.
fn is_transient_busy(err: &std::io::Error) -> bool {
    err.raw_os_error() == Some(ETXTBSY)
}

/// #665: the seam that rules out the other producer of a transient `ETXTBSY` — a concurrent `fork`.
///
/// The retry above is a backoff, so it only wins while the refusal CLEARS inside ~155 ms. A writer
/// that is a `File` this thread drops clears that fast, but `fork()` copies every descriptor: a
/// child on another thread parked between `fork` and `execve` holds its copy until that `execve`,
/// and `O_CLOEXEC` closes it only THERE — *after* the kernel's `ETXTBSY` check (`fs/exec.c` reads
/// the count before the close-on-exec pass). Dropping the parent's handle therefore cannot shorten
/// that window, which is why #665's flake survived a releaser firing well inside the budget:
/// measured on Linux, the inode stays busy **1456 ms** past the parent's close with a forked
/// sibling parked pre-exec, and stays busy that long with `O_CLOEXEC` set too.
///
/// `std::sync::Mutex` is `const`-constructible, so [`spawn`] takes it on the PRODUCT path at no
/// initialisation cost. A test that plants a writer holds it across the whole window, which leaves
/// a sibling fork as the only way the handle could outlive its `drop`.
static FORK_EXEC: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Hold [`FORK_EXEC`] for the lifetime of the guard.
///
/// A panic in one test poisons the mutex, but the window it guards was still serialized;
/// recovering keeps one red from cascading into every later spawn as a poison panic.
fn fork_exec() -> std::sync::MutexGuard<'static, ()> {
    FORK_EXEC
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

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

/// A probe against an operator-configured **remote** reranker (#676), which may require a bearer
/// key. Kept as its own type rather than a field on [`HttpRerankProbe`] so the local probe — and
/// every test that uses it as a unit value — is untouched.
///
/// The key is a [`jack_config::Secret`], used ONLY to build the request header. It is never put in
/// a reason string, an error, or a record: the failure paths carry the URL and the status, never
/// the headers (the #475 rule the embed probe follows).
#[derive(Debug, Clone, Default)]
pub struct RemoteRerankProbe {
    api_key: Option<jack_config::Secret>,
    kind: RerankKind,
}

impl RemoteRerankProbe {
    /// Probe a remote with no credential in the default (llama.cpp) dialect.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Probe a remote in the operator's configured dialect (#676 follow-up).
    #[must_use]
    pub fn with_kind(kind: RerankKind) -> Self {
        Self {
            kind,
            ..Self::default()
        }
    }

    /// Probe a remote that requires a bearer credential, in the default (llama.cpp) dialect.
    #[must_use]
    pub fn with_api_key(api_key: jack_config::Secret) -> Self {
        Self {
            api_key: Some(api_key),
            ..Self::default()
        }
    }

    /// Probe a keyed remote in the operator's configured dialect.
    #[must_use]
    pub fn with_api_key_and_kind(api_key: jack_config::Secret, kind: RerankKind) -> Self {
        Self {
            api_key: Some(api_key),
            kind,
        }
    }

    /// The header list for this probe: content type, plus a credential when one is set.
    fn headers(&self) -> Vec<(String, String)> {
        let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
        if let Some(key) = self.api_key.as_ref().filter(|key| !key.is_empty()) {
            headers.push((
                "Authorization".to_string(),
                format!("Bearer {}", key.expose()),
            ));
        }
        headers
    }

    /// One blocking rerank call in the configured dialect, with the matching shape check on the
    /// answer. A TEI endpoint is probed at `/rerank`; llama.cpp at `/v1/rerank`.
    fn score(
        &self,
        base_url: &str,
        model: &str,
        documents: &[&str],
        timeout: Duration,
    ) -> Result<Vec<f32>, String> {
        let (path, body) = match self.kind {
            RerankKind::Tei => (
                "/rerank",
                json!({ "query": PROBE_QUERY, "texts": documents }),
            ),
            RerankKind::LlamaCpp => (
                "/v1/rerank",
                json!({
                    "model": model,
                    "query": PROBE_QUERY,
                    "documents": documents,
                }),
            ),
        };
        let url = format!("{}{path}", base_url.trim_end_matches('/'));
        let body = serde_json::to_vec(&body).map_err(|e| format!("encode rerank probe: {e}"))?;
        let response = http::request_timeout(&url, "POST", &self.headers(), &body, timeout)?;
        if response.status != 200 {
            return Err(format!(
                "HTTP {} (the endpoint does not answer the {} dialect)",
                response.status,
                self.kind.as_str()
            ));
        }
        match self.kind {
            RerankKind::Tei => decode_tei_scores(&response.body, documents.len()),
            RerankKind::LlamaCpp => decode_scores(&response.body, documents.len()),
        }
    }
}

impl RerankProbe for RemoteRerankProbe {
    fn rerank(&self, base_url: &str, model: &str) -> Result<Vec<f32>, String> {
        let scores = self.score(base_url, model, &PROBE_DOCUMENTS, PROBE_TIMEOUT)?;
        // Structure alone does not prove the server RANKED this query; see `HttpRerankProbe`.
        if scores[0] <= scores[1] {
            return Err(format!(
                "the results do not order the probe documents (the pinned document scored {:.4}, \
                 the unrelated one {:.4})",
                scores[0], scores[1]
            ));
        }
        Ok(scores)
    }

    fn rerank_many(&self, base_url: &str, model: &str) -> Result<Vec<f32>, String> {
        self.score(base_url, model, &PROBE_CANDIDATES, STEADY_PROBE_TIMEOUT)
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

/// Read TEI's bare `[{index, score}]` array and require one **finite** score per document.
///
/// TEI answers probabilities (`0..1`) where llama.cpp answers logits; SAGE only sorts by them and
/// never thresholds them, so no range check belongs here (the same rule the managed sidecar
/// follows). A llama.cpp reply (`{results:[...]}`) that reaches this decoder is rejected as a
/// wrong-dialect answer instead of being read as a zero-scored pass.
fn decode_tei_scores(body: &[u8], expected: usize) -> Result<Vec<f32>, String> {
    let parsed: serde_json::Value =
        serde_json::from_slice(body).map_err(|e| format!("malformed /rerank response: {e}"))?;
    let results = parsed
        .as_array()
        .ok_or_else(|| "response was not a `[{index, score}]` array (wrong rerank dialect?)".to_string())?;
    let mut scores = vec![f32::NAN; expected];
    for item in results {
        let index = item
            .get("index")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| "a result had no integer `index`".to_string())? as usize;
        let score = item
            .get("score")
            .and_then(serde_json::Value::as_f64)
            .ok_or_else(|| "a result had no numeric `score`".to_string())?;
        if index >= scores.len() {
            return Err(format!(
                "a result pointed at document {index}, but {} were sent",
                scores.len()
            ));
        }
        if !score.is_finite() {
            return Err(format!("score {score} is not finite"));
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

/// Ollama's bundled `llama-server` plus the CUDA backend directory that makes it address the card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CudaEngine {
    /// `<SAGE_HOME>/ollama/lib/ollama/llama-server`.
    pub bin: PathBuf,
    /// `<SAGE_HOME>/ollama/lib/ollama/<variant>` (`cuda_v12` / `cuda_v13`), the directory the
    /// device probe puts on `LD_LIBRARY_PATH` and points `GGML_BACKEND_PATH` at.
    pub backend: PathBuf,
}

/// The engine Jack launches for the reranker, chosen from what is actually installed.
///
/// Preference order on a GPU plan (#505): a usable CUDA device selects Ollama's bundled engine
/// with its CUDA backend, because the prebuilt Vulkan engine measured 2,556 ms warm on the 10-doc
/// shape (over SAGE's 2000 ms budget) while the operator measured the bundled CUDA engine at
/// ~750 ms on the same card. Only when CUDA is unavailable does the record's Vulkan/Metal engine
/// run; the CPU engine is last.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RerankEngine {
    /// Ollama's bundled engine with the CUDA backend environment; GPU offload.
    Cuda(CudaEngine),
    /// The install record's GPU prebuilt (`vulkan`/`metal`); GPU offload.
    Gpu(PathBuf),
    /// A CPU engine; no offload.
    Cpu(PathBuf),
}

impl RerankEngine {
    /// The binary this engine launches.
    #[must_use]
    pub fn bin(&self) -> &Path {
        match self {
            Self::Cuda(cuda) => &cuda.bin,
            Self::Gpu(bin) | Self::Cpu(bin) => bin,
        }
    }

    /// The tier this engine serves. A chosen CPU engine is reported as CPU even when the plan
    /// asked for a GPU, so the evidence line cannot claim an offload that is not happening.
    #[must_use]
    pub fn tier(&self) -> EmbedTier {
        match self {
            Self::Cuda(_) | Self::Gpu(_) => EmbedTier::Gpu,
            Self::Cpu(_) => EmbedTier::Cpu,
        }
    }

    /// The engine name for the evidence line: `cuda_v12`, `cuda`, `vulkan`, `metal`, or `cpu`.
    ///
    /// The install record's CUDA prebuilt ([`RerankLocation::cuda_bin`]) lands in a `cuda/`
    /// directory; its backend is compiled in, so it reports `cuda` (distinct from Ollama's
    /// `cuda_v12`/`cuda_v13` variant directory).
    #[must_use]
    pub fn label(&self) -> String {
        let component = |bin: &Path, name: &str| {
            bin.components()
                .any(|part| part.as_os_str().eq_ignore_ascii_case(name))
        };
        match self {
            Self::Cuda(cuda) => cuda
                .backend
                .file_name()
                .and_then(std::ffi::OsStr::to_str)
                .unwrap_or("cuda")
                .to_string(),
            Self::Gpu(bin) if component(bin, "cuda") => "cuda".to_string(),
            Self::Gpu(bin) if component(bin, "metal") => "metal".to_string(),
            Self::Gpu(_) => "vulkan".to_string(),
            Self::Cpu(_) => "cpu".to_string(),
        }
    }

    /// The CUDA backend environment Ollama's launcher sets: `LD_LIBRARY_PATH=<variant>:<dir>` and
    /// `GGML_BACKEND_PATH=<variant>/libggml-cuda.so`. `None` for the record engines, whose
    /// prebuilt binary already carries (or has no) GPU backend.
    #[must_use]
    pub fn cuda_env(&self) -> Option<(PathBuf, PathBuf)> {
        let Self::Cuda(cuda) = self else {
            return None;
        };
        let base = cuda.bin.parent()?;
        let joined = std::env::join_paths([cuda.backend.clone(), base.to_path_buf()]).ok()?;
        Some((PathBuf::from(joined), cuda.backend.join("libggml-cuda.so")))
    }
}

/// Where Jack's reranker server and its model live, once the install record resolves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RerankLocation {
    /// The preferred record engine: the CUDA prebuilt when the install shipped one, else the GPU
    /// prebuilt, else the CPU.
    pub bin: PathBuf,
    /// The record's CUDA engine (`lib/jack/llama/<pin>/cuda`), when the installer shipped one.
    /// This is what a FRESH SAGE home uses: SAGE's bundled Ollama (and its `cuda_v12` runner) does
    /// not exist until the node's first boot, and the record's Vulkan engine measured 2430 ms warm
    /// on the MX130 — over `SAGE_RERANK_TIMEOUT_MS=2000`. The CUDA build carries its backend beside
    /// the binary, so no environment is needed.
    pub cuda_bin: Option<PathBuf>,
    /// The record's GPU engine (`vulkan`/`metal`), when the install shipped one. The Vulkan
    /// fallback when no CUDA device is usable.
    pub gpu_bin: Option<PathBuf>,
    /// The CPU engine when the install shipped a separate one.
    pub cpu_bin: Option<PathBuf>,
    /// The pinned reranker GGUF.
    pub gguf: PathBuf,
    /// Ollama's bundled runtime directory (`<SAGE_HOME>/ollama/lib/ollama`) when it is installed.
    /// It carries `llama-server` plus the `cuda_v12`/`cuda_v13` backend directories, which is the
    /// CUDA engine the judge's device probe already uses (#505).
    pub ollama_dir: Option<PathBuf>,
}

impl RerankLocation {
    /// Build a location from known paths (tests, and callers that resolved the record themselves).
    #[must_use]
    pub fn new(bin: impl Into<PathBuf>, gguf: impl Into<PathBuf>) -> Self {
        let bin = bin.into();
        Self {
            gpu_bin: Some(bin.clone()),
            bin,
            cuda_bin: None,
            cpu_bin: None,
            gguf: gguf.into(),
            ollama_dir: None,
        }
    }

    /// Add Ollama's bundled runtime when this node has one (`<SAGE_HOME>/ollama/lib/ollama`). It
    /// is the CUDA engine the operator measured, and the same binary the device probe already
    /// runs; an absent directory simply leaves the record engines as the candidates.
    #[must_use]
    pub fn with_ollama_dir(mut self, home: &Path) -> Self {
        let dir = home.join("ollama").join("lib").join("ollama");
        let bin = ["llama-server", "llama-server.exe"]
            .iter()
            .map(|name| dir.join(*name))
            .find(|path| path.is_file());
        if bin.is_some() {
            self.ollama_dir = Some(dir);
        }
        self
    }

    /// The engine candidates for one launch, in preference order (#505).
    ///
    /// 1. the operator's `OLLAMA_LLM_LIBRARY` override (`cpu` wins outright; an explicit `cuda_*`
    ///    runner wins over the detected variant);
    /// 2. on a CUDA placement, Ollama's bundled engine with that CUDA backend;
    /// 3. on a CUDA placement, the install record's CUDA prebuilt (`cuda/`) — the one that exists
    ///    on a FRESH SAGE home, before the node has installed Ollama;
    /// 4. the record's Vulkan/Metal engine;
    /// 5. CPU last.
    ///
    /// `cuda_variant` is `None` when no CUDA device is usable, so an all-Vulkan machine never gets
    /// a CUDA candidate. The caller walks this list when an engine's warm ten-document probe
    /// exceeds `SAGE_RERANK_TIMEOUT_MS` (#505 gap 2), so a slow Vulkan prebuilt cannot be accepted
    /// while a faster engine is installed.
    #[must_use]
    pub fn engine_candidates(
        &self,
        cuda_variant: Option<&str>,
        override_library: Option<&str>,
    ) -> Vec<RerankEngine> {
        let override_library = override_library.map(str::trim).filter(|v| !v.is_empty());
        // An explicit CPU choice wins over the device: the operator asked for it.
        if override_library.is_some_and(|v| v.eq_ignore_ascii_case(CPU_ENGINE_LABEL)) {
            return vec![RerankEngine::Cpu(
                self.cpu_bin.clone().unwrap_or_else(|| self.bin.clone()),
            )];
        }
        // An explicit CUDA runner wins too — Ollama's own "bypass autodetection" semantics.
        let variant = override_library
            .filter(|v| v.to_ascii_lowercase().starts_with("cuda"))
            .or(cuda_variant);
        let mut out = Vec::new();
        if let (Some(dir), Some(variant)) = (self.ollama_dir.as_deref(), variant) {
            let bin = dir.join(if cfg!(windows) {
                "llama-server.exe"
            } else {
                "llama-server"
            });
            let backend = dir.join(variant);
            if bin.is_file() && backend.join("libggml-cuda.so").is_file() {
                out.push(RerankEngine::Cuda(CudaEngine { bin, backend }));
            }
        }
        if variant.is_some() {
            if let Some(cuda) = self.cuda_bin.as_ref().filter(|bin| bin.is_file()) {
                out.push(RerankEngine::Gpu(cuda.clone()));
            }
        }
        if let Some(gpu) = self.gpu_bin.as_ref().filter(|bin| bin.is_file()) {
            out.push(RerankEngine::Gpu(gpu.clone()));
        }
        // Dedupe by launched binary: an install can legitimately point the cuda and gpu entries at
        // the same file, and running it twice would only measure the same engine again.
        let mut seen = Vec::new();
        out.retain(|engine| {
            if seen.iter().any(|bin: &PathBuf| bin == engine.bin()) {
                false
            } else {
                seen.push(engine.bin().to_path_buf());
                true
            }
        });
        if out.is_empty() {
            out.push(RerankEngine::Cpu(
                self.cpu_bin.clone().unwrap_or_else(|| self.bin.clone()),
            ));
        }
        out
    }

    /// Choose the first engine for one launch (#505). Kept as the single-choice view of
    /// [`Self::engine_candidates`] so the two cannot disagree about the preference order.
    #[must_use]
    pub fn choose_engine(
        &self,
        cuda_variant: Option<&str>,
        override_library: Option<&str>,
    ) -> RerankEngine {
        self.engine_candidates(cuda_variant, override_library)
            .into_iter()
            .next()
            .unwrap_or_else(|| RerankEngine::Cpu(self.bin.clone()))
    }

    /// The engine binaries worth a `--list-devices` probe, in the order that lets a CUDA backend
    /// name the card first. The install record's CUDA prebuilt is included: on a FRESH home it is
    /// the only engine that carries a CUDA backend (neither the Vulkan nor the CPU prebuilt does),
    /// so omitting it would enumerate the MX130 as a Vulkan device and choose the over-budget
    /// Vulkan engine.
    #[must_use]
    pub fn probe_bins(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for bin in [
            self.cuda_bin.as_ref(),
            self.gpu_bin.as_ref(),
            Some(&self.bin),
        ]
        .into_iter()
        .flatten()
        {
            if bin.is_file() && !out.contains(bin) {
                out.push(bin.clone());
            }
        }
        out
    }

    /// The binary a tier launches: the CPU engine for the CPU tier when the install shipped one.
    #[must_use]
    pub fn bin_for(&self, tier: EmbedTier) -> &Path {
        match tier {
            EmbedTier::Cpu => self.cpu_bin.as_deref().unwrap_or(&self.bin),
            _ => self
                .cuda_bin
                .as_deref()
                .or(self.gpu_bin.as_deref())
                .unwrap_or(&self.bin),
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
        // Backend names decide, not record order: a `cpu` entry listed first is still the CPU
        // engine, and only a GPU entry can satisfy the GPU tier (#505). `cuda` is tracked apart
        // from `vulkan`/`metal`: it is the first-start engine on a fresh home, and it is the one
        // the warm-budget check may reject in favour of the Vulkan fallback.
        let cuda = record
            .engines
            .iter()
            .find(|e| e.backend().eq_ignore_ascii_case("cuda"))
            .map(|e| resolve(prefix, e.path.as_str()));
        let gpu = record
            .engines
            .iter()
            .find(|e| is_gpu_backend(e.backend()) && !e.backend().eq_ignore_ascii_case("cuda"))
            .map(|e| resolve(prefix, e.path.as_str()));
        let cpu = record
            .engines
            .iter()
            .find(|e| e.backend().eq_ignore_ascii_case(CPU_ENGINE_LABEL))
            .map(|e| resolve(prefix, e.path.as_str()));
        let bin = cuda
            .clone()
            .or_else(|| gpu.clone())
            .or_else(|| cpu.clone())
            .ok_or_else(|| {
                format!(
                    "{}: the local reranker record names no engine",
                    manifest.display()
                )
            })?;
        Self {
            bin,
            cuda_bin: cuda,
            gpu_bin: gpu,
            cpu_bin: cpu,
            gguf: resolve(prefix, record.model.path.as_str()),
            ollama_dir: None,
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
    /// The engine label the evidence line names: `cuda_v12`, `vulkan`, `metal`, or `cpu`.
    engine: String,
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
    /// Engines rejected BEFORE this one because their warm ten-document probe exceeded the budget.
    /// The evidence line names them so an accepted server does not hide a failed candidate.
    rejected: Vec<String>,
    /// #581: whether the plan's claim survived a real load — read from this engine's own startup
    /// report. Carried rather than recomputed so every later reader (the report line, the sentinel)
    /// sees the same verdict, and so an accepted server cannot quietly re-derive a friendlier one.
    load: LoadCheck,
}

/// A Jack-owned reranker engine that has been **spawned but has not answered yet**.
///
/// This splits [`LocalRerankServer`]'s start into two phases so a cold engine is off the session's
/// critical path (#505 gap 3). The measured cold first answer on the MX130 was **33,979 ms** —
/// model load plus CUDA kernel warm-up — while a warm ten-document call was ~750 ms. The caller
/// spawns this, hands [`url`](Self::url) to the node immediately (the env triple), and finishes
/// readiness + the warm budget check in a background thread. A turn never waits for the load; a
/// recall that races it falls back to RRF and says so, which is SAGE's own loud fallback.
#[derive(Debug)]
pub struct WarmingRerank {
    child: Option<Child>,
    engine: RerankEngine,
    tier: EmbedTier,
    /// Further engines, in preference order, tried only when this one's warm probe exceeds the
    /// budget (#505 gap 2).
    remaining: Vec<RerankEngine>,
    gguf: PathBuf,
    url: String,
    port: u16,
    model: String,
    log: PathBuf,
    started: Instant,
    /// #581: the placement the fit asked for. The tier is *what was launched*; this is *what was
    /// claimed*, and the check exists because the two can disagree — the engine may satisfy a GPU
    /// launch entirely from the host. Derived from the tier at spawn time, so an operator override
    /// that pins a GPU tier to the CPU library still plans `Gpu` and is caught by the check.
    planned: Target,
    /// #581: the shared log's length immediately before THIS engine was spawned. The file is
    /// opened append-only and persists across runs, so a naive read would parse an earlier engine's
    /// (or an earlier run's) offload line and "verify" a placement this child never reported.
    log_offset: u64,
}

/// Why one engine did not become the server.
enum FinishError {
    /// The engine was rejected and another candidate may still serve. `placement` separates the two
    /// kinds of rejection so the exhausted message does not blur them (#581): `false` means it
    /// answered but its warm ten-document probe exceeded `SAGE_RERANK_TIMEOUT_MS`; `true` means it
    /// loaded somewhere the plan did not claim. Both walk to the next engine.
    Rejected {
        /// Whether this was the #581 placement check rather than the budget check.
        placement: bool,
        /// The measured line naming the number or the wrong location.
        line: String,
    },
    /// It could not serve this rerank at all (spawn/readiness/dialect failure). Another engine
    /// would not fix that, so the caller falls back loudly.
    Fatal(String),
}

/// The outcome of the bounded session-path attempt ([`WarmingRerank::try_finish_within`]).
#[derive(Debug)]
pub enum TryFinish {
    /// The decision is final within the grace: an accepted server or a loud failure.
    Ready(Result<LocalRerankServer, String>),
    /// The engine is still loading; hand it back so the caller can finish in the background.
    Warming(WarmingRerank),
}

/// What one readiness poll produced.
enum Readiness {
    /// The engine answered a real ranking probe.
    Ready,
    /// The deadline passed while it was still loading; the child is alive. Carries the last
    /// probe's reason for the diagnostic line.
    TimedOut(String),
    /// It answered in the wrong dialect, exited, or otherwise cannot serve this rerank.
    Fatal(String),
}

impl WarmingRerank {
    /// Spawn the first engine in [`RerankLocation::engine_candidates`] order, before any wait.
    ///
    /// A CPU tier launches only the CPU engine (the caller already decided the managed sidecar is
    /// not the answer); a GPU/Remote tier walks the full preference order.
    ///
    /// # Errors
    ///
    /// The reason the first engine could not even be spawned (missing binary, no free port).
    pub fn spawn_first(
        loc: &RerankLocation,
        tier: EmbedTier,
        cuda_variant: Option<&str>,
        override_library: Option<&str>,
        log: &Path,
    ) -> Result<Self, String> {
        let mut remaining = match tier {
            EmbedTier::Cpu => vec![RerankEngine::Cpu(
                loc.cpu_bin.clone().unwrap_or_else(|| loc.bin.clone()),
            )],
            EmbedTier::Gpu | EmbedTier::Remote => {
                loc.engine_candidates(cuda_variant, override_library)
            }
        };
        if remaining.is_empty() {
            return Err("no reranker engine was installed for this tier".to_string());
        }
        let engine = remaining.remove(0);
        let mut warming = Self {
            child: None,
            tier: engine.tier(),
            engine,
            remaining,
            gguf: loc.gguf.clone(),
            url: String::new(),
            port: 0,
            model: JACK_MODEL.to_string(),
            log: log.to_path_buf(),
            started: Instant::now(),
            planned: planned_for(tier),
            log_offset: 0,
        };
        warming.spawn_current()?;
        Ok(warming)
    }

    /// Spawn the current engine on a fresh dynamic port.
    fn spawn_current(&mut self) -> Result<(), String> {
        let port = pick_rerank_port()?;
        self.url = format!("http://127.0.0.1:{port}");
        self.port = port;
        self.tier = self.engine.tier();
        // #581: the claim travels with the tier, so a walk that demotes to the CPU engine plans
        // `Cpu` from here on and an honest CPU residency verifies instead of mismatching.
        self.planned = planned_for(self.tier);
        self.started = Instant::now();
        // #581: the log is append-only and shared across engines and runs, so remember where it
        // ended BEFORE this child exists. Anything after this offset belongs to this engine.
        self.log_offset = log_len(&self.log);
        self.child = Some(spawn(&self.engine, &self.gguf, port, &self.log)?);
        Ok(())
    }

    /// #581: decide the current engine's placement against its OWN startup report.
    ///
    /// `exit_ok` is `true` because a child that died before answering is already caught as
    /// `Readiness::Fatal` by the readiness poll — this path never reaches here with a dead
    /// engine, so [`LoadCheck::Failed`] is not reachable and is not pretended to be.
    fn check_placement(&self) -> LoadCheck {
        classify_load(
            self.planned,
            &load_report_delta(&self.log, self.log_offset),
            true,
        )
    }

    /// The base URL to hand SAGE **now** (`SAGE_RERANK_URL`); it is valid as soon as the process
    /// is spawned and answers once the model is loaded.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The model label handed to SAGE (`SAGE_RERANK_MODEL`).
    #[must_use]
    pub fn model(&self) -> &str {
        &self.model
    }

    /// The dynamic loopback port this engine bound (never [`MANAGED_PORT`]).
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The engine being warmed (`cuda`, `cuda_v12`, `vulkan`, `metal`, or `cpu`).
    #[must_use]
    pub fn engine(&self) -> String {
        self.engine.label()
    }

    /// The tier this engine serves (`gpu` or `cpu`).
    #[must_use]
    pub fn tier(&self) -> &'static str {
        self.tier.as_str()
    }

    /// The warming child's pid, for the sentinel's provisional record.
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    /// The server log the recall witness reads.
    #[must_use]
    pub fn log(&self) -> &Path {
        &self.log
    }

    /// Give up on the current child (kill + wait) and try the next candidate, if any.
    ///
    /// `Ok(true)` means a new engine is spawned; `Ok(false)` means the list is exhausted;
    /// `Err(reason)` means the next engine could not be spawned and the reason should join the
    /// rejection list.
    fn spawn_next(&mut self) -> Result<bool, String> {
        if self.remaining.is_empty() {
            return Ok(false);
        }
        self.engine = self.remaining.remove(0);
        self.spawn_current()?;
        Ok(true)
    }

    /// Wait for readiness, measure the warm ten-document probe, and enforce the budget.
    ///
    /// The readiness pair is the discarded warm-up (it loads the model and makes the engine answer
    /// once); the ten-document call is the steady shape a real SAGE recall sends and the ONLY
    /// number compared with the budget. An over-budget engine is killed and reported as
    /// [`FinishError::Rejected`]; a server that cannot answer at all is [`FinishError::Fatal`].
    fn attempt<P: RerankProbe>(
        &mut self,
        probe: &P,
        timeout: Duration,
        budget: Duration,
    ) -> Result<LocalRerankServer, FinishError> {
        let Some(mut child) = self.child.take() else {
            return Err(FinishError::Fatal(
                "the reranker child was already taken".to_string(),
            ));
        };
        // #575: `free_port` hands the port back before the child binds it, so a concurrent test or
        // process can take it in that window and the child exits having answered nothing. That is
        // not a verdict on the engine, so retry on a fresh port. The predicate only matches a child
        // that died before answering, so a genuine rejection — a wrong dialect, a missing binary,
        // an engine that answered and then missed the budget — is never retried.
        let mut collisions = 0_u32;
        loop {
            match wait_ready(&mut child, &self.url, probe, timeout) {
                Ok(()) => break,
                Err(reason) => {
                    let recoverable =
                        is_port_collision(&reason) && collisions < PORT_COLLISION_RETRIES;
                    kill_and_reap(&mut child);
                    if !recoverable {
                        return Err(FinishError::Fatal(reason));
                    }
                    collisions += 1;
                    self.spawn_current().map_err(FinishError::Fatal)?;
                    let Some(next) = self.child.take() else {
                        return Err(FinishError::Fatal(
                            "the reranker child was already taken".to_string(),
                        ));
                    };
                    child = next;
                }
            }
        }
        let startup = self.started.elapsed();
        let warm_started = Instant::now();
        if let Err(reason) = probe.rerank_many(&self.url, JACK_MODEL) {
            kill_and_reap(&mut child);
            return Err(FinishError::Fatal(format!(
                "answered the readiness probe but not a warm ten-document rerank: {reason}"
            )));
        }
        let warm = warm_started.elapsed();
        if warm > budget {
            kill_and_reap(&mut child);
            return Err(FinishError::Rejected {
                placement: false,
                line: warm_budget_line(warm.as_millis(), budget.as_millis()),
            });
        }
        // #581: the engine answered, and it answered THIS fast — but only the engine's own report
        // says where the work happened. Checked after the budget pass so an engine that is both
        // slow and demoted is reported as the budget failure it already is.
        let load = self.check_placement();
        if load.is_demoted_to_cpu() {
            kill_and_reap(&mut child);
            return Err(FinishError::Rejected {
                placement: true,
                line: load.summary(),
            });
        }
        Ok(LocalRerankServer {
            child: Some(child),
            tier: self.tier,
            engine: self.engine.label(),
            url: self.url.clone(),
            port: self.port,
            model: self.model.clone(),
            log: self.log.clone(),
            startup,
            warm,
            rejected: Vec::new(),
            load,
        })
    }

    /// Try to finish within `grace`; if the engine is still loading, hand it back for the caller's
    /// background finisher.
    ///
    /// This is the bounded SESSION path (#505 gap 3): a warm page cache answers inside the grace,
    /// so the common start is synchronous and deterministic; the measured 33,979 ms cold CUDA load
    /// does not, so it detaches after `grace` and never stalls a turn. The over-budget walk is the
    /// same one [`Self::finish_best`] performs, just bounded by the same deadline: a rejected
    /// engine is killed, the next candidate is spawned, and a candidate that is not ready when the
    /// deadline passes is returned still alive.
    pub fn try_finish_within<P: RerankProbe, F: FnMut(&str)>(
        mut self,
        probe: &P,
        budget: Duration,
        grace: Duration,
        mut note: F,
    ) -> TryFinish {
        let deadline = Instant::now() + grace;
        let mut rejected: Vec<String> = Vec::new();
        // #575: same port-collision retry as the blocking path. A child that died before answering
        // anything lost the `free_port` race, not the placement, so respawn on a fresh port instead
        // of reporting a fatal the caller would surface as a real rejection.
        let mut collisions = 0_u32;
        loop {
            let Some(mut child) = self.child.take() else {
                return TryFinish::Ready(Err("the reranker child was already taken".to_string()));
            };
            match wait_ready_until(&mut child, &self.url, probe, deadline) {
                Readiness::Ready => {}
                Readiness::Fatal(reason) => {
                    let recoverable =
                        is_port_collision(&reason) && collisions < PORT_COLLISION_RETRIES;
                    kill_and_reap(&mut child);
                    if !recoverable {
                        return TryFinish::Ready(Err(reason));
                    }
                    collisions += 1;
                    if let Err(reason) = self.spawn_current() {
                        return TryFinish::Ready(Err(reason));
                    }
                    continue;
                }
                Readiness::TimedOut(_) => {
                    self.child = Some(child);
                    return TryFinish::Warming(self);
                }
            }
            let warm_started = Instant::now();
            if let Err(reason) = probe.rerank_many(&self.url, JACK_MODEL) {
                kill_and_reap(&mut child);
                return TryFinish::Ready(Err(format!(
                    "answered the readiness probe but not a warm ten-document rerank: {reason}"
                )));
            }
            let warm = warm_started.elapsed();
            if warm <= budget {
                // #581: same check as the blocking path, before the server is handed to the caller.
                let load = self.check_placement();
                if !load.is_demoted_to_cpu() {
                    return TryFinish::Ready(Ok(LocalRerankServer {
                        child: Some(child),
                        tier: self.tier,
                        engine: self.engine.label(),
                        url: self.url.clone(),
                        port: self.port,
                        model: self.model.clone(),
                        log: self.log.clone(),
                        startup: self.started.elapsed(),
                        warm,
                        rejected,
                        load,
                    }));
                }
                // A demoted engine joins the same walk a slow one does: another candidate might
                // honour the GPU plan, and if none does the caller falls back loudly (#536) rather
                // than serving a CPU reranker the fit never promised.
                kill_and_reap(&mut child);
                let engine = self.engine.label();
                let line = load.summary();
                note(&format!(
                    "engine {engine} rejected: {line} — trying the next engine"
                ));
                rejected.push(format!("{engine}: {line}"));
                if self.remaining.is_empty() {
                    return TryFinish::Ready(Err(format!(
                        "every reranker engine failed the load check ({})",
                        rejected.join("; ")
                    )));
                }
                self.engine = self.remaining.remove(0);
                if let Err(reason) = self.spawn_current() {
                    rejected.push(reason.clone());
                    return TryFinish::Ready(Err(format!(
                        "every reranker engine failed ({})",
                        rejected.join("; ")
                    )));
                }
                continue;
            }
            kill_and_reap(&mut child);
            let engine = self.engine.label();
            let line = warm_budget_line(warm.as_millis(), budget.as_millis());
            note(&format!(
                "engine {engine} rejected: {line} — trying the next engine"
            ));
            rejected.push(format!("{engine}: {line}"));
            if self.remaining.is_empty() {
                return TryFinish::Ready(Err(format!(
                    "every reranker engine exceeded the budget ({})",
                    rejected.join("; ")
                )));
            }
            self.engine = self.remaining.remove(0);
            if let Err(reason) = self.spawn_current() {
                rejected.push(reason.clone());
                return TryFinish::Ready(Err(format!(
                    "every reranker engine failed ({})",
                    rejected.join("; ")
                )));
            }
        }
    }

    /// Finish the start: readiness, warm probe, and the over-budget engine walk.
    ///
    /// Engines whose warm probe exceeds `budget` are stopped and the next candidate is spawned;
    /// `note` observes each rejection as it happens (the caller writes the `jack-rerank:` debug
    /// line). When every engine is over budget the placement has failed and the error names each
    /// measured number, so the caller's loud managed-sidecar fallback carries the evidence.
    ///
    /// # Errors
    ///
    /// A fatal start failure, or the joined over-budget reasons when no engine meets the budget.
    pub fn finish_best<P: RerankProbe, F: FnMut(&str)>(
        mut self,
        probe: &P,
        timeout: Duration,
        budget: Duration,
        mut note: F,
    ) -> Result<LocalRerankServer, String> {
        let mut rejected: Vec<String> = Vec::new();
        loop {
            let engine = self.engine.label();
            match self.attempt(probe, timeout, budget) {
                Ok(mut server) => {
                    server.rejected = rejected;
                    return Ok(server);
                }
                Err(FinishError::Rejected { placement, line }) => {
                    // A slow engine and an engine that ran somewhere else both walk to the next
                    // candidate, but they are different failures and the exhausted message keeps
                    // them apart (#581) instead of blurring both into one string.
                    note(&format!(
                        "engine {engine} rejected: {line} — trying the next engine"
                    ));
                    rejected.push(format!("{engine}: {line}"));
                    match self.spawn_next() {
                        Ok(true) => {}
                        Ok(false) => {
                            return Err(if placement {
                                format!(
                                    "no reranker engine honoured the placement plan ({})",
                                    rejected.join("; ")
                                )
                            } else {
                                format!(
                                    "every reranker engine exceeded the budget ({})",
                                    rejected.join("; ")
                                )
                            })
                        }
                        Err(reason) => {
                            rejected.push(reason.clone());
                            return Err(format!(
                                "every reranker engine failed ({})",
                                rejected.join("; ")
                            ));
                        }
                    }
                }
                Err(FinishError::Fatal(reason)) => return Err(reason),
            }
        }
    }

    /// Kill and wait the warming child.
    pub fn stop(mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for WarmingRerank {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl LocalRerankServer {
    /// The tier actually serving (`gpu` or `cpu`).
    #[must_use]
    pub fn tier(&self) -> &'static str {
        self.tier.as_str()
    }

    /// The engine actually serving (`cuda_v12`, `vulkan`, `metal`, or `cpu`), for the evidence
    /// line and the sentinel — the engine is load-bearing on the measured MX130 (Vulkan misses the
    /// budget, CUDA does not).
    #[must_use]
    pub fn engine(&self) -> &str {
        &self.engine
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

    /// Engines tried and rejected (over budget) before this one. Empty when the first candidate
    /// met the budget.
    #[must_use]
    pub fn rejected(&self) -> &[String] {
        &self.rejected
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
            "{}: cold readiness {} ms (model load included), warm 10-doc probe {} ms — {}",
            self.tier.as_str(),
            self.startup.as_millis(),
            self.warm.as_millis(),
            self.load.summary()
        )
    }

    /// #581: whether the plan's claim survived a real load, as this server measured it.
    #[must_use]
    pub fn load(&self) -> &LoadCheck {
        &self.load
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

/// #581: the placement claim a given launch tier makes.
///
/// A GPU tier's `-ngl` asks the engine for the device, so the claim is [`Target::Gpu`] and a
/// host-side load contradicts it. The CPU tier asks for the host, and a `Remote` tier starts no
/// local engine of its own to contradict anything. [`Target::Unverified`] would be the tempting
/// spelling for `Remote`, but `Cpu` is the honest one: this module only ever launches a local
/// engine, and a CPU launch that somehow reached the device is a mismatch worth seeing.
fn planned_for(tier: EmbedTier) -> Target {
    match tier {
        EmbedTier::Gpu => Target::Gpu,
        EmbedTier::Cpu | EmbedTier::Remote => Target::Cpu,
    }
}

/// #581: the log's current length, or 0 when it does not exist yet (`spawn` creates it).
fn log_len(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// #581: the log bytes written since `offset` — i.e. what THIS engine reported while loading.
///
/// The shared log is append-only and survives runs, so reading it whole would let an earlier
/// engine's `offloaded 25/25 layers to GPU` verify a child that never printed one. Only the delta
/// after the pre-spawn offset is this engine's testimony.
///
/// A file SHORTER than the offset was truncated or rotated under us. That yields an empty report,
/// which [`crate::placement::parse_load_residency`] reads as `Residency::Unknown` — an absence of
/// evidence, which the caller reports without demoting (see
/// [`LoadCheck::is_demoted_to_cpu`](crate::placement::LoadCheck::is_demoted_to_cpu)). This crate
/// emits no lines of its own (the caller owns `--debug`), so the fact surfaces through the
/// `Unknown` verdict rather than a print from here.
fn load_report_delta(path: &Path, offset: u64) -> String {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else {
        return String::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    if len <= offset || file.seek(SeekFrom::Start(offset)).is_err() {
        return String::new();
    }
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Spawn `llama-server` on one loopback port, with its stderr appended to `log` so the recall
/// witness (`classify_log`) can read the node's own call outcomes.
///
/// On Linux the child carries `PR_SET_PDEATHSIG` (SIGKILL), the same backstop the embedder uses
/// (#489): a SIGKILLed Jack runs no teardown, and a 635 MB model must not outlive its owner. The
/// graceful path remains [`LocalRerankServer::stop`] / the node's pid+starttime teardown.
///
/// #665: the whole `fork`→`execve` is serialized on [`FORK_EXEC`], so no OTHER spawn of this
/// process can be mid-window when this one forks. That leaves a writer this process does not own —
/// an installer's `cp` replacing the engine (#665 measured its `ETXTBSY` at 132 ms for a 100 MiB
/// engine and 519 ms for 500 MiB, both past the retry budget) — as the only remaining cause, which
/// is exactly what [`is_transient_busy`] is for. The guard is released before the child is waited
/// on, so it never covers `wait_ready`'s multi-second poll.
fn spawn(engine: &RerankEngine, gguf: &Path, port: u16, log: &Path) -> Result<Child, String> {
    let _no_sibling_fork = fork_exec();
    spawn_holding_lock(engine, gguf, port, log)
}

/// [`spawn`] with [`FORK_EXEC`] already held.
///
/// A caller that must keep a planted write handle covered for longer than the call — a test whose
/// handle is open BEFORE it spawns — takes [`fork_exec`] itself and calls this; a plain [`spawn`]
/// inside that window would re-enter the (non-reentrant) mutex and deadlock.
fn spawn_holding_lock(
    engine: &RerankEngine,
    gguf: &Path,
    port: u16,
    log: &Path,
) -> Result<Child, String> {
    let bin = engine.bin();
    let mut command = Command::new(bin);
    command
        .args(launch_args(gguf, engine.tier(), port))
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    // Ollama's launcher sets this environment so its bundled binary loads the CUDA backend; the
    // device probe reproduces it for `--list-devices`, and the launch must do the same or the
    // engine silently runs on the CPU (#505). Same `<variant>:<dir>` / `<variant>/libggml-cuda.so`
    // shape `placement::list_devices_command` uses.
    if let Some((library_path, backend_path)) = engine.cuda_env() {
        command
            .env("LD_LIBRARY_PATH", library_path)
            .env("GGML_BACKEND_PATH", backend_path);
    }
    // #506: the same persistent JIT cache the managed Ollama (judge) uses. On a true first run the
    // reranker is spawned BEFORE the node (sage_node::ensure), so its load compiles the shared
    // `libggml-cuda` kernel set into this directory first; a later judge load finds it warm. An
    // operator's own CUDA_CACHE_* value is left untouched.
    let cache_dir = crate::cuda_cache::cuda_cache_dir();
    crate::cuda_cache::apply_cuda_cache_env_from_process(&mut command, cache_dir.as_deref());
    if let Some(dir) = cache_dir
        .as_deref()
        .filter(|_| std::env::var_os(crate::cuda_cache::CUDA_CACHE_PATH_ENV).is_none())
    {
        crate::cuda_cache::ensure_cache_dir(dir);
    }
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
    // #575: `execve` refuses a binary that still has a write end open — an installer replacing the
    // engine, or a sibling `fork` inheriting a write descriptor for it before its own exec. That
    // refusal clears the moment the writer closes, so retry it a bounded number of times and, when
    // it does not clear, report it exactly like any other start failure. Only `ETXTBSY` is retried:
    // a missing binary or a denied exec is a real answer and must surface on the FIRST attempt.
    let mut delay = Duration::from_millis(5);
    let mut attempt = 0_u32;
    loop {
        match command.spawn() {
            Ok(child) => return Ok(child),
            Err(e) => {
                attempt += 1;
                if is_transient_busy(&e) {
                    BUSY_REFUSALS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                if !is_transient_busy(&e) || attempt > ETXTBSY_RETRIES {
                    return Err(format!(
                        "could not start {} ({}/{} reranker tier): {e}",
                        bin.display(),
                        engine.tier().as_str(),
                        engine.label()
                    ));
                }
            }
        }
        std::thread::sleep(delay);
        delay *= 2;
    }
}

/// `kill` + `wait` one engine child. Used on every rejected/failed candidate.
fn kill_and_reap(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Poll the probe until the server answers, exits, or the timeout elapses.
fn wait_ready<P: RerankProbe>(
    child: &mut Child,
    url: &str,
    probe: &P,
    timeout: Duration,
) -> Result<(), String> {
    match wait_ready_until(child, url, probe, Instant::now() + timeout) {
        Readiness::Ready => Ok(()),
        Readiness::TimedOut(last) => Err(format!(
            "did not answer a rerank probe within {timeout:?} (last: {last})"
        )),
        Readiness::Fatal(reason) => Err(reason),
    }
}

/// Poll until the probe answers, the child exits, or `deadline` passes.
///
/// The bounded session path ([`WarmingRerank::try_finish_within`]) and the background finisher
/// share this so "still loading" has ONE meaning: a live child that has not answered yet. An
/// answer in the wrong dialect/order is fatal at once — waiting cannot fix a server that ranks
/// incorrectly.
fn wait_ready_until<P: RerankProbe>(
    child: &mut Child,
    url: &str,
    probe: &P,
    deadline: Instant,
) -> Readiness {
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Readiness::Fatal(format!(
                "the reranker server exited before answering the probe ({status})"
            ));
        }
        match probe.rerank(url, JACK_MODEL) {
            Ok(_) => return Readiness::Ready,
            Err(reason) => {
                // Not-yet-ready is the loop's business; an ANSWER in the wrong dialect or the
                // wrong order is the server's, so fail at once instead of burning the deadline.
                if reason.starts_with("response had no")
                    || reason.starts_with("a result had")
                    || reason.starts_with("the results do not order")
                {
                    return Readiness::Fatal(reason);
                }
                if Instant::now() >= deadline {
                    return Readiness::TimedOut(reason);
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
/// `{"enabled":true,"url":…,"model":…,"kind":…}` (or `{"enabled":false}` to turn it off). The
/// `kind` is the caller's dialect, so a TEI remote is stored as `tei` and the saved preference
/// agrees with the env triple on the next boot.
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
    kind: RerankKind,
    timeout: Duration,
) -> Result<(u16, String), String> {
    let body = match endpoint {
        Some((url, model)) if enabled => json!({
            "enabled": true,
            "url": url,
            "model": model,
            "kind": kind.as_str(),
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
    fn a_tei_remote_is_probed_and_decoded_in_the_tei_dialect() {
        // The shared endpoint answers a bare `[{index, score}]` array even to a llama.cpp-shaped
        // request. A llama.cpp decoder calls that "no results array"; the TEI decoder reads it.
        let url = serve_once(r#"[{"index":0,"score":0.9999},{"index":1,"score":0.0953}]"#);
        let scores = RemoteRerankProbe::with_kind(RerankKind::Tei)
            .rerank(&url, "BAAI/bge-reranker-v2-m3")
            .expect("a TEI pair is a sane answer");
        assert!(scores[0] > scores[1], "{scores:?}");

        // The reverse direction: a llama.cpp body is rejected by the TEI dialect, so a
        // mis-selected kind is loud rather than banked as a zero-scored pass.
        let wrong = serve_once(
            r#"{"results":[{"index":0,"relevance_score":0.9},
                            {"index":1,"relevance_score":0.1}]}"#,
        );
        let err = RemoteRerankProbe::with_kind(RerankKind::Tei)
            .rerank(&wrong, "BAAI/bge-reranker-v2-m3")
            .expect_err("a llama.cpp body is the wrong dialect");
        assert!(err.contains("wrong rerank dialect"), "{err}");

        let missing = decode_tei_scores(br#"[{"index":0,"score":0.5}]"#, 2).unwrap_err();
        assert!(
            missing.contains("no score was returned for document 1"),
            "{missing}"
        );
        let twice = decode_tei_scores(
            br#"[{"index":0,"score":0.4},{"index":0,"score":0.6}]"#,
            2,
        )
        .unwrap_err();
        assert!(twice.contains("scored twice"), "{twice}");
    }

    #[test]
    fn rerank_kind_defaults_to_llamacpp_and_selects_tei_only_by_name() {
        assert_eq!(RerankKind::default(), RerankKind::LlamaCpp);
        assert_eq!(RerankKind::from_value("tei"), RerankKind::Tei);
        assert_eq!(RerankKind::from_value("  TEI "), RerankKind::Tei);
        assert_eq!(RerankKind::from_value("llamacpp"), RerankKind::LlamaCpp);
        // A typo (or the historical `managed`) must not silently change an existing install.
        assert_eq!(RerankKind::from_value("managed"), RerankKind::LlamaCpp);
        assert_eq!(RerankKind::Tei.as_str(), KIND_TEI);
        assert_eq!(RerankKind::LlamaCpp.as_str(), KIND_LLAMACPP);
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

    /// Install `body` at `path` as an executable WITHOUT ever holding a write fd for `path` (#575).
    ///
    /// Writing the path in place leaves it open for writing, and `execve` refuses a target with a
    /// write end open (`ETXTBSY`). A `rename` alone does not close that window either: the rename
    /// installs the staging INODE, so a staging write fd is a write fd for the executable the
    /// moment the rename lands, and Rust opens files `O_CLOEXEC` — closed at `execve`, i.e. AFTER
    /// the kernel's ETXTBSY check — so a sibling thread's `fork` copies it and poisons the exec.
    /// This test binary runs its tests on parallel threads, so that fork is not hypothetical.
    ///
    /// The write therefore runs in a short-lived `sh` child that exits before this returns: the
    /// test process never holds a write fd for the inode at `path` and a concurrent fork has
    /// nothing to copy. Same discipline as `crates/jack-cli/tests/common/mod.rs` (`write_executable`,
    /// job 73289) and `embed_server::tests::fake_server` (job 121158); `jack-sage` cannot import
    /// the jack-cli test helper, so the shape is inlined here.
    #[cfg(unix)]
    fn install_executable(path: &Path, body: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        // The parent never opens `path` for writing at all: the staging file, the chmod and the
        // rename all happen inside the short-lived `sh` child, which exits before this returns.
        let staging = path.with_extension("tmp-install");
        let status = Command::new("sh")
            .arg("-c")
            .arg("set -e; printf '%s' \"$2\" > \"$1\"; chmod 0755 \"$1\"; mv -f \"$1\" \"$3\"")
            .arg("sh")
            .arg(&staging)
            .arg(body)
            .arg(path)
            .status()
            .expect("install the fake llama-server stand-in");
        assert!(status.success(), "the stand-in installer failed: {status}");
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
        assert!(
            loc.gpu_bin.is_some(),
            "the record's Vulkan engine is the GPU tier"
        );
        assert!(loc.cpu_bin.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #505 defect 2: on a CUDA machine the reranker launches Ollama's bundled engine with the
    /// CUDA backend environment. The operator measured that engine at ~750 ms warm for the
    /// 10-document shape on the MX130; the prebuilt Vulkan engine measured 2,556 ms and missed
    /// `SAGE_RERANK_TIMEOUT_MS=2000`.
    #[test]
    fn a_cuda_device_chooses_the_bundled_cuda_engine() {
        let dir = unique_scratch("cuda-engine");
        let ollama = dir.join("ollama").join("lib").join("ollama");
        std::fs::create_dir_all(ollama.join("cuda_v12")).unwrap();
        std::fs::write(ollama.join("llama-server"), b"bin").unwrap();
        std::fs::write(ollama.join("cuda_v12").join("libggml-cuda.so"), b"so").unwrap();
        let record = dir.join("llama").join("vulkan").join("llama-server");
        std::fs::create_dir_all(record.parent().unwrap()).unwrap();
        std::fs::write(&record, b"bin").unwrap();

        let loc = RerankLocation::new(&record, dir.join("bge.gguf")).with_ollama_dir(&dir);
        let engine = loc.choose_engine(Some("cuda_v12"), None);
        let RerankEngine::Cuda(cuda) = &engine else {
            panic!("a CUDA device must choose the bundled CUDA engine: {engine:?}");
        };
        assert_eq!(cuda.bin, ollama.join("llama-server"));
        assert_eq!(cuda.backend, ollama.join("cuda_v12"));
        assert_eq!(engine.tier(), EmbedTier::Gpu);
        assert_eq!(engine.label(), "cuda_v12");
        let (library_path, backend_path) = engine.cuda_env().expect("the CUDA env pair");
        assert_eq!(
            backend_path,
            ollama.join("cuda_v12").join("libggml-cuda.so")
        );
        assert!(
            library_path.to_string_lossy().contains("cuda_v12"),
            "{library_path:?}"
        );
        assert!(
            library_path.to_string_lossy().contains("lib/ollama"),
            "{library_path:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// No usable CUDA device ⇒ the record's Vulkan/Metal prebuilt is the GPU engine, with no CUDA
    /// environment (its backend is compiled in).
    #[test]
    fn without_cuda_the_record_gpu_engine_is_chosen() {
        let dir = unique_scratch("vulkan-engine");
        let record = dir.join("llama").join("vulkan").join("llama-server");
        std::fs::create_dir_all(record.parent().unwrap()).unwrap();
        std::fs::write(&record, b"bin").unwrap();
        // The bundled engine exists, but the caller reports NO CUDA device: it must not be used.
        let ollama = dir.join("ollama").join("lib").join("ollama");
        std::fs::create_dir_all(ollama.join("cuda_v12")).unwrap();
        std::fs::write(ollama.join("llama-server"), b"bin").unwrap();
        std::fs::write(ollama.join("cuda_v12").join("libggml-cuda.so"), b"so").unwrap();

        let loc = RerankLocation::new(&record, dir.join("bge.gguf")).with_ollama_dir(&dir);
        let engine = loc.choose_engine(None, None);
        assert_eq!(engine, RerankEngine::Gpu(record));
        assert_eq!(engine.tier(), EmbedTier::Gpu);
        assert!(
            engine.cuda_env().is_none(),
            "a Vulkan prebuilt needs no CUDA env"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Neither a CUDA device nor a record GPU engine: the CPU engine is last, never a silent GPU
    /// claim.
    #[test]
    fn with_neither_gpu_engine_the_cpu_engine_is_chosen() {
        let dir = unique_scratch("cpu-only");
        let cpu = dir.join("llama").join("cpu").join("llama-server");
        std::fs::create_dir_all(cpu.parent().unwrap()).unwrap();
        std::fs::write(&cpu, b"bin").unwrap();
        let loc = RerankLocation {
            bin: cpu.clone(),
            cuda_bin: None,
            gpu_bin: None,
            cpu_bin: Some(cpu.clone()),
            gguf: dir.join("bge.gguf"),
            ollama_dir: None,
        };
        let engine = loc.choose_engine(None, None);
        assert_eq!(engine, RerankEngine::Cpu(cpu));
        assert_eq!(engine.tier(), EmbedTier::Cpu);
        assert_eq!(engine.label(), "cpu");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The operator's `OLLAMA_LLM_LIBRARY` wins over the detected device, for both `cpu` and an
    /// explicitly named CUDA runner — Ollama's own "bypass autodetection" semantics.
    #[test]
    fn an_operator_library_override_wins_over_the_device() {
        let dir = unique_scratch("override");
        let ollama = dir.join("ollama").join("lib").join("ollama");
        for variant in ["cuda_v12", "cuda_v13"] {
            std::fs::create_dir_all(ollama.join(variant)).unwrap();
            std::fs::write(ollama.join(variant).join("libggml-cuda.so"), b"so").unwrap();
        }
        std::fs::write(ollama.join("llama-server"), b"bin").unwrap();
        let record = dir.join("llama").join("vulkan").join("llama-server");
        std::fs::create_dir_all(record.parent().unwrap()).unwrap();
        std::fs::write(&record, b"bin").unwrap();

        let loc = RerankLocation::new(&record, dir.join("bge.gguf")).with_ollama_dir(&dir);
        assert_eq!(
            loc.choose_engine(Some("cuda_v12"), Some("cpu")),
            RerankEngine::Cpu(record.clone()),
            "an explicit CPU choice wins"
        );
        let engine = loc.choose_engine(Some("cuda_v12"), Some("cuda_v13"));
        assert_eq!(
            engine,
            RerankEngine::Cuda(CudaEngine {
                bin: ollama.join("llama-server"),
                backend: ollama.join("cuda_v13"),
            }),
            "an explicit CUDA runner wins over the detected variant"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Backend NAMES decide, not record order: a record that lists `cpu` first must still offer
    /// the GPU engine to the GPU tier (the same rule `pick_engines` applies to the embedder).
    #[test]
    fn a_cpu_engine_listed_first_is_still_the_cpu_engine() {
        let dir = unique_scratch("record-order");
        let etc = dir.join("etc").join("jack");
        std::fs::create_dir_all(&etc).unwrap();
        std::fs::write(
            etc.join("rerank-engine.json"),
            r#"{"schema":1,"pin":"b11510",
                "model":{"path":"lib/jack/models/bge.gguf","sha256":"x","bytes":1},
                "engines":[{"backend":"cpu","path":"lib/jack/llama/cpu/llama-server"},
                           {"backend":"vulkan","path":"lib/jack/llama/vulkan/llama-server"}]}"#,
        )
        .unwrap();
        for p in [
            "lib/jack/llama/cpu/llama-server",
            "lib/jack/llama/vulkan/llama-server",
        ] {
            std::fs::create_dir_all(dir.join(p).parent().unwrap()).unwrap();
            std::fs::write(dir.join(p), b"bin").unwrap();
        }
        std::fs::create_dir_all(dir.join("lib/jack/models")).unwrap();
        std::fs::write(dir.join("lib/jack/models/bge.gguf"), b"g").unwrap();
        let exe_dir = dir.join("bin");
        std::fs::create_dir_all(&exe_dir).unwrap();
        let loc = RerankLocation::locate_from(&exe_dir).expect("record resolves");
        assert!(
            loc.bin.ends_with("vulkan/llama-server"),
            "the preferred engine must be the GPU one: {}",
            loc.bin.display()
        );
        assert!(loc
            .cpu_bin
            .as_deref()
            .is_some_and(|p| p.ends_with("cpu/llama-server")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #505 gap 1: a FRESH home has no `<SAGE_HOME>/ollama`, so Ollama's `cuda_v12` runner does
    /// not exist yet. The installer-provided `cuda/` engine must then be the chosen engine (and
    /// the first probe candidate — the Vulkan prebuilt enumerates the MX130 as a Vulkan device and
    /// measured 2430 ms warm, over the 2000 ms budget).
    #[test]
    fn a_fresh_home_prefers_the_records_cuda_engine_and_probes_it() {
        let dir = unique_scratch("fresh-cuda");
        let etc = dir.join("etc").join("jack");
        std::fs::create_dir_all(&etc).unwrap();
        std::fs::write(
            etc.join("rerank-engine.json"),
            r#"{"schema":1,"pin":"b11510",
                "model":{"path":"lib/jack/models/bge.gguf","sha256":"x","bytes":1},
                "engines":[{"backend":"cuda","path":"lib/jack/llama/b11510/cuda/llama-server"},
                           {"backend":"vulkan","path":"lib/jack/llama/b11510/vulkan/llama-server"},
                           {"backend":"cpu","path":"lib/jack/llama/b11510/cpu/llama-server"}]}"#,
        )
        .unwrap();
        for p in [
            "lib/jack/llama/b11510/cuda/llama-server",
            "lib/jack/llama/b11510/vulkan/llama-server",
            "lib/jack/llama/b11510/cpu/llama-server",
        ] {
            std::fs::create_dir_all(dir.join(p).parent().unwrap()).unwrap();
            std::fs::write(dir.join(p), b"bin").unwrap();
        }
        std::fs::create_dir_all(dir.join("lib/jack/models")).unwrap();
        std::fs::write(dir.join("lib/jack/models/bge.gguf"), b"g").unwrap();
        let exe_dir = dir.join("bin");
        std::fs::create_dir_all(&exe_dir).unwrap();

        // No `ollama/lib/ollama` under this home: the FRESH shape that produced the Vulkan bug.
        let loc = RerankLocation::locate_from(&exe_dir)
            .expect("record resolves")
            .with_ollama_dir(&dir);
        assert!(loc.ollama_dir.is_none(), "this test models a fresh home");
        assert!(
            loc.cuda_bin.is_some(),
            "the record's shipped CUDA engine must be tracked"
        );
        let engine = loc.choose_engine(Some("cuda_v12"), None);
        assert!(
            engine.bin().ends_with("cuda/llama-server"),
            "a CUDA device on a fresh home must choose the shipped CUDA engine: {engine:?}"
        );
        assert_eq!(engine.label(), "cuda");

        let candidates = loc.engine_candidates(Some("cuda_v12"), None);
        assert_eq!(candidates[0].label(), "cuda", "{candidates:?}");
        assert_eq!(candidates[1].label(), "vulkan", "{candidates:?}");
        let probes = loc.probe_bins();
        assert!(
            probes
                .first()
                .is_some_and(|p| p.ends_with("cuda/llama-server")),
            "the CUDA engine must be probed before the Vulkan one: {probes:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A fake llama.cpp reranker: answers the two-document readiness pair at once, and sleeps
    /// `delay_ms` for the ten-document warm probe so a test can make an engine miss the budget.
    #[cfg(unix)]
    fn fake_rerank_engine(dir: &Path, delay_ms: u64) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join("llama-server");
        let body = r#"#!/usr/bin/env python3
import json, socket, sys, time
args = sys.argv[1:]
port = int(args[args.index("--port") + 1])
s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("127.0.0.1", port))
s.listen(8)
while True:
    c, _ = s.accept()
    data = b""
    while b"\r\n\r\n" not in data:
        chunk = c.recv(4096)
        if not chunk:
            break
        data += chunk
    head, _, rest = data.partition(b"\r\n\r\n")
    length = 0
    for line in head.split(b"\r\n")[1:]:
        k, _, v = line.partition(b":")
        if k.strip().lower() == b"content-length":
            length = int(v.strip() or 0)
    body = rest
    while len(body) < length:
        chunk = c.recv(length - len(body))
        if not chunk:
            break
        body += chunk
    try:
        count = len(json.loads(body.decode()).get("documents", []))
    except Exception:
        count = 2
    if count >= 10:
        time.sleep(DELAY)
    scores = [{"index": i, "relevance_score": (-0.083 if i == 0 else -10.64)}
              for i in range(count)]
    payload = json.dumps({"results": scores}).encode()
    c.sendall(("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n"
               "Content-Length: %d\r\nConnection: close\r\n\r\n" % len(payload)).encode() + payload)
    c.close()
"#
        .replace("DELAY", &format!("{:.3}", delay_ms as f64 / 1000.0));
        install_executable(&path, &body);
        path
    }

    /// #505 gap 2: an engine whose warm ten-document probe exceeds the budget is killed and the
    /// NEXT engine in preference order is tried; the accepted server names the rejection.
    #[cfg(unix)]
    #[test]
    fn an_over_budget_engine_is_rejected_and_the_next_engine_serves() {
        let dir = unique_scratch("budget-walk");
        let slow = fake_rerank_engine(&dir.join("cuda"), 2_000);
        let fast = fake_rerank_engine(&dir.join("vulkan"), 0);
        let gguf = dir.join("bge.gguf");
        std::fs::write(&gguf, b"g").unwrap();
        let loc = RerankLocation {
            bin: slow.clone(),
            cuda_bin: Some(slow),
            gpu_bin: Some(fast),
            cpu_bin: None,
            gguf,
            ollama_dir: None,
        };
        let log = dir.join("jack-rerankd.log");
        let warming =
            WarmingRerank::spawn_first(&loc, EmbedTier::Gpu, Some("cuda_v12"), None, &log)
                .expect("the slow engine spawns");
        assert_eq!(warming.engine(), "cuda");
        let mut notes = Vec::new();
        let server = warming
            .finish_best(
                &HttpRerankProbe,
                Duration::from_secs(20),
                Duration::from_millis(500),
                |note| notes.push(note.to_string()),
            )
            .expect("the fast engine must be accepted after the slow one is rejected");
        assert_eq!(
            server.engine(),
            "vulkan",
            "the over-budget CUDA engine must not be kept"
        );
        assert!(
            server
                .rejected()
                .iter()
                .any(|note| note.contains("EXCEEDS")),
            "the accepted server must carry the rejection: {:?}",
            server.rejected()
        );
        assert!(
            notes
                .iter()
                .any(|note| note.contains("engine cuda rejected")),
            "the rejection must be observable as it happens: {notes:?}"
        );
        let _ = server.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #505 gap 2: when NO installed engine meets the budget the placement fails with every
    /// measured number, so the caller's managed-sidecar fallback is loud and evidenced.
    #[cfg(unix)]
    #[test]
    fn when_every_engine_exceeds_the_budget_the_placement_fails() {
        let dir = unique_scratch("budget-all");
        let slow = fake_rerank_engine(&dir.join("vulkan"), 2_000);
        let gguf = dir.join("bge.gguf");
        std::fs::write(&gguf, b"g").unwrap();
        let loc = RerankLocation {
            bin: slow.clone(),
            cuda_bin: None,
            gpu_bin: Some(slow),
            cpu_bin: None,
            gguf,
            ollama_dir: None,
        };
        let log = dir.join("jack-rerankd.log");
        let warming = WarmingRerank::spawn_first(&loc, EmbedTier::Gpu, None, None, &log)
            .expect("the slow engine spawns");
        let err = warming
            .finish_best(
                &HttpRerankProbe,
                Duration::from_secs(20),
                Duration::from_millis(500),
                |_| {},
            )
            .expect_err("an over-budget server must never be accepted");
        assert!(
            err.contains("every reranker engine exceeded the budget"),
            "{err}"
        );
        assert!(err.contains("EXCEEDS"), "{err}");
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

    /// #575: `free_port` releases the port before the child can bind it, so a concurrent process
    /// can take it and the child dies having answered nothing. That is a lost race, not a verdict
    /// on the engine, and it must be retried on a fresh port.
    ///
    /// The fake engine fails exactly the way a lost port race does — it exits 1 on its FIRST launch
    /// and binds normally afterwards — so the retry is exercised deterministically instead of
    /// depending on winning a real race against another process.
    #[cfg(unix)]
    #[test]
    fn a_child_that_dies_before_answering_is_retried_on_a_fresh_port() {
        let dir = unique_scratch("port-collision");
        std::fs::create_dir_all(&dir).unwrap();
        let engine = dir.join("llama-server");
        let marker = dir.join("first-launch-done");
        let marker_lit = format!("\"{}\"", marker.display());
        let body = r#"#!/usr/bin/env python3
import json, os, socket, sys
if not os.path.exists(MARKER):
    open(MARKER, "w").close()
    sys.exit(1)
args = sys.argv[1:]
port = int(args[args.index("--port") + 1])
s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("127.0.0.1", port))
s.listen(8)
while True:
    c, _ = s.accept()
    data = b""
    while b"\r\n\r\n" not in data:
        chunk = c.recv(4096)
        if not chunk:
            break
        data += chunk
    head, _, rest = data.partition(b"\r\n\r\n")
    length = 0
    for line in head.split(b"\r\n")[1:]:
        k, _, v = line.partition(b":")
        if k.strip().lower() == b"content-length":
            length = int(v.strip() or 0)
    body = rest
    while len(body) < length:
        chunk = c.recv(length - len(body))
        if not chunk:
            break
        body += chunk
    try:
        count = len(json.loads(body.decode()).get("documents", []))
    except Exception:
        count = 2
    scores = [{"index": i, "relevance_score": (-0.083 if i == 0 else -10.64)}
              for i in range(count)]
    payload = json.dumps({"results": scores}).encode()
    c.sendall(("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n"
               "Content-Length: %d\r\nConnection: close\r\n\r\n" % len(payload)).encode() + payload)
    c.close()
"#
        .replace("MARKER", &marker_lit);
        install_executable(&engine, &body);
        let gguf = dir.join("bge.gguf");
        std::fs::write(&gguf, b"g").unwrap();
        let loc = RerankLocation {
            bin: engine.clone(),
            cuda_bin: None,
            gpu_bin: None,
            cpu_bin: Some(engine),
            gguf,
            ollama_dir: None,
        };
        let log = dir.join("jack-rerankd.log");
        let warming = WarmingRerank::spawn_first(&loc, EmbedTier::Cpu, None, None, &log)
            .expect("the engine spawns");
        let server = warming
            .finish_best(
                &HttpRerankProbe,
                Duration::from_secs(20),
                Duration::from_secs(10),
                |_| {},
            )
            .expect("a child that lost the port race must be retried, not reported as a failure");
        assert!(
            marker.exists(),
            "the first launch must be the one that died before answering"
        );
        let _ = server.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The retry keys on `ETXTBSY` alone: every other spawn error is a real answer about the engine
    /// and must surface on the FIRST attempt instead of burning the budget.
    #[test]
    fn only_a_busy_binary_is_a_retry_signal() {
        assert!(
            is_transient_busy(&std::io::Error::from_raw_os_error(ETXTBSY)),
            "ETXTBSY is the transient this retry exists for"
        );
        for permanent in [8_i32, 13, 20] {
            assert!(
                !is_transient_busy(&std::io::Error::from_raw_os_error(permanent)),
                "errno {permanent} is a permanent answer about the engine: it must not be retried"
            );
        }
        assert!(
            !is_transient_busy(&std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "not an os error"
            )),
            "an error with no OS errno carries no ETXTBSY and must not be retried"
        );
    }

    /// #575: a spawn that meets a TRANSIENT `ETXTBSY` stays bounded, and when the writer never
    /// closes it still reports the ORIGINAL diagnostic.
    ///
    /// This half pins the budget and the wording only. It would ALSO pass with the retry reverted —
    /// a single failed `execve` returns the same `could not start ... reranker tier` text — so it
    /// is not the gate. The retry itself is pinned by
    /// `a_transiently_busy_engine_binary_spawns_once_the_writer_closes`, which cannot pass
    /// without it.
    ///
    /// The failure is FORCED, not mocked: a real `O_WRONLY` descriptor on the engine binary is
    /// what makes `execve` refuse it with `ETXTBSY`, the same planted control
    /// `crates/jack-cli/tests/sage_wipe_empties.rs` uses.
    ///
    /// #665: [`FORK_EXEC`] is held across open→spawn→drop→spawn. The failing half cannot be made
    /// less busy by a sibling fork, but the tail ("the drop clears it") is exactly the flaky shape:
    /// a sibling's `fork` copies this handle and its child keeps the inode busy past `drop`.
    #[cfg(unix)]
    #[test]
    fn a_busy_engine_binary_is_retried_within_a_budget_then_reported() {
        let dir = unique_scratch("busy-engine");
        let engine = fake_rerank_engine(&dir.join("cpu"), 0);
        let gguf = dir.join("bge.gguf");
        std::fs::write(&gguf, b"g").unwrap();
        let log = dir.join("jack-rerankd.log");
        let spec = RerankEngine::Cpu(engine.clone());
        let port = pick_rerank_port().unwrap();

        // #665: see the sibling gate below. Held until the end of the test.
        let _no_sibling_fork = fork_exec();

        let holder = std::fs::OpenOptions::new()
            .write(true)
            .open(&engine)
            .expect("open the engine binary for writing");

        let started = Instant::now();
        match spawn_holding_lock(&spec, &gguf, port, &log) {
            Err(err) => {
                assert!(
                    err.contains("could not start") && err.contains("reranker tier"),
                    "an exhausted retry must keep the original wording: {err}"
                );
                assert!(
                    err.contains("Text file busy") || err.contains("os error 26"),
                    "the failure must still name ETXTBSY, not be rewritten: {err}"
                );
            }
            // Some kernels permit exec despite the writer (darwin was measured to). Say so rather
            // than assert a false negative: the bounded-budget clause below still holds.
            Ok(mut child) => {
                let _ = child.kill();
                let _ = child.wait();
                eprintln!(
                    "note: this kernel allowed exec with a write handle open, so ETXTBSY was not forced"
                );
            }
        }
        let waited = started.elapsed();
        assert!(
            waited < Duration::from_secs(2),
            "the retry budget must be bounded, took {waited:?}"
        );

        drop(holder);
        let port = pick_rerank_port().unwrap();
        let mut child = spawn_holding_lock(&spec, &gguf, port, &log)
            .expect("dropping the write handle must make the same spawn succeed");
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #575, the gate that CANNOT pass with the retry reverted: the write handle closes WHILE the
    /// spawn is backing off, and the same call then succeeds.
    ///
    /// This is the discriminating half. A single `execve` (the reverted code) is refused with
    /// `ETXTBSY` in microseconds and returns `Err` before the releaser fires, so the `expect` below
    /// fails. Only a bounded retry survives the refusal long enough to see the handle close.
    ///
    /// The release is timed inside the budget (`5+10+20+40+80` ms), on a thread rather than before
    /// the call, so the transient -- not the final state -- is what is exercised. On a kernel that
    /// does not enforce `ETXTBSY` (darwin was measured not to, #357) the first attempt succeeds and
    /// the assertion still holds; it simply does not gate there, which is why
    /// `a_busy_engine_binary_is_retried_within_a_budget_then_reported` pins the budget and the
    /// paraphrase-free diagnostic as well.
    ///
    /// #665: WHY THIS USED TO FLAKE, and what makes it deterministic without a sleep. Closing the
    /// `File` is not what clears `ETXTBSY`; releasing the last reference to the open file is
    /// (`__fput` on `f_count == 0`), and `fork()` had been copying the handle into another test's
    /// child, which held it until its own `execve`. So the releaser could fire at 40 ms -- well
    /// inside the budget -- and the retry would still exhaust facing a handle nobody here would
    /// ever close. Measured: 1456 ms of `ETXTBSY` past `drop(holder)` behind one parked fork,
    /// against a 155 ms budget.
    ///
    /// The test now holds [`FORK_EXEC`] for its whole open→spawn→drop window and calls
    /// [`spawn_holding_lock`], so no sibling spawn can be mid-`fork` while the handle is open. The
    /// FORCED refusal is now the planted handle and nothing else, and the retry still has to
    /// outlive it.
    ///
    /// There is no sleep left either. Releasing on a fixed 40 ms was still a wall-clock guess
    /// against a ~155 ms budget: measured here, EVERY run is refused 4 times, so the release lands
    /// at attempt ~5 and one more descheduled tick on a loaded runner spends attempt 6 and returns
    /// the reported `Err`. The releaser now waits for `BUSY_REFUSALS` to move -- the product's own
    /// first refusal -- so the release is ordered by the retry rather than timed against it, and
    /// the refusal is transient because the retry is already under way. The wait is bounded, so a
    /// spawn that is refused not at all reports that instead of hanging.
    #[cfg(unix)]
    #[test]
    fn a_transiently_busy_engine_binary_spawns_once_the_writer_closes() {
        let dir = unique_scratch("busy-transient");
        let engine = fake_rerank_engine(&dir.join("cpu"), 0);
        let gguf = dir.join("bge.gguf");
        std::fs::write(&gguf, b"g").unwrap();
        let log = dir.join("jack-rerankd.log");
        let spec = RerankEngine::Cpu(engine.clone());
        let port = pick_rerank_port().unwrap();

        // #665: held across open→spawn→drop, so no sibling fork can inherit the handle below.
        let _no_sibling_fork = fork_exec();

        let holder = std::fs::OpenOptions::new()
            .write(true)
            .open(&engine)
            .expect("open the engine binary for writing");

        // #665: synchronised on the PRODUCT, not on a wall clock. The releaser fires the moment the
        // first `execve` is actually refused, so the refusal is transient because the retry is under
        // way -- not because 40 ms happened to elapse. A CI runner that deschedules this thread for
        // longer than the budget can no longer turn a healthy retry into the reported `Err`.
        let seen = BUSY_REFUSALS.load(std::sync::atomic::Ordering::Relaxed);
        let releaser = std::thread::spawn(move || {
            // Bounded: if no refusal is ever seen the budget is the only thing left to blame, and
            // the assertion below reports that instead of hanging.
            let deadline = Instant::now() + Duration::from_secs(5);
            while BUSY_REFUSALS.load(std::sync::atomic::Ordering::Relaxed) == seen {
                if Instant::now() > deadline {
                    break;
                }
                std::thread::yield_now();
            }
            drop(holder);
        });

        let spawned = spawn_holding_lock(&spec, &gguf, port, &log);
        releaser.join().expect("the releaser thread must not panic");

        let mut child = spawned.expect(
            "a spawn refused only because the writer was still open must succeed once it closes",
        );
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #575, the proof the issue asks for: the over-budget placement decides the SAME way for many
    /// CONCURRENT placements, so a false red under CI load cannot come from this path.
    ///
    /// Concurrency is the point, not a flourish. The flake was a lost `free_port` race, so a
    /// sequential loop would never exercise the failure mode: it would pass on the broken code too.
    /// These threads place engines at the same time, which is exactly the contention that made the
    /// real suite flake, and every one of them must still reject the over-budget engine and accept
    /// the fast one.
    ///
    /// The slow engine is 1000 ms against a 500 ms budget and the fast one is 0 ms. That 2x gap is
    /// deliberate: a tighter budget would let load jitter decide a verdict here, reintroducing the
    /// very flake this test exists to disprove.
    #[cfg(unix)]
    #[test]
    fn the_budget_placement_is_stable_under_concurrent_runs() {
        let dir = unique_scratch("budget-stress");
        let slow = fake_rerank_engine(&dir.join("cuda"), 1_000);
        let fast = fake_rerank_engine(&dir.join("vulkan"), 0);
        let gguf = dir.join("bge.gguf");
        std::fs::write(&gguf, b"g").unwrap();
        let log = dir.join("jack-rerankd.log");
        let loc = RerankLocation {
            bin: slow.clone(),
            cuda_bin: Some(slow),
            gpu_bin: Some(fast),
            cpu_bin: None,
            gguf,
            ollama_dir: None,
        };
        const THREADS: usize = 4;
        const RUNS: usize = 3;
        std::thread::scope(|scope| {
            for thread in 0..THREADS {
                let loc = &loc;
                let log = &log;
                scope.spawn(move || {
                    for run in 0..RUNS {
                        place_one(loc, log)
                            .unwrap_or_else(|err| panic!("thread {thread} run {run}: {err}"));
                    }
                });
            }
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One placement that must reject the over-budget CUDA engine and serve from the fast one.
    ///
    /// `Err` carries the reason, so the caller can name the thread and run it happened in.
    #[cfg(unix)]
    fn place_one(loc: &RerankLocation, log: &Path) -> Result<(), String> {
        let warming = WarmingRerank::spawn_first(loc, EmbedTier::Gpu, Some("cuda_v12"), None, log)
            .map_err(|e| format!("the slow engine must spawn: {e}"))?;
        let server = warming.finish_best(
            &HttpRerankProbe,
            Duration::from_secs(30),
            Duration::from_millis(500),
            |_| {},
        )?;
        let engine = server.engine().to_string();
        let _ = server.stop();
        if engine != "vulkan" {
            return Err(format!("expected vulkan to win, got {engine}"));
        }
        Ok(())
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
            RerankKind::LlamaCpp,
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
        let _ = post_reranker_settings(
            &addr,
            &key,
            false,
            None,
            RerankKind::LlamaCpp,
            Duration::from_secs(3),
        );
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
            RerankKind::LlamaCpp,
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
            engine: "vulkan".to_string(),
            url: "http://127.0.0.1:9502".to_string(),
            port: 9502,
            model: JACK_MODEL.to_string(),
            log: PathBuf::from("/tmp/jack-rerankd.log"),
            startup: Duration::from_millis(5463),
            warm: Duration::from_millis(750),
            rejected: Vec::new(),
            load: crate::placement::LoadCheck::Verified(crate::placement::Residency::Gpu {
                offloaded: 29,
                layers: 29,
            }),
        };
        let report = server.report();
        assert!(report.contains("cold readiness 5463 ms"), "{report}");
        assert!(report.contains("warm 10-doc probe 750 ms"), "{report}");
        // #581: the verdict is carried on the same line, so an accepted engine states where it ran.
        assert!(report.contains("load check: verified (gpu"), "{report}");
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
