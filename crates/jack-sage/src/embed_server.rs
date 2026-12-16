//! The **process** half of the local embedding tier (#227, #357 S4).
//!
//! [`crate::embed_tier`] answers *which* candidate wins a probe; it deliberately does not
//! own a process. This module owns the process: it locates Jack's installed, prebuilt
//! `llama-server` and the pinned GGUF, builds the argv the operator's measurement pinned,
//! spawns the server on loopback, waits until it answers a [`EMBED_DIM`]-wide probe, falls
//! back **GPU → CPU** when a tier does not come up, and `kill` + `wait`s every loser and the
//! eventual winner so nothing outlives Jack.
//!
//! The argv is not incidental: `gte-Qwen2` is bidirectional, and llama.cpp runs Qwen2
//! **causally** by default, which agrees with the remote fp16 embedder at only cos 0.85-0.92
//! — far too low to share stored vectors. `--override-kv qwen2.attention.causal=bool:false`
//! plus `--pooling last` is what takes agreement to cos 0.9997+ (issue note 18516). A
//! selector that launched the server with any other pooling would silently fill one store
//! with incomparable vectors, so the flags live here as constants and a test asserts them.
//!
//! ## Wiring — one server per node (#227)
//!
//! The server is a child of **Jack's SAGE node**, not of one Jack process: it is started when
//! a Jack STARTS its own node, recorded in the node's sentinel, joined by later attachers, and
//! stopped when the LAST attacher leaves — one 2 GB GPU cannot hold two servers. The call site
//! is `crates/jack-cli/src/sage_node.rs`, which calls [`start_tiered`] and exports the winner's
//! [`StartedTier::url`] as `JACK_EMBED_URL` for the wire.
//!
//! `semantic_degraded` then tells the truth: it is derived from whether that URL is configured
//! (`crate::wire`'s `HttpSageConfig::semantic_degraded`), so it is false only while a real tier
//! is serving. A measured "nothing answered" sets `crate::wire::EMBED_DOWN_ENV`, so a
//! configured-but-dead endpoint does not read as semantic (the #217 class).
//!
//! ## Tier truth, and one limitation to keep honest
//!
//! `gpu` here means the launch profile that answered the probe: `-ngl 99`. A **CPU-only**
//! build of llama.cpp ignores `-ngl` (with a warning) and still serves, so on an install that
//! ships only the CPU binary the `gpu` profile can answer *from the CPU*. The probe cannot
//! distinguish that; only the server's own report (`offloaded N/M layers to GPU` on its
//! log/`/props`) can. That confirmation is a follow-up for the install that pins the
//! Vulkan-and-CPU pair, and until it exists the tier name must not be read as a speed claim.
//!
//! ## The order is REMOTE first (#475)
//!
//! #227 shipped **local GPU → local CPU → configured remote**. #475 inverts the remote: when the
//! operator configured one it is the **first** candidate, because the fleet host's gte embedder is
//! faster than this laptop's GPU and the laptop card is wanted for SAGE's judge later. The local
//! tier is the **automatic fallback**, taken when the remote is unreachable, answers the wrong
//! width, or misses the bounded probe deadline ([`crate::embed_tier::PROBE_TIMEOUT`]) — a *slow*
//! remote is a failed remote, so a wedged endpoint cannot hang the node start.
//!
//! Interchangeability is measured, not assumed: the fleet host serves
//! `Alibaba-NLP/gte-Qwen2-1.5B-instruct` and the laptop `gte-Qwen2-1.5B-instruct`, both answering
//! 1536-dim vectors at cosine 0.999+ against each other (#475 notes 24991/25004), so both are
//! mapped to ONE canonical namespace (`jack_dynmem::canonical_namespace`) and the producing
//! endpoint is recorded separately as provenance. The probe text is sent verbatim — the remote
//! appends its own `<|endoftext|>`; appending it here would double it.
//!
//! ## GPU first, CPU only for what does not fit (#505)
//!
//! #452 pinned SAGE's judge to the CPU and let this embedder keep the card. #505 is the operator
//! ruling that supersedes the pin: every local model goes on the GPU first, and only a model that
//! does not fit falls back to the CPU. The placement layer
//! ([`crate::placement`]) decides whether this embedder fits beside the reranker and the judge;
//! [`start_tiered_with_order`] receives that decision as a tier order. The default remains the
//! shipped GPU → CPU fallback, which is what an unprobeable inventory gets, and a device with no
//! GPU still falls back to the CPU tier as it always did.

use crate::embed_tier::{Candidate, EmbedProbe, EmbedTier, Skipped, TierChoice, EMBED_DIM};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};
// #489 rule 2: `pre_exec` is how the child is armed with `PR_SET_PDEATHSIG` before `exec`.
#[cfg(target_os = "linux")]
use std::os::unix::process::CommandExt;

/// The model name sent in the OpenAI `/v1/embeddings` request body. Every tier serves the
/// same model so stored vectors stay comparable (issue note 18510).
pub const EMBED_MODEL_NAME: &str = "gte-Qwen2-1.5B-instruct";

/// llama.cpp pooling strategy. `last` (with the causal override below) is what matches the
/// remote embedder at cos 0.9997+; mean pooling is wrong (0.51-0.62, note 18516).
pub const POOLING: &str = "last";

/// The causal override that makes llama.cpp run Qwen2 **bidirectionally**, as the model was
/// trained. Without it the cosine against the remote embedder collapses to 0.85-0.92.
pub const CAUSAL_OVERRIDE: &str = "qwen2.attention.causal=bool:false";

/// `-ngl` for the GPU tier: offload every layer the 2 GB MX130 can hold.
pub const GPU_LAYERS: &str = "99";

/// `-ngl` for the CPU tier: keep every layer on the CPU.
pub const CPU_LAYERS: &str = "0";

/// How many times the residency check asks the driver before it believes a `false` (#48).
///
/// The driver registers a compute process a moment after it starts, and the check runs the
/// instant the probe has answered. A single sample can therefore read `false` for a server that
/// is in fact resident, which would demote a working GPU tier to the CPU for nothing.
pub const RESIDENCY_ATTEMPTS: usize = 3;

/// The gap between those attempts.
pub const RESIDENCY_RETRY: Duration = Duration::from_millis(150);

/// What the host can say about where a process's memory actually lives (#48).
///
/// The `gpu` label is otherwise only a claim about the **argv**: a CPU-only engine ignores
/// `-ngl` with a warning and serves the probe from the CPU, so the profile that answered is not
/// evidence of residency. `Some(true)`/`Some(false)` are a measurement; `None` means the host
/// could not say (no `nvidia-smi`, a non-Linux target, or a failed run) and the check **fails
/// open** — an unanswerable host must never cost a working tier.
pub trait DeviceQuery {
    /// Does `pid` hold VRAM on any device? `None` when this host cannot tell.
    fn holds_vram(&self, pid: u32) -> Option<bool>;
}

