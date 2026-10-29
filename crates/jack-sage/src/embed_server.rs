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
//! ## What this module does NOT do
//!
//! Wiring the chosen server into the live recall path is **Jack's node lifecycle** — the
//! server is spawned when Jack starts (or attaches) its SAGE node and stopped when the LAST
//! attacher leaves, because one 2 GB GPU cannot hold two servers. That call site lives in
//! `crates/jack-cli/src/sage_node.rs` (core's in-flight file for #364/#227) and is a
//! follow-up to this slice. The intended wiring is one line each way: start this engine
//! after the node is up and export [`LocalServer::url`] as `JACK_EMBED_URL`; on teardown,
//! stop it (or hand [`LocalServer::into_child`] to the existing reaper) and clear the env.
//! `semantic_degraded` then tells the truth for free: it is derived from whether that URL is
//! configured (`crate::wire`'s `HttpSageConfig::semantic_degraded`), so it is false only
//! while a real tier is serving and true when every tier failed.
//!
//! ## Tier truth, and one limitation to keep honest
//!
//! `gpu` here means the launch profile that answered the probe: `-ngl 99`. A **CPU-only**
//! build of llama.cpp ignores `-ngl` (with a warning) and still serves, so on an install that
//! ships only the CPU binary the `gpu` profile can answer *from the CPU*. The probe cannot
//! distinguish that; only the server's own report (`offloaded N/M layers to GPU` on its
//! log/`/props`) can. That confirmation is a follow-up for the install that pins the
//! Vulkan-and-CPU pair, and until it exists the tier name must not be read as a speed claim.

use crate::embed_tier::{Candidate, EmbedProbe, EmbedTier, Skipped, TierChoice, EMBED_DIM};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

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

/// Env override for the `llama-server` binary (wins over the install record).
pub const BIN_ENV: &str = "JACK_LLAMA_SERVER_BIN";

/// Env override for the pinned GGUF (wins over the install record).
pub const GGUF_ENV: &str = "JACK_EMBED_GGUF";

/// Install-written record naming the local server, relative to the executable's directory —
/// the same `<exe_dir>/../etc/jack/` layout the installer uses for the managed judge and the
/// managed embedder (#226/#272). It is the integration point with the install half (#226).
const MANIFEST_REL: &str = "../etc/jack/embed-local.json";

/// How long to wait for a tier to answer its probe before falling back. CPU model load of a
/// ~1.9 GB GGUF can take a few seconds; 120 s is generous without hanging a start forever.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(120);

/// How often to re-probe while a tier is still loading.
const POLL_INTERVAL: Duration = Duration::from_millis(200);

/// What the installer recorded about the local embedding server (#226). Relative paths are
/// resolved against the record's own directory.
#[derive(Debug, serde::Deserialize)]
struct LocalManifest {
    /// Path to the prebuilt `llama-server` binary.
    bin: String,
    /// Path to the pinned GGUF served by that binary.
    gguf: String,
}

/// Where the local embedding server and its model live, once found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerLocation {
    /// The prebuilt `llama-server` binary.
    pub bin: PathBuf,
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
            gguf: gguf.into(),
        }
    }

    /// Find the server the way a running Jack sees it: the two env overrides win; otherwise
    /// the install record under `<jack-exe>/../etc/jack/embed-local.json`.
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
        let record: LocalManifest = serde_json::from_str(&text)
            .map_err(|e| format!("parse {}: {e}", manifest.display()))?;
        let base = manifest.parent().unwrap_or(exe_dir);
        Self::new(
            resolve(base, record.bin.as_str()),
            resolve(base, record.gguf.as_str()),
        )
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
        let mut skipped: Vec<Skipped> = Vec::new();
        for tier in [EmbedTier::Gpu, EmbedTier::Cpu] {
            match try_tier(loc, tier, probe, timeout) {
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

/// Spawn one tier, wait for readiness, and reap the child if it did not come up.
fn try_tier<P: EmbedProbe>(
    loc: &ServerLocation,
    tier: EmbedTier,
    probe: &P,
    timeout: Duration,
) -> Result<(Child, Candidate, Duration), String> {
    let port = free_port()?;
    let candidate = Candidate::new(
        tier,
        format!("http://127.0.0.1:{port}/v1/embeddings"),
        EMBED_MODEL_NAME,
    );
    let mut child = spawn(loc, tier, port)?;
    match wait_ready(&mut child, &candidate, probe, timeout) {
        Ok(startup) => Ok((child, candidate, startup)),
        Err(reason) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(reason)
        }
    }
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
    ]
}

/// Spawn `llama-server` on one loopback port, with output discarded like the node child's.
fn spawn(loc: &ServerLocation, tier: EmbedTier, port: u16) -> Result<Child, String> {
    Command::new(&loc.bin)
        .args(launch_args(&loc.gguf, tier, port))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| {
            format!(
                "could not start {} ({} tier): {e}",
                loc.bin.display(),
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
fn free_port() -> Result<u16, String> {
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
fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
}

/// Resolve a manifest path: absolute stays absolute, relative joins the record's directory.
fn resolve(base: &Path, path: &str) -> PathBuf {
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
    }

    #[test]
    fn absent_install_record_is_a_named_error_not_a_guess() {
        let dir = std::env::temp_dir().join(format!("jack-227-absent-{}", std::process::id()));
        let err = ServerLocation::locate_from(&dir).unwrap_err();
        assert!(err.contains(BIN_ENV), "{err}");
        assert!(err.contains(GGUF_ENV), "{err}");
    }

    #[test]
    fn record_naming_a_missing_binary_is_loud() {
        let dir = unique_scratch("missing-bin");
        let etc = dir.join("etc").join("jack");
        std::fs::create_dir_all(&etc).unwrap();
        std::fs::write(
            etc.join("embed-local.json"),
            r#"{"bin":"llama-server","gguf":"gte.gguf"}"#,
        )
        .unwrap();
        // The executable directory is `<prefix>/bin`, so the record is `<prefix>/etc/jack/...`.
        let exe_dir = dir.join("bin");
        std::fs::create_dir_all(&exe_dir).unwrap();
        let err = ServerLocation::locate_from(&exe_dir).unwrap_err();
        assert!(err.contains("missing"), "{err}");
        assert!(err.contains("llama-server"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A probe keyed by tier, so fallback is measured without a server.
    struct Scripted {
        gpu: Result<usize, &'static str>,
        cpu: Result<usize, &'static str>,
    }

    impl EmbedProbe for Scripted {
        fn embedding(&self, candidate: &Candidate) -> Result<Vec<f32>, String> {
            let answer = match candidate.tier {
                EmbedTier::Gpu => self.gpu,
                EmbedTier::Cpu => self.cpu,
                EmbedTier::Remote => Err("not scripted"),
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
        };
        let running = LocalServer::start_within(&loc, &probe, Duration::from_millis(300))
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
        };
        let err = LocalServer::start_within(&loc, &probe, Duration::from_millis(250)).unwrap_err();
        assert!(err.contains("gpu:"), "{err}");
        assert!(err.contains("cpu:"), "{err}");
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