/// The real query: the driver's own list of compute processes.
pub struct NvidiaSmi;

impl DeviceQuery for NvidiaSmi {
    fn holds_vram(&self, pid: u32) -> Option<bool> {
        if cfg!(not(target_os = "linux")) {
            return None;
        }
        let out = Command::new("nvidia-smi")
            .args(["--query-compute-apps=pid", "--format=csv,noheader"])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let listed = String::from_utf8_lossy(&out.stdout).into_owned();
        Some(pid_listed(&listed, pid))
    }
}

/// Is `pid` one of the pids in an `nvidia-smi` compute-process listing? (pure, so it is testable
/// without a driver — the listing is one pid per line, sometimes with a trailing comma.)
#[must_use]
pub fn pid_listed(listing: &str, pid: u32) -> bool {
    let wanted = pid.to_string();
    listing
        .split_whitespace()
        .any(|field| field.trim_end_matches(',') == wanted)
}

/// Ask until the answer is `true`, the host says it cannot tell, or the attempts run out (#48).
///
/// A `false` only after every attempt is the finding worth acting on: the tier answered from
/// somewhere other than the device it claims.
fn confirmed_resident(query: &dyn DeviceQuery, pid: u32) -> Option<bool> {
    for attempt in 0..RESIDENCY_ATTEMPTS {
        match query.holds_vram(pid) {
            Some(true) => return Some(true),
            Some(false) if attempt + 1 < RESIDENCY_ATTEMPTS => std::thread::sleep(RESIDENCY_RETRY),
            other => return other,
        }
    }
    Some(false)
}

/// `-c` for every tier: the context the server allocates. `llama-server` defaults to 32768,
/// which no 2 GB GPU can hold — the operator's MX130 run failed with
/// `ErrorOutOfDeviceMemory` before the model answered. The 2026-10-28 hand run fit the model
/// and the server at `-c 2048` in 1,948 MiB. An embedding request is one short text, so this
/// window is a MEMORY bound, not a capability: 512 tokens (roughly 2,000 characters) covers
/// the recall queries and memory statements this server embeds. A longer input is **truncated**
/// to this many tokens by `llama-server` (it logs `truncated = N`); it is never silently widened.
///
/// Measured on the fleet host (2026-11-03, pinned `gte-Qwen2-1.5B-instruct-Q8_0`, CPU `-ngl 0`):
/// 2048→512 with the batch pinned reclaimed ~47 MB of resident memory on a build without the
/// ARM weight-repack copy. With `--repack` on (the ARM default) that 1.5 GB copy dominates and
/// the delta is inside run-to-run noise — the ~2 GB floor is the Q8_0 weights themselves.
pub const CONTEXT_SIZE: &str = "512";

/// `-b` for every tier: the logical batch. `llama-server` forces `n_batch == n_ubatch` for an
/// `--embedding` server (on the 2048 default it logged `setting n_batch = n_ubatch = 512`), so
/// pin it to the context instead of relying on that override. One request is one text; a logical
/// batch larger than the context is a budget nothing can use.
pub const BATCH_SIZE: &str = "512";

/// `-ub` for every tier: the physical batch. Equal to [`BATCH_SIZE`] so the launch states the
/// budget it actually runs rather than depending on the server's silent clamp.
pub const UBATCH_SIZE: &str = "512";

/// Env override for the `llama-server` binary (wins over the install record).
pub const BIN_ENV: &str = "JACK_LLAMA_SERVER_BIN";

/// Env override for the pinned GGUF (wins over the install record).
pub const GGUF_ENV: &str = "JACK_EMBED_GGUF";

/// Install-written record naming the local server, relative to the executable's directory —
/// the same `<exe_dir>/../etc/jack/` layout the installer uses for the managed judge and the
/// managed embedder (#226/#272). `install.sh`/`install.ps1` write `embed-engine.json` (fields
/// `schema`, `pin`, `dim`, `model{path,…}`, `engines[{backend,path,…}]`); every path in it is
/// relative to the install **prefix**, which is the record's grandparent directory.
const MANIFEST_REL: &str = "../etc/jack/embed-engine.json";

/// How long to wait for a tier to answer its probe before falling back. CPU model load of a
/// ~1.9 GB GGUF can take a few seconds; 120 s is generous without hanging a start forever.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(120);

/// How often to re-probe while a tier is still loading.
const POLL_INTERVAL: Duration = Duration::from_millis(200);

/// The install record (#226/#227). Only the fields the runtime needs are read; unknown ones are
/// ignored, so the installer can add facts without breaking an older Jack.
#[derive(Debug, serde::Deserialize)]
pub(crate) struct InstallRecord {
    /// The pinned GGUF.
    pub(crate) model: ModelRecord,
    /// The prebuilt engines, GPU first (`vulkan`/`metal`, then `cpu`).
    #[serde(default)]
    pub(crate) engines: Vec<EngineEntry>,
}

/// The model half of the install record.
#[derive(Debug, serde::Deserialize)]
pub(crate) struct ModelRecord {
    /// Prefix-relative path to the GGUF.
    pub(crate) path: String,
}

/// One prebuilt engine in the install record.
#[derive(Debug, serde::Deserialize)]
pub(crate) struct EngineEntry {
    /// The launch profile the prebuilt was built for: `vulkan`, `metal`, or `cpu`.
    backend: String,
    /// Prefix-relative path to its `llama-server`.
    pub(crate) path: String,
}

impl EngineEntry {
    /// The launch profile this engine was built for (`vulkan`, `metal`, `cpu`, …).
    pub(crate) fn backend(&self) -> &str {
        &self.backend
    }
}

/// Whether a record `backend` names a GPU launch profile. The installer's ORDER is not the
/// contract — the backend name is, so a record that lists `cpu` first is still tried on the GPU
/// before it falls back.
pub(crate) fn is_gpu_backend(backend: &str) -> bool {
    matches!(
        backend.to_ascii_lowercase().as_str(),
        "vulkan" | "metal" | "gpu" | "cuda" | "rocm"
    )
}

/// Where the local embedding server and its model live, once found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerLocation {
    /// The prebuilt `llama-server` binary (the GPU-preferred engine).
    pub bin: PathBuf,
    /// The CPU engine when the install shipped a separate one. The CPU tier uses it; without it
    /// the CPU tier runs `bin` with `-ngl 0` (a GPU build restricted to the CPU).
    pub cpu_bin: Option<PathBuf>,
    /// The pinned GGUF model.
    pub gguf: PathBuf,
}

impl ServerLocation {
    /// Build a location from paths that are already known (used by tests and by callers that
    /// resolved the install record themselves).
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

    /// Find the server the way a running Jack sees it: the two env overrides win; otherwise
    /// the install record under `<jack-exe>/../etc/jack/embed-engine.json`.
    ///
    /// # Errors
    ///
    /// A named reason when the overrides are incomplete, the record is absent, malformed, or
    /// names files that are not there. It never returns a guessed path — an absent local tier
    /// is reported, not fabricated (the #217 defect class).
    pub fn locate() -> Result<Self, String> {
        let bin = env_path(BIN_ENV);
        let gguf = env_path(GGUF_ENV);
        match (bin, gguf) {
            (Some(bin), Some(gguf)) => Self::new(bin, gguf).verified(),
            (None, None) => {
                let exe = std::env::current_exe().map_err(|e| {
                    format!(
                        "could not locate jack's own executable to find the install prefix: {e}"
                    )
                })?;
                let dir = exe.parent().ok_or_else(|| {
                    "jack's executable has no parent directory to resolve the install record"
                        .to_string()
                })?;
                Self::locate_from(dir)
            }
            _ => Err(format!(
                "set BOTH {BIN_ENV} and {GGUF_ENV}, or neither (one was set); refusing to mix \
                 an override with the install record"
            )),
        }
    }

    /// Find the server from an executable directory, reading only the install record. Split
    /// out from [`Self::locate`] so the record rule is provable without touching the real env.
    ///
    /// # Errors
    ///
    /// A named reason when the record is absent/malformed or names files that are not there.
    pub fn locate_from(exe_dir: &Path) -> Result<Self, String> {
        let manifest = exe_dir.join(MANIFEST_REL);
        if !manifest.is_file() {
            return Err(format!(
                "no local embedding server: set {BIN_ENV} and {GGUF_ENV}, or install the pinned \
                 llama-server + GGUF (no install record at {})",
                manifest.display()
            ));
        }
        let text = std::fs::read_to_string(&manifest)
            .map_err(|e| format!("read {}: {e}", manifest.display()))?;
        let record: InstallRecord = serde_json::from_str(&text)
            .map_err(|e| format!("parse {}: {e}", manifest.display()))?;
        // The record lives at `<prefix>/etc/jack/`, but the paths inside it are relative to the
        // install prefix — not to the record's directory. `MANIFEST_REL` is anchored at
        // `<exe_dir>/..` and jack lives at `<prefix>/bin`, so the prefix is the executable
        // directory's parent. Deriving it from the record's directory would land on
        // `<prefix>/etc` and misplace every engine and the GGUF.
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

    /// Assert both files exist, naming the missing one. A record that points at nothing is a
    /// loud failure, not an empty local tier.
    fn verified(self) -> Result<Self, String> {
        if !self.bin.is_file() {
            return Err(format!(
                "the embedding server binary is missing at {} (install may have been skipped)",
                self.bin.display()
            ));
        }
        if !self.gguf.is_file() {
            return Err(format!(
                "the pinned GGUF is missing at {} (install may have been skipped)",
                self.gguf.display()
            ));
        }
        Ok(self)
    }
}

/// A running local embedding server, with the tier it actually serves and why the other lost.
///
/// Dropping it `kill` + `wait`s the child, so a [`LocalServer`] that goes out of scope can
/// never leak a llama-server. [`Self::stop`] returns the reaped status explicitly.
#[derive(Debug)]
pub struct LocalServer {
    /// The live child; `None` once it has been stopped or handed off.
    child: Option<Child>,
    /// The winning candidate: its tier, URL, and model.
    candidate: Candidate,
    /// Tiers tried and rejected before the winner, with their reasons (empty for a GPU win).
    skipped: Vec<Skipped>,
    /// How long the winner took to answer its first probe.
    startup: Duration,
}

impl LocalServer {
    /// Start the first local tier that answers a [`EMBED_DIM`]-wide probe, GPU before CPU.
    ///
    /// # Errors
    ///
    /// A single reason naming **every** tier's rejection when neither the GPU nor the CPU
    /// tier came up (unreachable, a wrong-width vector, a child that exited, or a spawn
    /// failure). It never returns a server that has not answered the probe.
    pub fn start<P: EmbedProbe>(loc: &ServerLocation, probe: &P) -> Result<Self, String> {
        Self::start_within(loc, probe, STARTUP_TIMEOUT)
    }

    /// [`Self::start`] with an explicit readiness timeout (tests use a short one).
    ///
    /// # Errors
    ///
    /// As [`Self::start`].
    pub fn start_within<P: EmbedProbe>(
        loc: &ServerLocation,
        probe: &P,
        timeout: Duration,
    ) -> Result<Self, String> {
        Self::start_within_order(loc, probe, timeout, &[EmbedTier::Gpu, EmbedTier::Cpu])
    }

    /// [`Self::start_within`] with the tier order supplied by the placement layer (#505).
    ///
    /// A local embedder that the fit calculation placed on the CPU starts with `[Cpu]` alone, so
    /// it never spends the GPU tier's 120 s readiness window on an allocation that cannot fit. The
    /// shipped GPU → CPU order remains the default for an unverified inventory, where the probe is
    /// what discovers that the GPU tier does not come up.
    ///
    /// # Errors
    ///
    /// As [`Self::start`].
    pub fn start_within_order<P: EmbedProbe>(
        loc: &ServerLocation,
        probe: &P,
        timeout: Duration,
        order: &[EmbedTier],
    ) -> Result<Self, String> {
        Self::start_within_order_with(loc, probe, timeout, order, &NvidiaSmi)
    }

    /// [`Self::start_within_order`] with the residency check's host query injected (#48).
    ///
    /// Tests use this to make a host's GPU residency answerable, or unanswerable, without a driver.
    ///
    /// # Errors
    ///
    /// As [`Self::start`].
    pub fn start_within_order_with<P: EmbedProbe>(
        loc: &ServerLocation,
        probe: &P,
        timeout: Duration,
        order: &[EmbedTier],
        devices: &dyn DeviceQuery,
    ) -> Result<Self, String> {
        let mut skipped: Vec<Skipped> = Vec::new();
        for &tier in order {
            match try_tier(loc, tier, probe, timeout, devices) {
                Ok((child, candidate, startup)) => {
                    return Ok(Self {
                        child: Some(child),
                        candidate,
                        skipped,
                        startup,
                    });
                }
                Err(reason) => skipped.push(Skipped { tier, reason }),
            }
        }
        let detail = skipped
            .iter()
            .map(|s| format!("{}: {}", s.tier.as_str(), s.reason))
            .collect::<Vec<_>>()
            .join("; ");
        Err(format!(
            "no local embedding tier answered a {EMBED_DIM}-dim probe ({detail})"
        ))
    }

    /// The tier actually serving requests (`gpu` or `cpu`).
    #[must_use]
    pub fn tier(&self) -> &'static str {
        self.candidate.tier.as_str()
    }

    /// The full OpenAI `/v1/embeddings` URL to export as `JACK_EMBED_URL`.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.candidate.url
    }

    /// The model name to send (and to tag vectors with, #827).
    #[must_use]
    pub fn model(&self) -> &str {
        &self.candidate.model
    }

    /// The pid of the live child, for a reaper that signals by pid.
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    /// How long the winner took to answer its first probe.
    #[must_use]
    pub fn startup(&self) -> Duration {
        self.startup
    }

    /// The tier in use and why every other candidate lost — always non-empty.
    #[must_use]
    pub fn report(&self) -> String {
        TierChoice {
            chosen: Some(self.candidate.clone()),
            skipped: self.skipped.clone(),
        }
        .reason()
    }

    /// Hand the child to a caller that owns its own reaper (Jack's node reaper, #218).
    pub fn into_child(mut self) -> Option<Child> {
        self.child.take()
    }

    /// `kill` + `wait` the child and return its reaped status (`None` if it was already
    /// handed off). Reaping, not merely signalling, is the point: a `kill` without `wait`
    /// leaves a zombie.
    pub fn stop(mut self) -> Option<ExitStatus> {
        let mut child = self.child.take()?;
        let _ = child.kill();
        child.wait().ok()
    }
}

impl Drop for LocalServer {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// The tier a session should use after the GPU → CPU → configured-remote probe (#227).
///
/// Unlike [`LocalServer`], holding this does not imply a child: the remote tier is an endpoint.
/// [`Self::into_local`] hands the child to the caller's reaper when one exists.
#[derive(Debug)]
pub enum StartedTier {
    /// A local `llama-server` child is live and answered the probe.
    Local(LocalServer),
    /// No local tier came up; the user's **explicitly configured** remote answered instead.
    Remote {
        /// The endpoint that answered.
        candidate: Candidate,
        /// Why each local tier (and any unconfigured remote) lost.
        skipped: Vec<String>,
    },
}

impl StartedTier {
    /// The tier actually serving requests (`gpu`, `cpu`, or `remote`).
    #[must_use]
    pub fn tier(&self) -> &'static str {
        match self {
            Self::Local(server) => server.tier(),
            Self::Remote { candidate, .. } => candidate.tier.as_str(),
        }
    }

    /// The full OpenAI `/v1/embeddings` URL to export as `JACK_EMBED_URL`.
    #[must_use]
    pub fn url(&self) -> &str {
        match self {
            Self::Local(server) => server.url(),
            Self::Remote { candidate, .. } => &candidate.url,
        }
    }

    /// The model name to send with each request.
    #[must_use]
    pub fn model(&self) -> &str {
        match self {
            Self::Local(server) => server.model(),
            Self::Remote { candidate, .. } => &candidate.model,
        }
    }

    /// The pid of the local child, or `None` for the remote tier.
    pub fn pid(&self) -> Option<u32> {
        match self {
            Self::Local(server) => server.pid(),
            Self::Remote { .. } => None,
        }
    }

    /// Whether a non-empty API key will be sent to this tier — never the key itself.
    #[must_use]
    pub fn uses_api_key(&self) -> bool {
        match self {
            Self::Local(_) => false,
            Self::Remote { candidate, .. } => candidate.has_api_key(),
        }
    }

    /// The tier in use and why every other candidate lost — always names the losers.
    ///
    /// #475: the report is printed on startup and stored in the node sentinel, so it must never
    /// carry the API key; nothing here reads it (a [`jack_config::Secret`] cannot be printed).
    #[must_use]
    pub fn report(&self) -> String {
        match self {
            Self::Local(server) => server.report(),
            Self::Remote { candidate, skipped } => {
                let mut parts = vec![format!(
                    "{}: answered a {EMBED_DIM}-dim vector",
                    candidate.tier.as_str()
                )];
                parts.extend(skipped.iter().cloned());
                parts.join("; ")
            }
        }
    }

    /// Hand the local child to the caller's reaper (the node's teardown); `None` for remote.
    pub fn into_local(self) -> Option<LocalServer> {
        match self {
            Self::Local(server) => Some(server),
            Self::Remote { .. } => None,
        }
    }
}

/// Start the embedding tier Jack should use: the explicitly configured **remote first**, then the
/// installed local server **GPU → CPU** as the automatic fallback (#475).
///
/// `remote` is `None` when the operator configured none — an unconfigured tier has nothing to
/// probe, and inventing an endpoint would be worse than none. A configured remote that does not
/// answer (unreachable, wrong width, or past [`crate::embed_tier::PROBE_TIMEOUT`]) is skipped with
/// its reason and the local tiers are tried, so the fallback is automatic and reported, never
/// silent.
///
/// # Errors
///
/// Every candidate's rejection in one line when no tier answered — never a bare "no embedder".
pub fn start_tiered<P: EmbedProbe>(
    remote: Option<Candidate>,
    probe: &P,
) -> Result<StartedTier, String> {
    start_tiered_with_order(remote, probe, &[EmbedTier::Gpu, EmbedTier::Cpu])
}

/// [`start_tiered`] with the local tier order chosen by the placement layer (#505).
///
/// The configured remote is still the first candidate (#475); `order` only decides which LOCAL
/// tiers are tried, and in what order, when the remote does not answer. A CPU-placed embedder
/// passes `[Cpu]`; an unverified one keeps `[Gpu, Cpu]`.
///
/// # Errors
///
/// Every candidate's rejection in one line when no tier answered — never a bare "no embedder".
pub fn start_tiered_with_order<P: EmbedProbe>(
    remote: Option<Candidate>,
    probe: &P,
    order: &[EmbedTier],
) -> Result<StartedTier, String> {
    start_tiered_at(ServerLocation::locate(), remote, probe, order)
}

/// [`start_tiered`] with the local lookup already resolved, so the fallback is testable
/// without an install.
fn start_tiered_at<P: EmbedProbe>(
    local: Result<ServerLocation, String>,
    remote: Option<Candidate>,
    probe: &P,
    order: &[EmbedTier],
) -> Result<StartedTier, String> {
    start_tiered_at_with(local, remote, probe, order, &NvidiaSmi)
}

/// [`start_tiered_at`] with the residency query injected (#48), so a test can decide what the
/// host can say about a GPU launch instead of inheriting `nvidia-smi` from the runner.
fn start_tiered_at_with<P: EmbedProbe>(
    local: Result<ServerLocation, String>,
    remote: Option<Candidate>,
    probe: &P,
    order: &[EmbedTier],
    devices: &dyn DeviceQuery,
) -> Result<StartedTier, String> {
    let mut skipped: Vec<String> = Vec::new();
    // #475: the configured remote is the FIRST candidate. The local GPU → CPU fallback below is
    // automatic — an absent, unreachable, wrong-width or too-slow remote is one more named skip.
    if let Some(candidate) = remote {
        match probe.embedding(&candidate) {
            Ok(vector) if vector.len() == EMBED_DIM => {
                // No local child is spawned: the fallback is not warmed in the background.
                return Ok(StartedTier::Remote { candidate, skipped });
            }
            Ok(vector) => skipped.push(format!(
                "remote: answered a {}-dim vector, expected {EMBED_DIM} (a different embedding \
                 space)",
                vector.len()
            )),
            Err(reason) => skipped.push(format!("remote: did not answer: {reason}")),
        }
    } else {
        skipped.push("remote: not configured".to_string());
    }
    match local {
        Ok(loc) => {
            match LocalServer::start_within_order_with(&loc, probe, STARTUP_TIMEOUT, order, devices)
            {
                Ok(server) => return Ok(StartedTier::Local(server)),
                Err(reason) => skipped.push(reason),
            }
        }
        Err(reason) => {
            // No installed server: every local tier in the chosen order is unavailable, for that
            // same reason. Name only the tiers this placement actually asked for (#505).
            for tier in order {
                skipped.push(format!("{}: {reason}", tier.as_str()));
            }
        }
    }
    Err(format!(
        "no embedding tier answered a {EMBED_DIM}-dim probe ({})",
        skipped.join("; ")
    ))
}

/// Spawn one tier, wait for readiness, and reap the child if it did not come up.
fn try_tier<P: EmbedProbe>(
    loc: &ServerLocation,
    tier: EmbedTier,
    probe: &P,
    timeout: Duration,
    devices: &dyn DeviceQuery,
) -> Result<(Child, Candidate, Duration), String> {
    let port = free_port()?;
    let candidate = Candidate::new(
        tier,
        format!("http://127.0.0.1:{port}/v1/embeddings"),
        EMBED_MODEL_NAME,
    );
    let mut child = spawn(loc, tier, port)?;
    let startup = match wait_ready(&mut child, &candidate, probe, timeout) {
        Ok(startup) => startup,
        Err(reason) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(reason);
        }
    };
    // #48: an answered probe proves the engine SERVES, not where it serves from. A CPU-only
    // engine ignores `-ngl` and still answers, so the `gpu` profile alone would label a CPU
    // residency as `gpu`. Reject that here and let the caller's order fall through to the CPU
    // tier, which then labels itself honestly. `None` (host cannot tell) keeps the tier as it
    // was: an unanswerable host must never cost a working embedder.
    if tier == EmbedTier::Gpu {
        let pid = child.id();
        if let Some(false) = confirmed_resident(devices, pid) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "answered from the CPU: `-ngl {GPU_LAYERS}` ignored, pid {pid} holds no VRAM"
            ));
        }
    }
    Ok((child, candidate, startup))
}

/// The argv this module launches, minus the program itself. Split out so the load-bearing
/// flags are asserted without a server.
fn launch_args(gguf: &Path, tier: EmbedTier, port: u16) -> Vec<String> {
    let layers = match tier {
        EmbedTier::Gpu => GPU_LAYERS,
        EmbedTier::Cpu => CPU_LAYERS,
        // The remote tier is an endpoint, not a child; it never reaches this function.
        EmbedTier::Remote => CPU_LAYERS,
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
        POOLING.to_string(),
        "--override-kv".to_string(),
        CAUSAL_OVERRIDE.to_string(),
        "-ngl".to_string(),
        layers.to_string(),
        "-c".to_string(),
        CONTEXT_SIZE.to_string(),
        "-b".to_string(),
        BATCH_SIZE.to_string(),
        "-ub".to_string(),
        UBATCH_SIZE.to_string(),
    ]
}

/// Spawn `llama-server` on one loopback port, with output discarded like the node child's.
///
/// #489 rule 2: the child is armed with `PR_SET_PDEATHSIG` on Linux, so the kernel kills it when
/// its parent dies. Nothing else ties its life to an owner: `stdin/stdout/stderr` are `/dev/null`
/// and there is no controlling terminal, so a Jack that is **SIGKILLed** — which runs no exit hook
/// and therefore no [`LocalServer::drop`] — used to leave the server re-parented to
/// `systemd --user` until the next Jack happened to reap it. One such orphan held 8.7 GB over 27 h
/// (issue #489). The signal is `SIGKILL` rather than `SIGTERM` on purpose: a `llama-server`
/// mid-request must not be given time to finish, and the vectors it would have produced are
/// already lost with its owner.
///
/// The `kill_on_drop`/`stop` paths and the node teardown (`stop_embed_locked`) remain: they are
/// the graceful route, and this is the backstop for the one path they cannot cover.
///
/// The parent the kernel watches is the **thread** that called `spawn`, not the process — so this
/// must be called from a thread that lives as long as the session. Today it is: the callers are
/// `-p`/`--dump-*` (the main thread under `block_on`) and the interactive start (a tokio worker,
/// which is pooled for the runtime's lifetime, not per task). A `spawn_blocking` caller would be a
/// bug — the blocking pool retires idle threads and the kernel would then kill a healthy embedder.
/// The node child deliberately does NOT carry this signal (#260 — the node's lifetime is the
/// attacher LEASE), but the embedder is not shared that way: it belongs to the process that spawned
/// it.
fn spawn(loc: &ServerLocation, tier: EmbedTier, port: u16) -> Result<Child, String> {
    let bin = loc.bin_for(tier);
    let mut command = Command::new(bin);
    command
        .args(launch_args(&loc.gguf, tier, port))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: the hook runs between `fork` and `exec`, where only async-signal-safe calls are
    // allowed. `prctl`/`getppid` are single syscalls with no allocation and no lock, and
    // `libc::_exit` is async-signal-safe too — the correct way to report a failure from here,
    // because returning an `io::Error` would unwind a freshly forked child.
    #[cfg(target_os = "linux")]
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
            // The classic `PR_SET_PDEATHSIG` race: the signal is armed by THIS child, so a parent
            // that died between `fork` and this call leaves a child the kernel will never signal.
            // Re-reading the parent closes it — `1` means we were already re-parented to init, so
            // no owner exists to die and the backstop could never fire. Exit rather than serve an
            // embedder nothing owns (the exact #489 orphan, only sooner).
            if libc::getppid() == 1 {
                libc::_exit(126);
            }
            Ok(())
        });
    }
    command.spawn().map_err(|e| {
        format!(
            "could not start {} ({} tier): {e}",
            bin.display(),
            tier.as_str()
        )
    })
}

/// Poll `probe` until the candidate answers a [`EMBED_DIM`]-wide vector, the child exits, or
/// the timeout elapses. Returns the time to first answer.
fn wait_ready<P: EmbedProbe>(
    child: &mut Child,
    candidate: &Candidate,
    probe: &P,
    timeout: Duration,
) -> Result<Duration, String> {
    let started = Instant::now();
    loop {
        // A child that already exited will never bind the port; say so at once instead of
        // burning the whole timeout on connection refusals.
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!(
                "the server exited before answering the probe ({status})"
            ));
        }
        match probe.embedding(candidate) {
            Ok(vector) if vector.len() == EMBED_DIM => return Ok(started.elapsed()),
            Ok(vector) => {
                return Err(format!(
                    "answered a {}-dim vector, expected {EMBED_DIM} (a different embedding space)",
                    vector.len()
                ));
            }
            Err(reason) => {
                // Only a not-yet-ready server continues the loop, so the timeout lives here
                // and names the latest rejection instead of a bare "no answer".
                if started.elapsed() >= timeout {
                    return Err(format!(
                        "did not answer a {EMBED_DIM}-dim probe within {timeout:?} (last: {reason})"
                    ));
                }
            }
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

/// Pick a free loopback port by binding port 0 and reading it back. There is a small window
/// between this bind and the child's own bind; a collision makes the child fail to bind, which
/// shows up as a readiness failure and a fallback, never as a silently wrong endpoint.
pub(crate) fn free_port() -> Result<u16, String> {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .map_err(|e| format!("could not pick a loopback port for the embedding server: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("could not read the loopback port just bound: {e}"))?
        .port();
    drop(listener);
    Ok(port)
}

/// A non-empty env value as a path, or `None` when unset/empty.
pub(crate) fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
}

/// Choose the GPU-preferred engine and the separate CPU engine, if the install shipped one.
/// The installer orders the record GPU first, but the backend name is what decides — a record
/// that lists `cpu` first must still be tried on the GPU before it falls back.
pub(crate) fn pick_engines(
    engines: &[EngineEntry],
    prefix: &Path,
) -> Result<(PathBuf, Option<PathBuf>), String> {
    let gpu = engines
        .iter()
        .find(|e| is_gpu_backend(e.backend()))
        .or_else(|| engines.first())
        .ok_or_else(|| "the local embedder record names no engine".to_string())?;
    let cpu = engines
        .iter()
        .find(|e| e.backend.eq_ignore_ascii_case("cpu"))
        .map(|e| resolve(prefix, e.path.as_str()));
    Ok((resolve(prefix, gpu.path.as_str()), cpu))
}

/// Resolve a manifest path: absolute stays absolute, relative joins the record's directory.
pub(crate) fn resolve(base: &Path, path: &str) -> PathBuf {
    let candidate = Path::new(path);
    if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        base.join(candidate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A host that answers the residency query every time (#48). The fake server is a shell
    /// script, so no driver ever lists it: without this every GPU-free test would be demoted to
    /// the CPU tier and prove something other than what it means to.
    struct Resident;
    impl DeviceQuery for Resident {
        fn holds_vram(&self, _pid: u32) -> Option<bool> {
            Some(true)
        }
    }

    /// A host that says every GPU launch actually landed on the CPU (#48).
    struct NotResident;
    impl DeviceQuery for NotResident {
        fn holds_vram(&self, _pid: u32) -> Option<bool> {
            Some(false)
        }
    }

    /// A host that cannot tell where anything is (#48): no driver, or not Linux.
    struct Unanswerable;
    impl DeviceQuery for Unanswerable {
        fn holds_vram(&self, _pid: u32) -> Option<bool> {
            None
        }
    }

    #[test]
    fn the_compute_process_listing_is_parsed_field_by_field() {
        // The listing is one pid per line, and a query asking for more columns separates them with
        // commas. A substring match would let pid 1234 answer for 123.
        assert!(pid_listed("1234\n", 1234));
        assert!(pid_listed("2478791, 969 MiB\n", 2478791));
        assert!(!pid_listed("1234\n", 123), "a prefix must not match");
        assert!(
            !pid_listed("123\n", 1234),
            "a longer wanted pid must not match"
        );
        assert!(!pid_listed("", 1), "an empty listing lists nothing");
    }

    /// #48: the tier that answered is rejected when the driver says it holds no VRAM, and the
    /// order falls through to the CPU — so the label the node records matches where the work
    /// really happened.
    #[cfg(unix)]
    #[test]
    fn a_gpu_tier_that_holds_no_vram_is_rejected_for_the_cpu() {
        let dir = unique_scratch("not-resident");
        let server = fake_server(&dir);
        let loc = ServerLocation::new(server, dir.join("unused.gguf"));
        let probe = Scripted {
            gpu: Ok(EMBED_DIM),
            cpu: Ok(EMBED_DIM),
            remote: Err("not scripted"),
        };
        let running = LocalServer::start_within_order_with(
            &loc,
            &probe,
            Duration::from_millis(300),
            &[EmbedTier::Gpu, EmbedTier::Cpu],
            &NotResident,
        )
        .unwrap_or_else(|e| panic!("the CPU tier should have won: {e}"));
        assert_eq!(running.tier(), "cpu");
        let report = running.report();
        assert!(
            report.contains("holds no VRAM"),
            "the skip must name the residency, not the probe: {report}"
        );
        assert!(report.contains("cpu: answered"), "{report}");
        running.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #48: an unanswerable host keeps the tier. A machine with no `nvidia-smi` must not lose a
    /// working GPU embedder to a check that could not run.
    #[cfg(unix)]
    #[test]
    fn an_unanswerable_host_keeps_the_gpu_tier() {
        let dir = unique_scratch("unanswerable");
        let server = fake_server(&dir);
        let loc = ServerLocation::new(server, dir.join("unused.gguf"));
        let probe = Scripted {
            gpu: Ok(EMBED_DIM),
            cpu: Err("the CPU tier must not be needed"),
            remote: Err("not scripted"),
        };
        let running = LocalServer::start_within_order_with(
            &loc,
            &probe,
            Duration::from_millis(300),
            &[EmbedTier::Gpu, EmbedTier::Cpu],
            &Unanswerable,
        )
        .unwrap_or_else(|e| panic!("the GPU tier should have been kept: {e}"));
        assert_eq!(running.tier(), "gpu");
        running.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gpu_argv_carries_the_measured_flags() {
        let args = launch_args(Path::new("/models/gte.gguf"), EmbedTier::Gpu, 9501);
        let joined = args.join(" ");
        assert!(joined.contains("--embedding"), "{joined}");
        assert!(joined.contains("--pooling last"), "{joined}");
        assert!(
            joined.contains("--override-kv qwen2.attention.causal=bool:false"),
            "{joined}"
        );
        assert!(joined.contains("--host 127.0.0.1"), "{joined}");
        assert!(joined.contains("--port 9501"), "{joined}");
        assert!(joined.contains("-ngl 99"), "{joined}");
        assert!(joined.contains("--model /models/gte.gguf"), "{joined}");
        // The server default is 32768, which OOMs the 2 GB GPU before the first token.
        assert!(joined.contains("-c 512"), "{joined}");
        // The batch budget is pinned, not left to the server's silent b = ub override (#448).
        assert!(joined.contains("-b 512"), "{joined}");
        assert!(joined.contains("-ub 512"), "{joined}");
    }

    /// The tier must stay a 1536-dim embedding space: a smaller context/batch budget may not
    /// change the width, and the launch may not fall back to a different model.
    #[test]
    fn the_tier_is_a_1536_dim_space_with_a_pinned_budget() {
        assert_eq!(EMBED_DIM, 1536, "the pinned gte-Qwen2 tier is 1536-dim");
        assert_eq!(CONTEXT_SIZE, "512");
        assert_eq!(BATCH_SIZE, "512");
        assert_eq!(UBATCH_SIZE, "512");
        let args = launch_args(Path::new("/models/gte.gguf"), EmbedTier::Gpu, 9503);
        let pos = |flag: &str| {
            args.iter()
                .position(|a| a == flag)
                .unwrap_or_else(|| panic!("missing {flag}"))
        };
        assert_eq!(args[pos("-c") + 1], CONTEXT_SIZE);
        assert_eq!(args[pos("-b") + 1], BATCH_SIZE);
        assert_eq!(args[pos("-ub") + 1], UBATCH_SIZE);
    }

    #[test]
    fn cpu_argv_keeps_every_layer_on_the_cpu() {
        let args = launch_args(Path::new("/models/gte.gguf"), EmbedTier::Cpu, 9502);
        let joined = args.join(" ");
        assert!(joined.contains("-ngl 0"), "{joined}");
        // The override is not a GPU-only detail: a CPU tier that dropped it would produce
        // vectors incomparable with the GPU and remote tiers.
        assert!(
            joined.contains("--override-kv qwen2.attention.causal=bool:false"),
            "{joined}"
        );
        assert!(joined.contains("--pooling last"), "{joined}");
        // The context/batch bound is a memory bound, not a GPU detail: the CPU arm needs it too.
        assert!(joined.contains("-c 512"), "{joined}");
        assert!(joined.contains("-b 512"), "{joined}");
        assert!(joined.contains("-ub 512"), "{joined}");
    }

    #[test]
    fn absent_install_record_is_a_named_error_not_a_guess() {
        let dir = std::env::temp_dir().join(format!("jack-227-absent-{}", std::process::id()));
        let err = ServerLocation::locate_from(&dir).unwrap_err();
        assert!(err.contains(BIN_ENV), "{err}");
        assert!(err.contains(GGUF_ENV), "{err}");
    }

    /// Write an install record under `<prefix>/etc/jack/` and return the `<prefix>/bin` exe dir.
    fn install_record(prefix: &Path, record: &str) -> PathBuf {
        let etc = prefix.join("etc").join("jack");
        std::fs::create_dir_all(&etc).unwrap();
        std::fs::write(etc.join("embed-engine.json"), record).unwrap();
        let exe_dir = prefix.join("bin");
        std::fs::create_dir_all(&exe_dir).unwrap();
        exe_dir
    }

    const RECORD: &str = r#"{"schema":1,"pin":"b11510","dim":1536,
        "model":{"path":"lib/jack/models/gte.gguf","sha256":"x","bytes":1},
        "engines":[{"backend":"vulkan","path":"lib/jack/llama/vulkan/llama-server","sha256":"a"},
                   {"backend":"cpu","path":"lib/jack/llama/cpu/llama-server","sha256":"b"}]}"#;

    #[test]
    fn record_naming_a_missing_binary_is_loud() {
        let dir = unique_scratch("missing-bin");
        // The executable directory is `<prefix>/bin`, so the record is `<prefix>/etc/jack/...`.
        let exe_dir = install_record(&dir, RECORD);
        let err = ServerLocation::locate_from(&exe_dir).unwrap_err();
        assert!(err.contains("missing"), "{err}");
        assert!(err.contains("llama-server"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn install_record_is_resolved_from_the_prefix_with_both_engines() {
        let dir = unique_scratch("record");
        let exe_dir = install_record(&dir, RECORD);
        let gpu = dir.join("lib/jack/llama/vulkan/llama-server");
        let cpu = dir.join("lib/jack/llama/cpu/llama-server");
        let gguf = dir.join("lib/jack/models/gte.gguf");
        for path in [&gpu, &cpu, &gguf] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        }
        let loc = ServerLocation::locate_from(&exe_dir).unwrap();
        assert_eq!(loc.bin, gpu, "the GPU engine is the preferred binary");
        assert_eq!(loc.cpu_bin.as_deref(), Some(cpu.as_path()));
        assert_eq!(loc.gguf, gguf);
        // The record's paths are prefix-relative — never resolved against `etc/jack/`.
        assert_eq!(loc.bin_for(EmbedTier::Gpu), gpu.as_path());
        assert_eq!(loc.bin_for(EmbedTier::Cpu), cpu.as_path());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A probe that lets the GPU tier win and returns an error for the remote — the "#475 our
    /// remote did not answer, so the local engine must" control.
    struct LocalWins;

    impl EmbedProbe for LocalWins {
        fn embedding(&self, candidate: &Candidate) -> Result<Vec<f32>, String> {
            match candidate.tier {
                EmbedTier::Gpu => Ok(vec![0.0; EMBED_DIM]),
                EmbedTier::Remote => Err("connect refused (scripted)".into()),
                other => Err(format!("{} must not be probed", other.as_str())),
            }
        }
    }

    /// #475: the configured remote is probed FIRST; when it does not answer, the installed local
    /// engine still serves the tier — the fallback is automatic, not an error.
    #[cfg(unix)]
    #[test]
    fn an_unanswered_remote_falls_back_to_the_local_tier() {
        let dir = unique_scratch("local-wins");
        let server = fake_server(&dir);
        let loc = ServerLocation::new(server, dir.join("unused.gguf"));
        let remote = Candidate::new(
            EmbedTier::Remote,
            "http://127.0.0.1:1/v1/embeddings",
            "stub-model",
        );
        let tier = start_tiered_at_with(
            Ok(loc),
            Some(remote),
            &LocalWins,
            &[EmbedTier::Gpu, EmbedTier::Cpu],
            &Resident,
        )
        .unwrap_or_else(|e| panic!("the local GPU tier should have won: {e}"));
        assert_eq!(tier.tier(), "gpu");
        assert!(tier.into_local().is_some(), "a local win owns a child");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_local_install_and_no_remote_names_every_candidate() {
        let probe = Scripted {
            gpu: Err("unused"),
            cpu: Err("unused"),
            remote: Err("unused"),
        };
        let err = start_tiered_at(
            Err("no install record at /nope".to_string()),
            None,
            &probe,
            &[EmbedTier::Gpu, EmbedTier::Cpu],
        )
        .unwrap_err();
        assert!(err.contains("gpu: no install record"), "{err}");
        assert!(err.contains("cpu: no install record"), "{err}");
        assert!(err.contains("remote: not configured"), "{err}");
    }

    /// #475: an answering remote wins without any local child, and the report says so alone — no
    /// local tier was consulted, so it must not name one.
    #[test]
    fn an_answering_remote_wins_before_either_local_tier_is_consulted() {
        let probe = Scripted {
            gpu: Err("must not be probed"),
            cpu: Err("must not be probed"),
            remote: Ok(EMBED_DIM),
        };
        let remote = Candidate::new(
            EmbedTier::Remote,
            "http://remote.invalid/v1/embeddings",
            "stub-model",
        );
        let tier = start_tiered_at(
            Err("no install record".to_string()),
            Some(remote),
            &probe,
            &[EmbedTier::Gpu, EmbedTier::Cpu],
        )
        .expect("the remote tier was scripted to answer");
        assert_eq!(tier.tier(), "remote");
        assert_eq!(tier.pid(), None, "the remote tier owns no child");
        assert!(
            tier.report().contains("remote: answered"),
            "{}",
            tier.report()
        );
        assert!(
            !tier.report().contains("gpu:") && !tier.report().contains("cpu:"),
            "a remote win consults no local tier: {}",
            tier.report()
        );
    }

    /// A probe keyed by tier, so fallback is measured without a server.
    struct Scripted {
        gpu: Result<usize, &'static str>,
        cpu: Result<usize, &'static str>,
        remote: Result<usize, &'static str>,
    }

    impl EmbedProbe for Scripted {
        fn embedding(&self, candidate: &Candidate) -> Result<Vec<f32>, String> {
            let answer = match candidate.tier {
                EmbedTier::Gpu => self.gpu,
                EmbedTier::Cpu => self.cpu,
                EmbedTier::Remote => self.remote,
            };
            answer
                .map(|dim| vec![0.0_f32; dim])
                .map_err(|e| e.to_string())
        }
    }

    #[cfg(unix)]
    #[test]
    fn gpu_failure_falls_back_to_cpu_and_reaps_the_loser() {
        let dir = unique_scratch("fallback");
        let server = fake_server(&dir);
        let loc = ServerLocation::new(server, dir.join("unused.gguf"));
        let probe = Scripted {
            gpu: Err("connect refused (scripted)"),
            cpu: Ok(EMBED_DIM),
            remote: Err("not scripted"),
        };
        let running = LocalServer::start_within_order_with(
            &loc,
            &probe,
            Duration::from_millis(300),
            &[EmbedTier::Gpu, EmbedTier::Cpu],
            &Resident,
        )
        .unwrap_or_else(|e| panic!("CPU tier should have won: {e}"));
        assert_eq!(running.tier(), "cpu");
        assert!(running.report().contains("cpu"), "{}", running.report());
        assert!(running.report().contains("gpu"), "{}", running.report());
        assert!(running.pid().is_some(), "a live child must be held");
        let status = running.stop();
        assert!(
            status.is_some(),
            "stop() must reap the child (kill + wait), got no status"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn every_tier_failing_names_both_rejections() {
        let dir = unique_scratch("both-fail");
        let server = fake_server(&dir);
        let loc = ServerLocation::new(server, dir.join("unused.gguf"));
        let probe = Scripted {
            gpu: Err("connect refused (scripted)"),
            cpu: Err("connect refused (scripted)"),
            remote: Err("not scripted"),
        };
        let err = LocalServer::start_within_order_with(
            &loc,
            &probe,
            Duration::from_millis(250),
            &[EmbedTier::Gpu, EmbedTier::Cpu],
            &Resident,
        )
        .unwrap_err();
        assert!(err.contains("gpu:"), "{err}");
        assert!(err.contains("cpu:"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #452: the embedder has ONE order — the shipped GPU → CPU fallback. The #448 "yield the
    /// card to the judge" behaviour must not reappear: the GPU tier is still tried first even
    /// when SAGE's judge is installed, because the judge is pinned to the CPU instead.
    #[cfg(unix)]
    #[test]
    fn the_embedder_still_tries_the_gpu_tier_first() {
        let dir = unique_scratch("gpu-first");
        let server = fake_server(&dir);
        let loc = ServerLocation::new(server, dir.join("unused.gguf"));

        struct GpuOrPanic;
        impl EmbedProbe for GpuOrPanic {
            fn embedding(&self, candidate: &Candidate) -> Result<Vec<f32>, String> {
                match candidate.tier {
                    EmbedTier::Gpu => Ok(vec![0.0_f32; EMBED_DIM]),
                    EmbedTier::Cpu => panic!("the CPU tier must not be tried when the GPU answers"),
                    EmbedTier::Remote => Err("unused".to_string()),
                }
            }
        }

        let running = LocalServer::start_within_order_with(
            &loc,
            &GpuOrPanic,
            Duration::from_millis(300),
            &[EmbedTier::Gpu, EmbedTier::Cpu],
            &Resident,
        )
        .unwrap_or_else(|e| panic!("the GPU tier should have won: {e}"));
        assert_eq!(running.tier(), "gpu");
        running.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A unique scratch directory for a test.
    fn unique_scratch(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("jack-227-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// An executable that stays alive but serves nothing, standing in for `llama-server`.
    ///
    /// The body is installed by a short-lived `sh` child — staging file, `chmod 0755`, `mv -f`
    /// onto `path` — not written in place. A test binary runs its tests on parallel threads, so a
    /// concurrent `fork()` can inherit a write fd for the inode at `path`; the child's `execve`
    /// of that path then fails with ETXTBSY and nothing runs. Job 121158 measured exactly that:
    /// both tiers reported `Text file busy (os error 26)`. This mirrors
    /// `crates/jack-cli/tests/common/mod.rs:36-77` (`write_executable`), which measured the same
    /// race and records why `rename` alone is not enough — the rename installs the staging inode,
    /// so a write fd held by this process poisons the exec anyway. `jack-sage` cannot import that
    /// test helper, so the shape is inlined here.
    #[cfg(unix)]
    fn fake_server(dir: &Path) -> PathBuf {
        let path = dir.join("fake-llama-server");
        let staging = path.with_extension("tmp-install");
        // Paths and body travel as positional args, never interpolated into the script.
        let status = Command::new("sh")
            .arg("-c")
            .arg("set -e; printf '%s' \"$2\" > \"$1\"; chmod 0755 \"$1\"; mv -f \"$1\" \"$3\"")
            .arg("sh")
            .arg(&staging)
            .arg("#!/bin/sh\nexec /bin/sleep 30\n")
            .arg(&path)
            .status()
            .expect("install the fake llama-server stand-in");
        assert!(status.success(), "the stand-in installer failed: {status}");
        path
    }
}
