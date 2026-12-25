//! GPU-first placement for every local model (#505).
//!
//! **Operator ruling (2026-11-06):** official Jack puts every local model on the GPU first — the
//! embedder when its tier is local, the reranker, and the memory judge. Only a model that does not
//! fit in a device's VRAM falls back to the CPU.
//!
//! This module is the **pure** decision: enumerate candidate devices, give each model an
//! approximate VRAM need, and place greedily, per model. It is deliberately not all-or-nothing:
//! the measured 2 GB MX130 holds the reranker (392 MiB) and the judge (942 MiB, computed from its
//! measured terms in [`judge_vram_mib`]) together, so "one model fits => everything on the GPU"
//! and "the total does not fit => everything on the CPU" are both wrong. Each model is placed on
//! its own.
//!
//! # Order: smallest need first
//!
//! Requests are placed in ascending VRAM order (reranker, judge, embedder), which is what the
//! word *greedy* means here: it maximises the number of models that fit, and it is the only order
//! under which the measured pair (reranker + judge) is placed ahead of the 1,948 MiB embedder on a
//! 2 GB card. That is a deliberate reversal of #452's "the embedder keeps the GPU even when the
//! judge is installed": #452 was a supervisor workaround for a laptop whose embedder was local and
//! whose judge was hard-pinned to the CPU. #505 is the operator ruling, and it replaces the pin
//! with this fit calculation. The #452 guarantee that matters is preserved elsewhere: the judge
//! never lands on a GPU that cannot hold it, because the fit is checked first.
//!
//! # Integrated devices are not VRAM
//!
//! `--list-devices` carries no device-type field. A Vulkan enumeration on the operator's laptop
//! prints the Intel UHD iGPU with ~8430 MiB "free" — shared system RAM — beside a discrete MX130.
//! The fit therefore treats a recognised integrated device ([`GpuDevice::is_integrated`]) as
//! ineligible: a discrete card is always preferred, an iGPU cannot satisfy the automatic fit, and
//! an iGPU-only machine falls back to the CPU. An operator's explicit GPU override still wins and
//! can place a model on the iGPU when it is the only device.
//!
//! # Unknown inventory
//!
//! If no device list can be probed, every model is [`Target::Unverified`]: no library is pinned and
//! the engine's own GPU-first autodetection applies. Treating an unprobeable device as "no GPU"
//! would silently undo GPU support on every install without a local embedding binary.
//!
//! # The reranker, when Jack owns the server
//!
//! SAGE's `internal/rerankd` launches its llama.cpp sidecar with no `-ngl`, i.e. CPU-only, and no
//! env or flag makes it offload; the only GPU path is SAGE's bring-your-own endpoint. Jack
//! therefore owns a GPU reranker when (and only when) the install record
//! (`<prefix>/etc/jack/rerank-engine.json`) names a launchable engine and GGUF. The runtime then
//! starts that server itself ([`crate::rerank_server`]) on a dynamic loopback port and points the
//! node at it. This policy places the reranker (392 MiB on the measured card) by the same fit as
//! every other model.
//!
//! The *caller* carries engine availability in [`ModelRequest::gpu_capable`]: a request built from
//! [`ModelKind::Rerank::request`] is GPU-capable, while an install with no reranker record passes
//! `gpu_capable: false` so the plan reports the CPU fallback instead of claiming a device nothing
//! can launch.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How long ONE `--list-devices` attempt may run before it is killed and treated as a failed
/// attempt (#890).
///
/// It must be a bound, not a guess at a slow host: a healthy engine answers in well under a second
/// (measured on the operator's MX130 — `cuda_v13` returns in 0 s), so anything near this window is
/// already broken. The failure it answers is a probe child stuck in uninterruptible `D` state
/// (`rpm_resume` after a resume), which never returns at all: without a deadline `probe` -> `ensure`
/// never returns and every `jack` start, `--dump-self-map` and `--invoke-tool` sits at 0% CPU
/// forever, because the wait is BELOW `START_TIMEOUT` and so nothing else ever times out.
///
/// Three attempts can be tried per binary (two CUDA variants and the bare form), so this is
/// deliberately short: the whole budget for a wedged binary stays a few seconds, not a minute.
pub const LIST_DEVICES_TIMEOUT: Duration = Duration::from_secs(3);

/// How long a killed probe child is given to exit before the caller stops waiting for it (#890).
///
/// `kill` alone is not enough on the failure this bounds: a child in uninterruptible `D` state
/// (`rpm_resume`) does not run the signal handler until its syscall returns, so waiting for it is
/// waiting for the same hang again. Measured on the build host after the deadline fired: the jack
/// process parked in `do_wait` with its one child still `DN`, indefinitely, and the probe was no
/// more bounded than before. So the reap is bounded too, and a child that outlives it is left to
/// init.
pub const DEVICE_PROBE_REAP_GRACE: Duration = Duration::from_millis(750);

/// Whether the timeout line has been logged, so a wedged engine says so once per process rather
/// than once per attempt (#890).
static LIST_DEVICES_TIMED_OUT: AtomicBool = AtomicBool::new(false);

/// Approximate resident VRAM the local embedder needs, measured on the 2 GB MX130 (#505 note: the
/// 2026-10-28 hand run fit gte-Qwen2-1.5B and its server in 1,948 MiB).
pub const EMBED_VRAM_MIB: u64 = 1948;

/// Approximate resident VRAM the reranker needs, measured on the 2 GB MX130 (#505).
pub const RERANK_VRAM_MIB: u64 = 392;

/// The GPU-resident **weights** of the derived judge (`sage-memory-judge:v17b-gpu`), measured on
/// the 2 GB MX130: llama.cpp reported `CUDA0 model buffer size = 784.52 MiB`, and the whole
/// model's `size_vram` was 987,548,875 B.
pub const JUDGE_WEIGHTS_MIB: f64 = 784.52;

/// llama.cpp's KV cache for a 4096-cell judge context, measured on the MX130:
/// `llama_kv_cache: CUDA0 KV buffer size = 48.00 MiB`.
pub const JUDGE_KV_MIB_PER_4096_CTX: f64 = 48.00;

/// The recurrent-state allocation measured beside the judge's KV cache (`19.27 MiB`, at 4096).
pub const JUDGE_RECURRENT_MIB: f64 = 19.27;

/// llama.cpp's compute buffer for the judge, measured on the MX130:
/// `sched_reserve: CUDA0 compute buffer size = 90.01 MiB`.
pub const JUDGE_COMPUTE_MIB: f64 = 90.01;

/// The judge's `num_ctx` for the VRAM fit: the Ollama runtime's **effective default**, measured at
/// **4096 cells** for a judge `/api/generate` request that carried only `num_predict`. SAGE sends
/// no `num_ctx` of its own, and SAGE's `cmd/sage-gui/local_judge.go` is **not vendored in this
/// repo**, so this is the runtime's measured effective default rather than a value read from
/// SAGE's configuration. The derived Modelfile pins the same 4096
/// ([`crate::judge_server::JUDGE_GPU_NUM_CTX`]), so the fit and the load agree.
pub const JUDGE_FIT_NUM_CTX: u32 = 4096;

/// The GPU VRAM the **derived** judge needs, as a sum of measured terms (pure):
/// weights + KV at `num_ctx` + recurrent state + compute buffer, rounded **up** to whole MiB.
///
/// At [`JUDGE_FIT_NUM_CTX`] the terms total 941.80 MiB -> **942 MiB**, which reproduces the
/// measured whole-model `size_vram` of 987,548,875 B (941.80 MiB). The KV term scales with the
/// context; the recurrent and compute allocations are the same 4096-cell measurement. An operator's
/// explicit `OLLAMA_LLM_LIBRARY` GPU override deliberately bypasses this fit ("fit not required");
/// the override's OOM risk is the operator's explicit choice.
#[must_use]
pub fn judge_vram_mib(num_ctx: u32) -> u64 {
    let kv = JUDGE_KV_MIB_PER_4096_CTX * f64::from(num_ctx.max(1)) / f64::from(JUDGE_FIT_NUM_CTX);
    (JUDGE_WEIGHTS_MIB + kv + JUDGE_RECURRENT_MIB + JUDGE_COMPUTE_MIB).ceil() as u64
}

/// `LLAMA_ARG_NGL` — llama.cpp's environment form of `-ngl` (`common/arg.cpp`). An operator sets
/// it to force the **embedder's** placement: `0` means CPU-only, a positive value means GPU.
///
/// This is the override name on purpose: it is the embedder engine's own knob, so it needs no new
/// `JACK_*` name (the self-map artifact scans those) and it cannot be mistaken for a Jack policy.
pub const LLAMA_ARG_NGL_ENV: &str = "LLAMA_ARG_NGL";

/// The Ollama runner library for CUDA devices the CUDA-13 line dropped (Maxwell, Pascal, Volta).
///
/// CUDA 13 removed compute capabilities below 7.5; the measured MX130 is 5.0, so `cuda_v13` cannot
/// serve it and `cuda_v12` is the correct bundled runner (#505 item 5).
pub const OLLAMA_GPU_LIBRARY_PRE_TURING: &str = "cuda_v12";

/// The Ollama runner library for Turing and newer CUDA devices (`compute capability >= 7.5`).
pub const OLLAMA_GPU_LIBRARY_TURING: &str = "cuda_v13";

/// One model the placement layer knows how to place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelKind {
    /// The local embedding server (`gte-Qwen2-1.5B-instruct`), when the remote tier did not win.
    Embed,
    /// SAGE's managed reranker sidecar (`bge-reranker-v2-m3`).
    Rerank,
    /// SAGE's managed memory judge (`sage-memory-judge:v17b`) under its managed Ollama.
    Judge,
}

impl ModelKind {
    /// The tier/line spelling (`embed`, `rerank`, `judge`).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Embed => "embed",
            Self::Rerank => "rerank",
            Self::Judge => "judge",
        }
    }

    /// The model name an operator would recognise, taken from the product constant that launches
    /// or labels it (never copied here).
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Embed => crate::embed_server::EMBED_MODEL_NAME,
            Self::Rerank => crate::rerank_server::MANAGED_MODEL,
            Self::Judge => crate::judge_server::JUDGE_MODEL,
        }
    }

    /// Whether the engine Jack launches for this model can run on a GPU **today**.
    ///
    /// All three are, once their engine is installed. The reranker's engine is the same prebuilt
    /// llama.cpp the installer already ships; SAGE's managed `rerankd` is CPU-only, but Jack's own
    /// server passes `-ngl` ([`crate::rerank_server`]). An install with no reranker record has no
    /// launchable engine, and its caller passes that as `gpu_capable: false` in the request rather
    /// than weakening this answer.
    #[must_use]
    pub fn gpu_capable(self) -> bool {
        match self {
            Self::Embed | Self::Rerank | Self::Judge => true,
        }
    }

    /// This model's default placement request.
    #[must_use]
    pub fn request(self) -> ModelRequest {
        ModelRequest {
            kind: self,
            vram_mib: match self {
                Self::Embed => EMBED_VRAM_MIB,
                Self::Rerank => RERANK_VRAM_MIB,
                Self::Judge => judge_vram_mib(JUDGE_FIT_NUM_CTX),
            },
            gpu_capable: self.gpu_capable(),
        }
    }
}

/// One model's placement request: what it needs and whether Jack has a launchable GPU engine for
/// it **on this install**.
///
/// A struct rather than fields on [`ModelKind`] because engine availability is a runtime input: the
/// reranker is GPU-capable in principle, but an install with no `rerank-engine.json` record has
/// nothing to launch, and its caller passes `gpu_capable: false` so the plan does not reserve VRAM
/// for a model that will not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelRequest {
    /// Which model.
    pub kind: ModelKind,
    /// Its approximate VRAM need in MiB.
    pub vram_mib: u64,
    /// Whether its engine can actually run on a GPU today.
    pub gpu_capable: bool,
}

/// The backend a probed device belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// NVIDIA CUDA.
    Cuda,
    /// Vulkan (AMD, Intel, and some NVIDIA on non-CUDA builds).
    Vulkan,
    /// Apple Metal.
    Metal,
    /// AMD ROCm.
    Rocm,
    /// A backend this module does not recognise.
    Other,
}

/// One GPU the placement may use, as the engine enumerates it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuDevice {
    /// The engine's device index (`CUDA0` -> `0`).
    pub index: u32,
    /// The name the engine prints (`NVIDIA GeForce MX130`).
    pub name: String,
    /// The backend family.
    pub backend: Backend,
    /// Total device memory in MiB, as reported.
    pub total_mib: u64,
    /// Free device memory in MiB, as reported at probe time.
    pub free_mib: u64,
    /// `compute capability` for a CUDA device, when the engine printed it.
    pub compute: Option<(u32, u32)>,
}

impl GpuDevice {
    /// Whether this device's memory is **shared system RAM**, not dedicated VRAM.
    ///
    /// `--list-devices` carries no explicit device-type field. Measured on the operator's laptop:
    /// the CUDA backend names only `CUDA0: NVIDIA GeForce MX130 (1995 MiB, 1578 MiB free)`, while
    /// the Vulkan enumeration also prints the Intel UHD iGPU with ~8430 MiB "free" — that number is
    /// shared system RAM, and counting it as VRAM made the 1,948 MiB embedder land on the iGPU
    /// (#505). The model name is the only type signal the output gives, so this is a deliberately
    /// conservative name rule: Intel UHD/HD/Iris (but not Intel Arc), AMD Radeon-APU/Vega (but not
    /// Radeon RX/Pro), and Apple's unified-memory silicon are integrated.
    #[must_use]
    pub fn is_integrated(&self) -> bool {
        let name = self.name.to_ascii_lowercase();
        let intel_igpu = name.contains("intel")
            && (name.contains("uhd") || name.contains("hd graphics") || name.contains("iris"))
            && !name.contains("arc");
        let amd_apu = name.contains("radeon")
            && (name.contains("graphics") || name.contains("vega"))
            && !name.contains("rx ")
            && !name.contains("pro ");
        let apple_unified = name.starts_with("apple m");
        intel_igpu || amd_apu || apple_unified
    }
}

/// Did the device probe actually run?
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inventory {
    /// The probe ran and printed a device list (possibly empty: a machine with no GPU).
    Probed,
    /// Nothing could be probed; the GPU surface is unknown.
    Unavailable,
}

/// Where one model is placed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// A GPU device.
    Gpu,
    /// The CPU fallback.
    Cpu,
    /// No inventory: the engine's own GPU-first autodetection decides.
    Unverified,
}

impl Target {
    /// The wire/log spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gpu => "gpu",
            Self::Cpu => "cpu",
            Self::Unverified => "auto",
        }
    }
}

/// An operator's explicit placement choice for one model. It beats the fit calculation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overrides {
    embed: Option<Target>,
    rerank: Option<Target>,
    judge: Option<Target>,
    judge_library: Option<String>,
}

impl Overrides {
    /// No overrides: the fit calculation decides everything.
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    /// Set one model's target explicitly.
    #[must_use]
    pub fn set(mut self, model: ModelKind, target: Target) -> Self {
        match model {
            ModelKind::Embed => self.embed = Some(target),
            ModelKind::Rerank => self.rerank = Some(target),
            ModelKind::Judge => self.judge = Some(target),
        }
        self
    }

    /// Set an explicit Ollama runner library for the judge. `cpu` also means the CPU target.
    #[must_use]
    pub fn set_judge_library(mut self, library: impl Into<String>) -> Self {
        let library = library.into();
        self.judge = Some(if library.eq_ignore_ascii_case("cpu") {
            Target::Cpu
        } else {
            Target::Gpu
        });
        self.judge_library = Some(library);
        self
    }

    /// Set a target only when the operator has not already chosen one for this model.
    #[must_use]
    pub fn set_if_absent(mut self, model: ModelKind, target: Target) -> Self {
        let slot = match model {
            ModelKind::Embed => &mut self.embed,
            ModelKind::Rerank => &mut self.rerank,
            ModelKind::Judge => &mut self.judge,
        };
        if slot.is_none() {
            *slot = Some(target);
        }
        self
    }

    /// The override for one model, if any.
    #[must_use]
    pub fn for_model(&self, model: ModelKind) -> Option<Target> {
        match model {
            ModelKind::Embed => self.embed,
            ModelKind::Rerank => self.rerank,
            ModelKind::Judge => self.judge,
        }
    }

    /// The operator's explicit judge runner library, if any.
    #[must_use]
    pub fn judge_library(&self) -> Option<&str> {
        self.judge_library.as_deref()
    }

    /// Read the operator's overrides from the process environment.
    ///
    /// * `OLLAMA_LLM_LIBRARY` — Ollama's own documented "bypass autodetection" knob. Its value is
    ///   passed to the managed judge verbatim, so `cpu` and any GPU runner name both work.
    /// * `LLAMA_ARG_NGL` — llama.cpp's `-ngl` env form, applied to the local embedder.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// The pure half of [`Self::from_env`], so the parsing rule is a unit test rather than an
    /// assumption about the host's environment.
    #[must_use]
    pub fn from_lookup(mut get: impl FnMut(&str) -> Option<String>) -> Self {
        let mut out = Self::default();
        if let Some(raw) = get(crate::judge_server::OLLAMA_LLM_LIBRARY_ENV) {
            let value = raw.trim();
            if !value.is_empty() {
                out = out.set_judge_library(value);
            }
        }
        if let Some(raw) = get(LLAMA_ARG_NGL_ENV) {
            if let Ok(layers) = raw.trim().parse::<i64>() {
                out.embed = Some(if layers > 0 { Target::Gpu } else { Target::Cpu });
            }
        }
        out
    }
}

/// One model's resolved placement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    /// Which model.
    pub model: ModelKind,
    /// What the policy asked for (GPU-first, or the operator's target).
    pub requested: Target,
    /// Where it actually landed.
    pub effective: Target,
    /// The device index when `effective` is [`Target::Gpu`].
    pub device: Option<u32>,
    /// The VRAM the placement accounted for, in MiB.
    pub vram_mib: u64,
    /// Why this placement won (or lost) — the requested-vs-effective story.
    pub reason: String,
}

impl Placement {
    /// One `--debug` line naming the model, device, requested vs effective target, and the reason.
    #[must_use]
    pub fn debug_line(&self) -> String {
        let device = match (self.effective, self.device) {
            (Target::Gpu, Some(index)) => format!("gpu{index}"),
            (Target::Gpu, None) => "gpu".to_string(),
            (Target::Cpu, _) => "cpu".to_string(),
            (Target::Unverified, _) => "autodetect".to_string(),
        };
        format!(
            "model {} ({}) requested={} effective={} device={} vram={}MiB — {}",
            self.model.name(),
            self.model.label(),
            self.requested.as_str(),
            self.effective.as_str(),
            device,
            self.vram_mib,
            self.reason
        )
    }
}

/// The resolved placement of a set of models, with the inventory it was computed against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    devices: Vec<GpuDevice>,
    inventory: Inventory,
    overrides: Overrides,
    placements: Vec<Placement>,
}

impl Plan {
    /// The devices the plan was computed against (empty when the probe failed).
    #[must_use]
    pub fn devices(&self) -> &[GpuDevice] {
        &self.devices
    }

    /// Whether the device probe ran.
    #[must_use]
    pub fn inventory(&self) -> &Inventory {
        &self.inventory
    }

    /// Every placement, in the order it was made.
    #[must_use]
    pub fn placements(&self) -> &[Placement] {
        &self.placements
    }

    /// One model's placement, if it was requested.
    #[must_use]
    pub fn placement(&self, model: ModelKind) -> Option<&Placement> {
        self.placements.iter().find(|p| p.model == model)
    }

    /// One model's effective target. A model the plan does not carry reads as
    /// [`Target::Unverified`], never as a CPU claim.
    #[must_use]
    pub fn target(&self, model: ModelKind) -> Target {
        self.placement(model)
            .map_or(Target::Unverified, |p| p.effective)
    }

    /// The `OLLAMA_LLM_LIBRARY` value the managed judge should be launched with, if Jack should
    /// pin one at all.
    ///
    /// * an operator's explicit library wins verbatim;
    /// * a CPU placement is Ollama's `cpu` runner;
    /// * a CUDA GPU placement is `cuda_v12` below compute capability 7.5 and `cuda_v13` above it;
    /// * a CUDA GPU whose compute capability the engine did not print yields `None` (#580): an
    ///   absent measurement is not a version risk to guess at, and the engine's autodetect is the
    ///   only thing that can name a backend outside Jack's two (the JetPack 6 `cuda_jetpack6`);
    /// * any other GPU backend (Vulkan/Metal/ROCm) yields `None`: Ollama picks its own backend,
    ///   and inventing a CUDA name there would disable the GPU;
    /// * an unverified placement yields `None`, so the engine autodetects.
    #[must_use]
    pub fn judge_library(&self) -> Option<&str> {
        if let Some(library) = self.overrides.judge_library() {
            return Some(library);
        }
        let placement = self.placement(ModelKind::Judge)?;
        match placement.effective {
            Target::Cpu => Some(crate::judge_server::OLLAMA_CPU_LIBRARY),
            Target::Gpu => {
                let device = placement
                    .device
                    .and_then(|index| self.devices.iter().find(|d| d.index == index));
                device.and_then(gpu_library_for)
            }
            Target::Unverified => None,
        }
    }

    /// The operator's engine-library override (`OLLAMA_LLM_LIBRARY`), if any. It selects the
    /// runner for EVERY engine Jack launches through Ollama's bundled runtime — the judge and,
    /// since #505, the reranker — so the reranker inherits the same "bypass autodetection" knob.
    #[must_use]
    pub fn runner_library(&self) -> Option<&str> {
        self.overrides.judge_library()
    }

    /// The CUDA runner variant the **reranker** should use, or `None` when it is not placed on a
    /// CUDA device (Vulkan/Metal keeps its record engine and an unverified/CPU plan starts no
    /// Jack-owned server at all).
    ///
    /// This is the input to [`crate::rerank_server::RerankLocation::choose_engine`]: the engine
    /// choice belongs to the runtime, which knows whether Ollama's bundled runtime is installed;
    /// this only says which variant the device needs (`cuda_v12` below compute capability 7.5,
    /// `cuda_v13` above it).
    ///
    /// # Why this still guesses where [`gpu_library_for`] no longer does (#580)
    ///
    /// The two callers are not alike. The judge is launched with exactly one runner and has no
    /// recovery: a wrong name aborts the engine and the node dies. The reranker's variant only
    /// seeds [`crate::rerank_server::RerankLocation::engine_candidates`], which is a LIST the
    /// caller walks when an engine's warm probe fails — so a wrong variant there costs a failed
    /// probe, not a dead node.
    ///
    /// That list also reads `None` as "no CUDA", which demotes the install record's CUDA prebuilt
    /// (`engine_candidates` skips it unless a variant is present). Returning `None` for an
    /// unreadable capability would therefore make the reranker give up a prebuilt that does work
    /// on such a box, which #580 did not measure. So the pre-Turing guess is kept here, and #580
    /// changes only the path it measured.
    #[must_use]
    pub fn rerank_cuda_library(&self) -> Option<&'static str> {
        let placement = self.placement(ModelKind::Rerank)?;
        if placement.effective != Target::Gpu {
            return None;
        }
        let device = placement
            .device
            .and_then(|index| self.devices.iter().find(|d| d.index == index))?;
        if device.backend != Backend::Cuda {
            return None;
        }
        let pre_turing = match device.compute {
            Some((major, minor)) => (major, minor) < (7, 5),
            None => true,
        };
        Some(if pre_turing {
            OLLAMA_GPU_LIBRARY_PRE_TURING
        } else {
            OLLAMA_GPU_LIBRARY_TURING
        })
    }

    /// One `--debug` line per placed model, naming its device and requested vs effective target.
    #[must_use]
    pub fn debug_lines(&self) -> Vec<String> {
        self.placements.iter().map(Placement::debug_line).collect()
    }
}

/// The Ollama runner library for one CUDA device, or `None` when Jack should not pin one.
///
/// `None` covers two cases that share an answer: the backend is not CUDA at all, and — since #580
/// — a CUDA device whose compute capability the engine did not print. In both, the engine's own
/// autodetect is authoritative and inventing a runner name would disable the GPU.
///
/// # Why an unreadable capability must NOT be guessed (#580)
///
/// It used to be read as a version risk and resolved to the oldest line (`cuda_v12`, which spans
/// Maxwell through Hopper). That reasoning assumed the only alternatives were Jack's two names, and
/// it is measurably wrong on a JetPack 6 fleet host AGX Orin: the box enumerates on `cuda_v12` and then
/// aborts `rc=134` on the first kernel (`the provided PTX was compiled with an unsupported
/// toolchain`), while the backend that works there is the install's own `cuda_jetpack6` — a name
/// outside Jack's vocabulary. Ollama's autodetect picks it and reports 100% GPU residency.
///
/// The capability is unreadable for a reason that is itself the signal: the `Device N: …` block
/// that carries it is printed by the backend that successfully initialised CUDA. A device with no
/// readable capability on this Orin is one where *every* backend that could be probed is either
/// unable to initialise (`cuda_v13`) or was not the one that enumerated it — including Jack's own
/// pinned `cuda_v12`. Guessing a runner name from an absent measurement is how #580 happened.
///
/// The measured capability is still honoured when it IS printed (`Device 0: … compute capability
/// 5.0` on the operator's MX130), so [`OLLAMA_GPU_LIBRARY_PRE_TURING`] still serves the pre-Turing
/// card #505 was written for.
fn gpu_library_for(device: &GpuDevice) -> Option<&'static str> {
    if device.backend != Backend::Cuda {
        return None;
    }
    match device.compute {
        Some((major, minor)) if (major, minor) < (7, 5) => Some(OLLAMA_GPU_LIBRARY_PRE_TURING),
        Some(_) => Some(OLLAMA_GPU_LIBRARY_TURING),
        // Not a version risk to be guessed at: no measurement, so no pin (#580).
        None => None,
    }
}

/// Place a set of models greedily by VRAM need, smallest first, GPU before CPU.
///
/// See the module docs for the order, the per-model decision, and the unknown-inventory rule.
#[must_use]
pub fn plan(
    requests: &[ModelRequest],
    devices: &[GpuDevice],
    inventory: Inventory,
    overrides: &Overrides,
) -> Plan {
    let mut ordered = requests.to_vec();
    ordered.sort_by_key(|request| request.vram_mib);

    let mut remaining: Vec<u64> = devices.iter().map(|d| d.free_mib).collect();
    let mut placements = Vec::with_capacity(ordered.len());
    for request in &ordered {
        let placement = place(request, devices, &remaining, &inventory, overrides);
        if placement.effective == Target::Gpu {
            if let Some(index) = placement.device {
                if let Some(slot) = devices.iter().position(|d| d.index == index) {
                    remaining[slot] = remaining[slot].saturating_sub(request.vram_mib);
                }
            }
        }
        placements.push(placement);
    }
    Plan {
        devices: devices.to_vec(),
        inventory,
        overrides: overrides.clone(),
        placements,
    }
}

/// One request's decision against the current free-VRAM view.
fn place(
    request: &ModelRequest,
    devices: &[GpuDevice],
    remaining: &[u64],
    inventory: &Inventory,
    overrides: &Overrides,
) -> Placement {
    let model = request.kind;
    let override_target = overrides.for_model(model);

    // An explicit operator choice beats the fit calculation. There is still no GPU to place on if
    // the machine has none, and a model whose engine is not launchable stays on the CPU.
    if let Some(target) = override_target {
        match target {
            Target::Cpu => {
                return Placement {
                    model,
                    requested: Target::Cpu,
                    effective: Target::Cpu,
                    device: None,
                    vram_mib: request.vram_mib,
                    reason: "operator override".to_string(),
                };
            }
            Target::Gpu => {
                if !request.gpu_capable {
                    return Placement {
                        model,
                        requested: Target::Gpu,
                        effective: Target::Cpu,
                        device: None,
                        vram_mib: request.vram_mib,
                        reason: "operator requested the GPU, but this install has no GPU-capable \
                                 engine for the model"
                            .to_string(),
                    };
                }
                // An explicit operator GPU override deliberately bypasses the fit ("fit not
                // required"): the operator asked for the GPU even when `judge_vram_mib` exceeds
                // free VRAM, and the engine reports the OOM if it does not fit.
                if let Some(slot) = best_device(devices, remaining, request.vram_mib, false) {
                    return Placement {
                        model,
                        requested: Target::Gpu,
                        effective: Target::Gpu,
                        device: Some(devices[slot].index),
                        vram_mib: request.vram_mib,
                        reason: "operator override (fit not required)".to_string(),
                    };
                }
                return Placement {
                    model,
                    requested: Target::Gpu,
                    effective: Target::Cpu,
                    device: None,
                    vram_mib: request.vram_mib,
                    reason: "operator override requested the GPU but no GPU device is present"
                        .to_string(),
                };
            }
            Target::Unverified => {
                return Placement {
                    model,
                    requested: Target::Unverified,
                    effective: Target::Unverified,
                    device: None,
                    vram_mib: request.vram_mib,
                    reason: "operator override: the engine autodetects".to_string(),
                };
            }
        }
    }

    if !request.gpu_capable {
        return Placement {
            model,
            requested: Target::Gpu,
            effective: Target::Cpu,
            device: None,
            vram_mib: request.vram_mib,
            reason: "this install has no GPU-capable engine for the model".to_string(),
        };
    }

    match inventory {
        Inventory::Unavailable => Placement {
            model,
            requested: Target::Gpu,
            effective: Target::Unverified,
            device: None,
            vram_mib: request.vram_mib,
            reason: "no device inventory: the engine's own GPU-first autodetect applies"
                .to_string(),
        },
        Inventory::Probed => match best_device(devices, remaining, request.vram_mib, true) {
            Some(slot) => Placement {
                model,
                requested: Target::Gpu,
                effective: Target::Gpu,
                device: Some(devices[slot].index),
                vram_mib: request.vram_mib,
                reason: format!(
                    "fits: {} MiB needs {} MiB, {} MiB free on gpu{}",
                    devices[slot].free_mib, request.vram_mib, remaining[slot], devices[slot].index
                ),
            },
            None if devices.is_empty() => Placement {
                model,
                requested: Target::Gpu,
                effective: Target::Cpu,
                device: None,
                vram_mib: request.vram_mib,
                reason: "no GPU device was enumerated".to_string(),
            },
            None if devices.iter().all(GpuDevice::is_integrated) => Placement {
                model,
                requested: Target::Gpu,
                effective: Target::Cpu,
                device: None,
                vram_mib: request.vram_mib,
                reason: "only integrated GPU(s) were enumerated; their memory is shared system \
                         RAM, not VRAM, and cannot satisfy the fit"
                    .to_string(),
            },
            None => Placement {
                model,
                requested: Target::Gpu,
                effective: Target::Cpu,
                device: None,
                vram_mib: request.vram_mib,
                reason: format!(
                    "does not fit: {} MiB needed, {} MiB free across the discrete GPU(s)",
                    request.vram_mib,
                    devices
                        .iter()
                        .zip(remaining)
                        .filter(|(device, _)| !device.is_integrated())
                        .map(|(_, free)| *free)
                        .sum::<u64>()
                ),
            },
        },
    }
}

/// The device slot to use. With `require_fit`, only a DISCRETE device whose remaining VRAM covers
/// the need is eligible; without it (an operator's explicit GPU override), discrete devices are
/// still preferred but an integrated one may be used when no discrete device exists.
///
/// An integrated device reports shared system RAM as "free MiB". It therefore never satisfies the
/// automatic fit — preferring it over a smaller discrete card is exactly the #505 defect where the
/// 1,948 MiB embedder landed on the Intel UHD iGPU while the 2 GB MX130 held the reranker and
/// judge. An iGPU-only machine falls back to the CPU, while an explicit operator override can
/// still place a model there (the override wins).
fn best_device(
    devices: &[GpuDevice],
    remaining: &[u64],
    need: u64,
    require_fit: bool,
) -> Option<usize> {
    let discrete: Vec<usize> = (0..devices.len())
        .filter(|&slot| !devices[slot].is_integrated())
        .collect();
    if require_fit && discrete.is_empty() {
        return None;
    }
    // Prefer discrete devices whenever any exist; fall back to the full list only for an explicit
    // override on an iGPU-only machine.
    let mut candidates = if discrete.is_empty() {
        (0..devices.len()).collect()
    } else {
        discrete
    };
    if require_fit {
        candidates.retain(|&slot| remaining[slot] >= need);
        // Best fit: the smallest sufficient device first, so a large card stays available for a
        // model that can only use it.
        candidates.sort_by_key(|&slot| (remaining[slot], devices[slot].index));
    } else {
        // No fit is possible; still place it, largest first, and let the engine report the OOM.
        candidates.sort_by_key(|&slot| std::cmp::Reverse((remaining[slot], devices[slot].index)));
    }
    candidates.first().copied()
}

/// Probe the given engine binaries (in order) and return the first **non-empty** device list.
///
/// "First non-empty", not "first that runs": an engine binary built for one backend can enumerate
/// nothing while another (the managed Ollama's `llama-server`, with its CUDA backend) sees the
/// card. Falling back on an empty list would pin the judge to the CPU on a machine that has a GPU.
/// If every probe ran and all were empty, the machine has no usable GPU ([`Inventory::Probed`]); if
/// no probe ran at all, the surface is unknown ([`Inventory::Unavailable`]).
///
/// The CUDA backend environment is part of the probe, not an optional extra: a bare
/// `--list-devices` on the operator's MX130 exits 0 with `Available devices:` and **no entry**,
/// while the same binary with `GGML_BACKEND_PATH`/`LD_LIBRARY_PATH` names the card. See
/// [`list_devices_command`]; without it this function would report a probed, GPU-less machine on
/// the exact device #505 was written for.
///
/// Jack deliberately does **not** search `PATH`: a `llama-server` there is not provably Jack's,
/// and launching it just to read a device list would break the "no second engine" contract. The
/// callers pass explicit, install-owned paths.
#[must_use]
pub fn probe(bins: &[PathBuf]) -> (Vec<GpuDevice>, Inventory) {
    probe_within(bins, LIST_DEVICES_TIMEOUT)
}

/// [`probe`] with an explicit per-attempt deadline, so the timeout arm is a unit test
/// rather than a property only a wedged real engine could exercise (#890).
#[must_use]
pub fn probe_within(bins: &[PathBuf], timeout: Duration) -> (Vec<GpuDevice>, Inventory) {
    let mut probed = false;
    for bin in bins {
        if let Some(devices) = devices_from(bin, timeout) {
            probed = true;
            if !devices.is_empty() {
                return (devices, Inventory::Probed);
            }
        }
    }
    if probed {
        (Vec::new(), Inventory::Probed)
    } else {
        (Vec::new(), Inventory::Unavailable)
    }
}

/// The `--list-devices` command for one engine, optionally with Ollama's CUDA backend environment.
///
/// Ollama launches its engine with the CUDA runner's directory on `LD_LIBRARY_PATH` and
/// `GGML_BACKEND_PATH` pointing at the backend shared object. A **bare** `--list-devices` prints an
/// EMPTY list even on a machine with a working GPU (measured on the operator's MX130: bare exits 0
/// with `Available devices:` and no entry; with the `cuda_v12` environment the same binary names the
/// card as `CUDA0 … (1995 MiB, 1578 MiB free)`). The probe must reproduce that environment, or it
/// reports a GPU-less machine and places the judge on the CPU.
///
/// `backend` is the variant DIRECTORY (`<engine dir>/cuda_v12`); the env values are derived from
/// it exactly as Ollama's launcher does. No `PATH` search is involved — the engine path is the
/// caller's install-owned one.
fn list_devices_command(bin: &Path, backend: Option<&Path>) -> Command {
    let mut command = Command::new(bin);
    command.arg("--list-devices");
    if let Some(backend) = backend {
        if let Some(base) = bin.parent() {
            let paths = [backend.to_path_buf(), base.to_path_buf()];
            if let Ok(joined) = std::env::join_paths(paths) {
                command.env("LD_LIBRARY_PATH", joined);
            }
        }
        command.env("GGML_BACKEND_PATH", backend.join("libggml-cuda.so"));
    }
    command
}

/// Run one binary's `--list-devices` and parse its output. `None` means the probe did not produce a
/// usable device list (missing binary, non-zero exit, or no `Available devices:` block).
///
/// Ollama's bundled engine needs the backend environment (see [`list_devices_command`]); a prebuilt
/// Vulkan/CPU engine enumerates bare. So the attempts are: the CUDA variants newest-first
/// (`cuda_v13`, then `cuda_v12` — a compute-5.0 card cannot load v13, and its failed load prints
/// backend errors but leaves the `Available devices:` header intact), then the bare command. The
/// first NON-EMPTY list wins; if every attempt ran and all were empty, the machine has no usable
/// GPU.
fn devices_from(bin: &Path, timeout: Duration) -> Option<Vec<GpuDevice>> {
    let mut attempts: Vec<Option<PathBuf>> = Vec::new();
    if let Some(dir) = bin.parent() {
        for variant in ["cuda_v13", "cuda_v12"] {
            let candidate = dir.join(variant);
            if candidate.join("libggml-cuda.so").is_file() {
                attempts.push(Some(candidate));
            }
        }
    }
    attempts.push(None);

    let mut ran = false;
    for backend in attempts {
        let command = list_devices_command(bin, backend.as_deref());
        // #890: BOUNDED. A wedged engine is a failed attempt, not a hung caller.
        let Some((status, stdout)) = run_bounded(command, timeout) else {
            continue;
        };
        if !status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&stdout);
        if !text.contains("Available devices:") {
            continue;
        }
        ran = true;
        let devices = parse_list_devices(&text);
        if !devices.is_empty() {
            return Some(devices);
        }
    }
    if ran {
        Some(Vec::new())
    } else {
        None
    }
}

/// #914: owns a probe child's process group for the life of one [`run_bounded`] call.
///
/// Every exit from the probe — a status, a deadline, or a `try_wait` error — drops this, and its
/// [`Drop`] SIGKILLs the group. That is the point: a probe the caller has stopped waiting on must
/// not leave a process behind, and the previous shape killed only on the deadline path and only the
/// shell, so an ordinary successful attempt that had forked (a `#!/bin/sh` stand-in's `sleep`) was
/// left reparented to init. On the build host one such `sleep` outlived its run by hours and held a
/// shared `flock` on the build lock with it.
///
/// SIGKILL rather than SIGTERM: the child is a device enumerator that has already printed what it
/// came to print, and a wedged one in `D` state ignores a catchable signal until the kernel syscall
/// returns. The group id IS the pid because the spawn above sets `process_group(0)`.
#[cfg(target_os = "linux")]
struct ProbeGroup(u32);

#[cfg(target_os = "linux")]
impl ProbeGroup {
    /// Take the group down now: `kill(-pid)` addresses the group, and an already-reaped group is
    /// ESRCH — expected, not an error.
    fn kill_now(&self) {
        // SAFETY: `kill` takes plain integers; the negative pid addresses the group.
        unsafe {
            libc::kill(-(self.0 as libc::pid_t), libc::SIGKILL);
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for ProbeGroup {
    fn drop(&mut self) {
        self.kill_now();
    }
}

/// Run `command`, and give up on it after `timeout` (#890).
///
/// `None` means the child never produced a finished status — a spawn failure or a deadline. On the
/// deadline the child is `kill`ed and `wait`ed so it cannot outlive the probe (and, unlike a `D`
/// state, a killed child is reaped here rather than by init). On EVERY exit the child's process
/// group is killed too (#914 — see [`ProbeGroup`]), so a script that forked a grandchild cannot
/// leave it behind on the success path either.
///
/// Both streams are piped: `--list-devices` writes its list to stdout and its backend errors to
/// stderr, and a pipe nobody drains fills at 64 KiB and blocks the child. stdout is therefore read
/// on this thread while the child runs (with the deadline polled in the same loop) and stderr is
/// drained on a short-lived thread whose handle is joined at the end.
///
/// A `D`-state child ignores SIGTERM but honours nothing short of the I/O returning; `kill` is
/// still the right call — it takes effect when the syscall finally resumes, and the `wait` below is
/// itself bounded so a wedged reaper cannot re-hang the caller.
fn run_bounded(mut command: Command, timeout: Duration) -> Option<(ExitStatus, Vec<u8>)> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // #914: the probe's OWN process group, so the kill below reaches a grandchild too. The stand-in
    // engine is a `#!/bin/sh` script whose `sleep 600` is a child of the shell: killing the shell
    // alone left that `sleep` reparented to init, and on the build host it kept the shared build
    // lock. `process_group(0)` makes the child its own group leader, so `kill(-pid)` takes the whole
    // tree. Set BEFORE the spawn — it is a `pre_exec`-shaped attribute, not a post-hoc fix-up.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn().ok()?;
    // Armed here, not at the spawn site: every return below is an exit from this function, and the
    // guard is what makes each one of them take the group down.
    #[cfg(target_os = "linux")]
    let owner = ProbeGroup(child.id());

    // Both pipes are drained on their own threads. Reading them inline would be simpler but wrong:
    // `read` on a pipe BLOCKS until the child writes, so a silent wedged engine would park the poll
    // loop and the deadline would never be looked at. Draining also keeps a full 64 KiB pipe from
    // blocking the child.
    let (sink, output) = mpsc::channel();
    let _stdout = drain_pipe_to(child.stdout.take(), sink);
    let _stderr = drain_pipe_to(child.stderr.take(), mpsc::channel().0);

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(_) => break None,
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            // #914: the whole GROUP, not just the shell — `child.kill()` alone leaves the script's
            // own `sleep` running and reparented to init.
            #[cfg(target_os = "linux")]
            owner.kill_now();
            // NOT `child.wait()`: see DEVICE_PROBE_REAP_GRACE — a D-state child ignores the kill,
            // and an unbounded wait here re-hangs the caller for the child's whole lifetime.
            let grace = Instant::now() + DEVICE_PROBE_REAP_GRACE;
            while Instant::now() < grace {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            say_list_devices_timed_out(timeout);
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    // #914: a child that has ALREADY exited still leaves its own children holding the stdout pipe
    // (the `#!/bin/sh` stand-in's `sleep 600`), so EOF does not arrive merely because the shell is
    // gone. Take the group down on this path too — it is the only thing that makes the drain thread
    // reach EOF, and without it a SUCCESSFUL probe's device list is read before it has been written
    // and is then discarded. Idempotent: the deadline arm above and `Drop` both call it again.
    #[cfg(target_os = "linux")]
    owner.kill_now();
    // BOUNDED, never `join`: killing the child does not close the pipe when the child left a
    // grandchild holding it (a `#!/bin/sh` stand-in leaves its `sleep`, so EOF never comes). A
    // missed EOF costs the output, which on the deadline arm is already unused.
    //
    // The buffer is also still EMPTY for a moment after the group kill, because the drain thread
    // has not been scheduled yet — so an empty buffer is retried rather than taken as final, and
    // the retry is bounded by the same deadline the child itself was given.
    let mut stdout = Vec::new();
    loop {
        match output.recv_timeout(Duration::from_millis(250)) {
            // #874: chunks arrive as they are read, so KEEP them. An EMPTY chunk is the reader's EOF
            // marker; the reader used to send once, at EOF, so everything it held was dropped whenever
            // EOF failed to arrive (a grandchild holding the pipe) - on a child that had exited 0 with
            // its list already written.
            Ok(chunk) => {
                if chunk.is_empty() {
                    break;
                }
                stdout.extend_from_slice(&chunk);
            }
            // the drain thread is gone: whatever it had is already in `stdout`
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if Instant::now() >= deadline {
                    break;
                }
            }
        }
    }
    status.map(|status| (status, stdout))
}

/// Drain one child pipe on its own thread, sending each chunk as it is read (#874).
///
/// Chunked rather than one `read_to_end`, because a pipe can outlive the child that wrote to it: a
/// grandchild keeps the write end open, EOF never comes, and a reader that only sends at EOF hands
/// back nothing at all - the probe's already-printed device list included. An EMPTY chunk marks EOF.
fn drain_pipe_to(
    pipe: Option<impl Read + Send + 'static>,
    sink: mpsc::Sender<Vec<u8>>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        if let Some(mut pipe) = pipe {
            let mut buf = [0u8; 8192];
            loop {
                match pipe.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        // A dropped receiver (the stderr sink nobody reads) must NOT end the drain:
                        // the pipe has to stay open for the child's lifetime, or its own writes
                        // start failing with EPIPE.
                        let _ = sink.send(buf[..n].to_vec());
                    }
                    Err(ref error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
        }
        let _ = sink.send(Vec::new());
    })
}

/// Say once per process that a device probe hit the deadline (#890), so a still-wedged engine is
/// visible in the debug log instead of only showing up as a silently CPU-placed judge.
fn say_list_devices_timed_out(timeout: Duration) {
    if LIST_DEVICES_TIMED_OUT.swap(true, Ordering::Relaxed) {
        return;
    }
    jack_provider::debug::log(&format!(
        "jack-placement: a `--list-devices` probe did not answer within {timeout:?} and was \
         killed; that backend is skipped. A probe stuck in uninterruptible sleep (D state) can \
         otherwise hang the whole node attach (#890)."
    ));
}

/// Parse llama.cpp's `--list-devices` text.
///
/// Two shapes are read:
///
/// ```text
/// ggml_cuda_init: found 1 CUDA devices:
///   Device 0: NVIDIA GeForce MX130, compute capability 5.0, VMM: yes
/// Available devices:
///   CUDA0: NVIDIA GeForce MX130 (2048 MiB, 1877 MiB free)
/// ```
///
/// The `Device N:` block supplies CUDA compute capabilities; the `Available devices:` block
/// supplies the device names and memory. A device line without the `(N MiB, M MiB free)` suffix
/// (some Vulkan builds) is skipped rather than guessed. `CPU` entries are never GPU candidates.
#[must_use]
pub fn parse_list_devices(text: &str) -> Vec<GpuDevice> {
    let mut compute: Vec<Option<(u32, u32)>> = Vec::new();
    let mut devices: Vec<GpuDevice> = Vec::new();
    let mut in_available = false;

    for raw in text.lines() {
        let line = raw.trim();
        if line == "Available devices:" {
            in_available = true;
            continue;
        }
        // `Device 0: NVIDIA ..., compute capability 5.0, ...` — the capability block.
        if let Some(rest) = line.strip_prefix("Device ") {
            if let Some((index, tail)) = rest.split_once(':') {
                if let Ok(index) = index.trim().parse::<usize>() {
                    let capability = tail
                        .split("compute capability ")
                        .nth(1)
                        .and_then(parse_capability);
                    if compute.len() <= index {
                        compute.resize(index + 1, None);
                    }
                    compute[index] = capability;
                }
            }
            continue;
        }
        if !in_available {
            continue;
        }
        let Some(device) = parse_device_line(line) else {
            continue;
        };
        devices.push(device);
    }

    // Attach CUDA capabilities by device index. Non-CUDA backends enumerate in their own order, so
    // a capability from the CUDA block is never borrowed for them.
    for device in &mut devices {
        if device.backend == Backend::Cuda {
            if let Some(capability) = compute.get(device.index as usize).copied().flatten() {
                device.compute = Some(capability);
            }
        }
    }
    devices
}

/// One `PREFIX: NAME (TOTAL MiB, FREE MiB free)` line, or `None` when the shape does not match.
fn parse_device_line(line: &str) -> Option<GpuDevice> {
    let open = line.rfind('(')?;
    let inside = line[open + 1..].strip_suffix(')')?;
    let (total, free) = inside.split_once(',')?;
    let total_mib = parse_mib(total)?;
    let free_mib = parse_mib(free)?;
    let head = line[..open].trim();
    let (prefix, name) = head.split_once(':')?;
    let prefix = prefix.trim();
    let name = name.trim();
    if name.is_empty() || prefix.eq_ignore_ascii_case("CPU") {
        return None;
    }
    let backend = if prefix.starts_with("CUDA") {
        Backend::Cuda
    } else if prefix.starts_with("Vulkan") {
        Backend::Vulkan
    } else if prefix.starts_with("Metal") {
        Backend::Metal
    } else if prefix.starts_with("ROCm") || prefix.starts_with("HIP") {
        Backend::Rocm
    } else {
        Backend::Other
    };
    let index = prefix
        .rsplit(|c: char| !c.is_ascii_digit())
        .next()?
        .parse::<u32>()
        .ok()?;
    Some(GpuDevice {
        index,
        name: name.to_string(),
        backend,
        total_mib,
        free_mib,
        compute: None,
    })
}

/// `"2048 MiB"` / `" 1877 MiB free"` -> the integer.
fn parse_mib(text: &str) -> Option<u64> {
    text.split_whitespace().next()?.parse().ok()
}

/// `"5.0, VMM: yes"` -> `(5, 0)`.
fn parse_capability(text: &str) -> Option<(u32, u32)> {
    let token = text.split(|c: char| c == ',' || c.is_whitespace()).next()?;
    let (major, minor) = token.split_once('.')?;
    Some((major.parse().ok()?, minor.parse().ok()?))
}

// ---------------------------------------------------------------------------
// Load verification (#581)
// ---------------------------------------------------------------------------

/// Where a model actually ran, as the engine's own load report states it.
///
/// This is the answer to the one question a placement cannot answer by arithmetic or device
/// enumeration: **is the model's work reaching the GPU?** #581 measured the gap on a JetPack 6
/// Orin, where the fit reported `effective=gpu` while every local model aborted at startup.
///
/// The distinction this type exists to preserve is that a *successful* load is not evidence of GPU
/// residence. Also measured on that box: `cuda_v13` loads and serves without error while running
/// entirely on the CPU, so a check that only asks "did the load succeed" returns a false positive
/// on exactly the backend the defect was found against. [`Residency`] is read from the engine's
/// report, never inferred from an exit status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Residency {
    /// Every layer was offloaded: the model's work is reaching the device.
    Gpu {
        /// Layers the engine placed on the device.
        offloaded: u32,
        /// Layers the model has in total.
        layers: u32,
    },
    /// The model loaded but at least one layer stayed on the host, so it is not GPU-resident.
    Cpu {
        /// Layers the engine placed on the device.
        offloaded: u32,
        /// Layers the model has in total.
        layers: u32,
    },
    /// The report carried no offload line, so it proves nothing either way.
    ///
    /// This is deliberately not a synonym for [`Residency::Cpu`]: a silent report is an *absence of
    /// evidence*, and treating it as a CPU verdict would let a parser quirk demote a healthy GPU
    /// placement. A caller that needs certainty must treat it as unverified, not as a failure.
    Unknown,
}

impl Residency {
    /// Whether every layer reached the device.
    #[must_use]
    pub fn is_gpu(self) -> bool {
        matches!(self, Self::Gpu { .. })
    }

    /// The `--debug`/gate spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gpu { .. } => "gpu-resident",
            Self::Cpu { .. } => "cpu-resident",
            Self::Unknown => "residency-unknown",
        }
    }
}

/// The outcome of checking one planned placement against a real load.
///
/// # Why the mismatch arm is separate from the failure arm
///
/// A [`LoadCheck::Failed`] is the engine refusing to start: the backend is wrong or broken, and the
/// model never ran. A [`LoadCheck::ResidencyMismatch`] is worse in a specific way — the engine
/// started, served, and reported success, while placing the work somewhere the plan did not
/// intend. Collapsing the two would lose the distinction #581 was filed to record: the second kind
/// is invisible to every check that only watches for errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadCheck {
    /// The engine loaded and its report agrees with the plan.
    Verified(Residency),
    /// The engine loaded, but not where the plan said it would.
    ResidencyMismatch {
        /// What the plan claimed.
        planned: Target,
        /// What the engine reported.
        observed: Residency,
    },
    /// The engine did not load. The detail names why, as the engine or runner reported it.
    Failed {
        /// A short, operator-facing reason.
        detail: String,
    },
    /// No load was attempted, so no claim is made either way.
    NotRun,
}

impl LoadCheck {
    /// Whether the plan's claim survived a real load.
    #[must_use]
    pub fn is_verified(&self) -> bool {
        matches!(self, Self::Verified(_))
    }

    /// Whether a [`Target::Gpu`](Target::Gpu) plan was observed running on the host.
    ///
    /// This is the **action** predicate, and it is deliberately not the negation of
    /// [`Self::is_verified`]. A [`Self::ResidencyMismatch`] covers two very different situations:
    ///
    /// * the engine said it is on the CPU — measured, actionable, and the #581 defect;
    /// * the engine said nothing readable ([`Residency::Unknown`]) — a truncated log, a rotated
    ///   file, a non-2xx `/api/ps`, a build that logs neither line. That is an absence of evidence,
    ///   and treating it as proof of a demotion would fail a healthy GPU engine in the opposite
    ///   direction from the bug this issue filed.
    ///
    /// So a caller that reshapes its behaviour on this check — killing a candidate engine, walking
    /// to the next backend, refusing a claim — asks THIS. A caller that only reports asks
    /// [`Self::summary`], which spells `Unknown` as a mismatch so an unproven placement is never
    /// printed as a pass.
    #[must_use]
    pub fn is_demoted_to_cpu(&self) -> bool {
        matches!(
            self,
            Self::ResidencyMismatch {
                planned: Target::Gpu,
                observed: Residency::Cpu { .. }
            }
        )
    }

    /// Whether a real load MEASURED the model running on the host, whatever the plan said (#603).
    ///
    /// [`Self::is_demoted_to_cpu`] answers a narrower question — "did a GPU claim turn out false" —
    /// so it stays silent when the plan never claimed the GPU. That is exactly the #603 hole: the
    /// judge falls back to SAGE's stock tag, the stock tag autodetects, and the engine settles on
    /// the CPU while `planned` is `Cpu`/`Unverified`. `classify_residency` calls that
    /// `Verified`, so nothing is printed and the operator is told the judge is healthy.
    ///
    /// This is the **report** predicate for a caller that must not let that pass quietly. Like
    /// [`Self::is_demoted_to_cpu`] it requires a MEASURED observation: [`Residency::Unknown`] is an
    /// absence of evidence, not proof of CPU residence, and must not be reported as one.
    #[must_use]
    pub fn observed_cpu(&self) -> bool {
        let observed = match self {
            Self::Verified(residency) => residency,
            Self::ResidencyMismatch { observed, .. } => observed,
            Self::Failed { .. } | Self::NotRun => return false,
        };
        matches!(observed, Residency::Cpu { .. })
    }

    /// One `--debug` line. `NotRun` says so plainly rather than reading as a pass.
    #[must_use]
    pub fn summary(&self) -> String {
        match self {
            Self::Verified(residency) => {
                format!("load check: verified ({})", residency.as_str())
            }
            Self::ResidencyMismatch { planned, observed } => format!(
                "load check: MISMATCH — planned {} but the engine reports {}",
                planned.as_str(),
                observed.as_str()
            ),
            Self::Failed { detail } => format!("load check: FAILED — {detail}"),
            Self::NotRun => "load check: not run (nothing is claimed)".to_string(),
        }
    }
}

/// Read the engine's load report and say where the model actually ran.
///
/// Two llama.cpp shapes are read, and they say different things:
///
/// ```text
/// load_tensors: offloaded 25/25 layers to GPU
/// llm_load_tensors:      CUDA0 model buffer size =   308.30 MiB
/// llm_load_tensors:  CPU_Mapped model buffer size =  1234.00 MiB
/// ```
///
/// The `offloaded N/M` line is authoritative on *how many* layers moved. A buffer-size line alone
/// is only corroboration: `CUDA0 model buffer size` proves some device memory was allocated, which
/// a **partially** offloaded model also does. So a model with `CUDA0` buffers but `offloaded 13/25`
/// is [`Residency::Cpu`] here — it has layers on the host and its work is not fully on the device,
/// which is the state #581 exists to make visible.
///
/// Anything else — a report truncated before the offload line, a CPU-only build that logs neither,
/// an empty string — is [`Residency::Unknown`].
#[must_use]
pub fn parse_load_residency(report: &str) -> Residency {
    let mut offloaded: Option<(u32, u32)> = None;
    let mut gpu_buffer = false;
    let mut cpu_buffer = false;
    for line in report.lines() {
        let line = line.trim();
        if let Some(rest) = line.split("offloaded ").nth(1) {
            // `25/25 layers to GPU` — the pair is what matters, the trailing words are not.
            if let Some((have, want)) = rest.split_whitespace().next().and_then(|pair| {
                let (left, right) = pair.split_once('/')?;
                Some((left.parse::<u32>().ok()?, right.parse::<u32>().ok()?))
            }) {
                offloaded = Some((have, want));
                continue;
            }
        }
        if line.contains("model buffer size") {
            if line.to_ascii_uppercase().contains("CUDA") {
                gpu_buffer = true;
            } else if line.to_ascii_uppercase().contains("CPU") {
                cpu_buffer = true;
            }
        }
    }
    match offloaded {
        // A total of zero is not a model, so do not read it as a GPU verdict.
        Some((have, want)) if want > 0 && have >= want => Residency::Gpu {
            offloaded: have,
            layers: want,
        },
        Some((have, want)) if want > 0 => Residency::Cpu {
            offloaded: have,
            layers: want,
        },
        Some(_) => Residency::Unknown,
        // No offload line: fall back to the weaker buffer evidence, and only when it is
        // unambiguous. Both buffers present is a partially offloaded model, which is `Cpu`.
        None if gpu_buffer && !cpu_buffer => Residency::Unknown,
        None if cpu_buffer && !gpu_buffer => Residency::Cpu {
            offloaded: 0,
            layers: 0,
        },
        None => Residency::Unknown,
    }
}

/// Decide a planned placement against what a real load reported.
///
/// `exit_ok` is the runner's verdict that the engine reached its ready state rather than aborting.
/// An abort is [`LoadCheck::Failed`] whatever the report text contains, because a report written
/// before the crash cannot describe where the model ran.
///
/// The rule the caller should act on: a plan that claimed [`Target::Gpu`] is only
/// [`LoadCheck::Verified`] when the engine's report says every layer reached the device. A CPU
/// observation against a GPU plan is a [`LoadCheck::ResidencyMismatch`], never a pass — that is the
/// #581 false positive, and catching it is the whole point of this function.
#[must_use]
pub fn classify_load(planned: Target, report: &str, exit_ok: bool) -> LoadCheck {
    if !exit_ok {
        return LoadCheck::Failed {
            detail: "the engine exited before reporting a loaded model".to_string(),
        };
    }
    classify_residency(planned, parse_load_residency(report))
}

/// Decide a planned placement against an observed [`Residency`] — the rule itself, without the
/// report text that happened to produce it.
///
/// [`classify_load`] is this function plus a parser, and every engine-specific reader (llama.cpp's
/// stderr for the reranker, Ollama's `/api/ps` for the judge) routes through here so the two
/// engines cannot disagree about what a mismatch is. Splitting it out is what lets a caller that
/// reads JSON use the same rule without inventing a fake llama.cpp report string to pass to
/// [`classify_load`].
///
/// The arms are the same five [`classify_load`] documents:
///
/// * a GPU plan is verified only by a GPU observation;
/// * a GPU plan observed on the host is a [`LoadCheck::ResidencyMismatch`] — the #581 false
///   positive, reported even though the load "succeeded";
/// * a GPU plan with no evidence is ALSO a mismatch at this layer, because a `--debug`/sentinel
///   line must never spell "unknown" as a pass. A caller that must decide whether to *act* — kill
///   a candidate engine, refuse a claim — should read the `observed` field and treat
///   [`Residency::Unknown`] as unverified rather than as proof of a demotion; see
///   [`LoadCheck::is_demoted_to_cpu`]. Absence of evidence is not evidence of CPU residence.
/// * `Unverified` is the deliberate "let the engine autodetect" target (#580), so whatever it
///   chose is consistent with the plan;
/// * a CPU plan is verified by anything but a GPU observation.
#[must_use]
pub fn classify_residency(planned: Target, observed: Residency) -> LoadCheck {
    match (planned, observed) {
        (Target::Gpu, Residency::Gpu { .. }) => LoadCheck::Verified(observed),
        (Target::Gpu, Residency::Cpu { .. }) => LoadCheck::ResidencyMismatch { planned, observed },
        (Target::Unverified, observed) => LoadCheck::Verified(observed),
        (Target::Cpu, Residency::Gpu { .. }) => LoadCheck::ResidencyMismatch { planned, observed },
        (Target::Cpu, _) => LoadCheck::Verified(observed),
        // The plan claimed the GPU and the report proves nothing either way.
        (Target::Gpu, Residency::Unknown) => LoadCheck::ResidencyMismatch { planned, observed },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(index: u32, total: u64, free: u64, compute: Option<(u32, u32)>) -> GpuDevice {
        GpuDevice {
            index,
            name: format!("test-gpu-{index}"),
            backend: Backend::Cuda,
            total_mib: total,
            free_mib: free,
            compute,
        }
    }

    /// A unique scratch directory for a process-facing test.
    fn unique_scratch(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("jack-505-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The operator's laptop shape: an Intel UHD iGPU (shared memory, reported as 8430 MiB free)
    /// at index 0 and the discrete MX130 at index 1.
    fn intel_igpu(index: u32, total: u64, free: u64) -> GpuDevice {
        GpuDevice {
            index,
            name: "Intel(R) UHD Graphics".to_string(),
            backend: Backend::Vulkan,
            total_mib: total,
            free_mib: free,
            compute: None,
        }
    }

    fn requests() -> Vec<ModelRequest> {
        vec![
            ModelKind::Embed.request(),
            ModelKind::Rerank.request(),
            ModelKind::Judge.request(),
        ]
    }

    /// #505 review fix 1: the judge's need is a sum of MEASURED terms, not a fixed number, and the
    /// KV term scales with the context. At the measured default (4096 cells) the sum reproduces
    /// the measured whole-model `size_vram` of 987,548,875 B (941.80 MiB).
    #[test]
    fn the_judge_need_is_the_measured_buffers_summed() {
        let all_terms =
            JUDGE_WEIGHTS_MIB + JUDGE_KV_MIB_PER_4096_CTX + JUDGE_RECURRENT_MIB + JUDGE_COMPUTE_MIB;
        assert!(
            (all_terms - 941.80).abs() < 0.01,
            "the 4096-cell terms must reproduce size_vram 987,548,875 B = 941.80 MiB; got {all_terms}"
        );
        assert_eq!(judge_vram_mib(JUDGE_FIT_NUM_CTX), 942);
        // Doubling the context adds exactly one more KV allocation; nothing else moves.
        assert_eq!(judge_vram_mib(8192) - judge_vram_mib(4096), 48);
        // A zero context is clamped to one cell, never under-counted to the weights alone.
        assert_eq!(judge_vram_mib(0), 894);
        // The DEFAULT request uses the computed value, not a copied constant.
        assert_eq!(
            ModelKind::Judge.request().vram_mib,
            judge_vram_mib(JUDGE_FIT_NUM_CTX)
        );
    }

    /// Deliverable #3, arm 1: everything fits -> every GPU-capable model lands on the GPU.
    #[test]
    fn everything_fits_places_every_gpu_capable_model_on_the_gpu() {
        let devices = [device(0, 8192, 8192, Some((8, 9)))];
        let requests = requests();
        let plan = plan(&requests, &devices, Inventory::Probed, &Overrides::none());
        for model in [ModelKind::Embed, ModelKind::Rerank, ModelKind::Judge] {
            let placement = plan.placement(model).expect("every request is placed");
            assert_eq!(
                placement.effective,
                Target::Gpu,
                "{} must fit 8192 MiB: {placement:?}",
                model.name()
            );
            assert_eq!(placement.device, Some(0));
        }
        assert_eq!(plan.judge_library(), Some(OLLAMA_GPU_LIBRARY_TURING));
    }

    /// Deliverable #3, arm 2: partial fit — the 2 GB MX130 takes the reranker and the judge, and
    /// the 1,948 MiB embedder falls back to the CPU. This is the measured laptop shape.
    #[test]
    fn a_partial_fit_puts_the_small_models_on_the_gpu_and_the_embedder_on_the_cpu() {
        let devices = [device(0, 2048, 2048, Some((5, 0)))];
        let requests = requests();
        let plan = plan(&requests, &devices, Inventory::Probed, &Overrides::none());

        assert_eq!(plan.target(ModelKind::Rerank), Target::Gpu);
        assert_eq!(plan.target(ModelKind::Judge), Target::Gpu);
        assert_eq!(
            plan.target(ModelKind::Embed),
            Target::Cpu,
            "1948 MiB does not fit beside 392 + 942"
        );
        // The measured card is compute 5.0: CUDA 13 dropped it, so the judge must use cuda_v12.
        assert_eq!(plan.judge_library(), Some(OLLAMA_GPU_LIBRARY_PRE_TURING));
    }

    /// Deliverable #3, arm 3: nothing fits -> every model falls back to the CPU.
    #[test]
    fn nothing_fitting_puts_every_model_on_the_cpu() {
        let devices = [device(0, 128, 128, Some((5, 0)))];
        let requests = vec![
            ModelKind::Embed.request(),
            ModelKind::Judge.request(),
            ModelKind::Rerank.request(),
        ];
        let plan = plan(&requests, &devices, Inventory::Probed, &Overrides::none());
        for placement in plan.placements() {
            assert_eq!(
                placement.effective,
                Target::Cpu,
                "{} must not fit 128 MiB: {placement:?}",
                placement.model.name()
            );
        }
        assert_eq!(plan.judge_library(), Some("cpu"));
    }

    /// Deliverable #3, arm 4: an explicit operator choice beats the fit calculation — both ways.
    #[test]
    fn an_operator_override_beats_the_fit_calculation() {
        let devices = [device(0, 8192, 8192, Some((8, 9)))];
        let requests = vec![ModelKind::Embed.request(), ModelKind::Judge.request()];

        // Fit says GPU; the operator says CPU.
        let overrides = Overrides::none().set(ModelKind::Judge, Target::Cpu);
        let plan = plan(&requests, &devices, Inventory::Probed, &overrides);
        assert_eq!(plan.target(ModelKind::Judge), Target::Cpu);
        assert_eq!(plan.judge_library(), Some("cpu"));

        // Fit says CPU (64 MiB); the operator says GPU, and the override wins even though it does
        // not fit.
        let tiny = [device(0, 64, 64, Some((5, 0)))];
        let overrides = Overrides::none().set(ModelKind::Judge, Target::Gpu);
        let plan = super::plan(&requests, &tiny, Inventory::Probed, &overrides);
        assert_eq!(
            plan.target(ModelKind::Judge),
            Target::Gpu,
            "an explicit GPU request is honoured regardless of the fit"
        );
        assert!(plan
            .placement(ModelKind::Judge)
            .expect("judge")
            .reason
            .contains("operator override"));
    }

    /// An explicit `OLLAMA_LLM_LIBRARY` is passed to the judge verbatim (it is Ollama's own
    /// bypass-autodetection knob), and `LLAMA_ARG_NGL` forces the embedder's side.
    #[test]
    fn the_operator_environment_overrides_are_read_without_new_jack_names() {
        let overrides = Overrides::from_lookup(|key| match key {
            "OLLAMA_LLM_LIBRARY" => Some("vulkan".to_string()),
            "LLAMA_ARG_NGL" => Some("0".to_string()),
            _ => None,
        });
        assert_eq!(overrides.for_model(ModelKind::Judge), Some(Target::Gpu));
        assert_eq!(overrides.judge_library(), Some("vulkan"));
        assert_eq!(overrides.for_model(ModelKind::Embed), Some(Target::Cpu));

        let cpu = Overrides::from_lookup(|key| match key {
            "OLLAMA_LLM_LIBRARY" => Some("cpu".to_string()),
            _ => None,
        });
        assert_eq!(cpu.for_model(ModelKind::Judge), Some(Target::Cpu));

        // Whitespace and an unparsable `-ngl` are not configuration.
        let empty = Overrides::from_lookup(|key| match key {
            "OLLAMA_LLM_LIBRARY" => Some("  ".to_string()),
            "LLAMA_ARG_NGL" => Some("lots".to_string()),
            _ => None,
        });
        assert_eq!(empty, Overrides::none());
    }

    /// No inventory is not "no GPU": no library is pinned and the engine autodetects. Pinning CPU
    /// here would silently disable the GPU on every install that cannot be probed.
    #[test]
    fn an_unavailable_inventory_leaves_the_engine_to_autodetect() {
        let plan = plan(&requests(), &[], Inventory::Unavailable, &Overrides::none());
        // Nothing is pinned: the engines autodetect. The caller must NOT launch a Jack reranker
        // on `Unverified` (there is no fit to grant it a device); that gate lives in the runtime.
        assert_eq!(plan.target(ModelKind::Judge), Target::Unverified);
        assert_eq!(plan.target(ModelKind::Embed), Target::Unverified);
        assert_eq!(plan.target(ModelKind::Rerank), Target::Unverified);
        assert_eq!(plan.judge_library(), None);
    }

    /// A probed machine with no GPU is a CPU machine — distinct from an unprobeable one.
    #[test]
    fn a_probed_machine_with_no_gpu_is_all_cpu() {
        let plan = plan(&requests(), &[], Inventory::Probed, &Overrides::none());
        for placement in plan.placements() {
            assert_eq!(placement.effective, Target::Cpu, "{placement:?}");
        }
        assert_eq!(plan.judge_library(), Some("cpu"));
    }

    /// A reranker with no Jack-owned engine is NOT a GPU claim: the plan reports the CPU fallback
    /// in both columns and consumes no VRAM, so the judge still fits.
    #[test]
    fn a_reranker_without_a_launchable_engine_stays_on_the_cpu() {
        let devices = [device(0, 2048, 2048, Some((5, 0)))];
        let no_engine = ModelRequest {
            gpu_capable: false,
            ..ModelKind::Rerank.request()
        };
        let plan = plan(
            std::slice::from_ref(&no_engine),
            &devices,
            Inventory::Probed,
            &Overrides::none(),
        );
        let placement = plan.placement(ModelKind::Rerank).expect("rerank");
        assert_eq!(placement.requested, Target::Gpu);
        assert_eq!(placement.effective, Target::Cpu);
        assert!(
            placement.reason.contains("no GPU-capable engine"),
            "{}",
            placement.reason
        );
        // It consumed no VRAM, so the judge still fits.
        let judge = super::plan(
            &[no_engine, ModelKind::Judge.request()],
            &devices,
            Inventory::Probed,
            &Overrides::none(),
        );
        assert_eq!(judge.target(ModelKind::Judge), Target::Gpu);
    }

    /// The measured laptop shape with a launchable Jack reranker: 392 MiB fits beside the 942 MiB
    /// judge, and both land on the 2 GB card. The 1,948 MiB embedder does not.
    #[test]
    fn a_launchable_reranker_fits_beside_the_judge_on_the_measured_card() {
        let devices = [device(0, 2048, 2048, Some((5, 0)))];
        let plan = plan(
            &[ModelKind::Rerank.request(), ModelKind::Judge.request()],
            &devices,
            Inventory::Probed,
            &Overrides::none(),
        );
        let placement = plan.placement(ModelKind::Rerank).expect("rerank");
        assert_eq!(placement.requested, Target::Gpu);
        assert_eq!(placement.effective, Target::Gpu);
        assert_eq!(placement.device, Some(0));
        assert_eq!(placement.vram_mib, RERANK_VRAM_MIB);
        assert_eq!(plan.target(ModelKind::Judge), Target::Gpu);
        assert_eq!(
            plan.rerank_cuda_library(),
            Some(OLLAMA_GPU_LIBRARY_PRE_TURING),
            "the measured MX130 is compute 5.0, so the reranker's bundled engine is cuda_v12"
        );
    }

    /// A Vulkan device yields NO CUDA runner: the runtime keeps the record's Vulkan engine. The
    /// variant rule must never pin a CUDA name on a backend that cannot load it.
    #[test]
    fn a_vulkan_device_yields_no_cuda_runner_for_the_reranker() {
        let vulkan = GpuDevice {
            index: 0,
            name: "AMD Radeon RX 6600".to_string(),
            backend: Backend::Vulkan,
            total_mib: 4096,
            free_mib: 4096,
            compute: None,
        };
        let plan = plan(
            &[ModelKind::Rerank.request()],
            &[vulkan],
            Inventory::Probed,
            &Overrides::none(),
        );
        assert_eq!(plan.target(ModelKind::Rerank), Target::Gpu);
        assert_eq!(plan.rerank_cuda_library(), None);
    }

    /// Every model gets exactly one `--debug` line naming its device and requested/effective
    /// target — the operator's requested deliverable #4.
    #[test]
    fn every_placed_model_has_a_debug_line_with_requested_and_effective() {
        let devices = [device(0, 2048, 2048, Some((5, 0)))];
        let plan = plan(&requests(), &devices, Inventory::Probed, &Overrides::none());
        let lines = plan.debug_lines();
        assert_eq!(lines.len(), 3, "{lines:?}");
        for line in &lines {
            assert!(line.contains("requested="), "{line}");
            assert!(line.contains("effective="), "{line}");
        }
        let judge = lines
            .iter()
            .find(|line| line.starts_with("model judge "))
            .expect("judge line");
        assert!(judge.contains("device=gpu0"), "{judge}");
        assert!(judge.contains("vram=942MiB"), "{judge}");
        let embed = lines
            .iter()
            .find(|line| line.starts_with("model embed "))
            .expect("embed line");
        assert!(embed.contains("effective=cpu"), "{embed}");
    }

    /// Two devices: a small one is preferred for a small model (best fit), leaving the large card
    /// available for the embedder.
    #[test]
    fn best_fit_keeps_a_large_device_free_for_a_large_model() {
        let devices = [
            device(0, 1024, 1024, Some((7, 5))),
            device(1, 8192, 8192, Some((8, 9))),
        ];
        let plan = plan(
            &[ModelKind::Judge.request(), ModelKind::Embed.request()],
            &devices,
            Inventory::Probed,
            &Overrides::none(),
        );
        assert_eq!(
            plan.placement(ModelKind::Judge).and_then(|p| p.device),
            Some(0),
            "942 MiB fits the 1024 MiB card and must not consume the 8192 MiB one"
        );
        assert_eq!(plan.target(ModelKind::Embed), Target::Gpu);
        assert_eq!(
            plan.placement(ModelKind::Embed).and_then(|p| p.device),
            Some(1)
        );
    }

    /// #505: the operator's laptop enumerated TWO devices — the Intel UHD iGPU (8430 MiB "free"
    /// = shared system RAM) at index 0 and the discrete 2 GB MX130 at index 1. The iGPU must not
    /// win the 1,948 MiB embedder: that fit is not real VRAM, so the embedder falls back to the CPU
    /// while the reranker and judge take the discrete card.
    #[test]
    fn a_discrete_card_is_preferred_over_an_integrated_one_reporting_shared_ram() {
        let devices = [
            intel_igpu(0, 8430, 8430),
            device(1, 1995, 1841, Some((5, 0))),
        ];
        let plan = plan(&requests(), &devices, Inventory::Probed, &Overrides::none());
        assert_eq!(
            plan.target(ModelKind::Embed),
            Target::Cpu,
            "the iGPU's shared RAM must not satisfy the 1,948 MiB embedder: {plan:#?}"
        );
        assert_eq!(
            plan.placement(ModelKind::Rerank).and_then(|p| p.device),
            Some(1),
            "the reranker must take the discrete card, not the iGPU"
        );
        assert_eq!(
            plan.placement(ModelKind::Judge).and_then(|p| p.device),
            Some(1),
            "the judge must take the discrete card, not the iGPU"
        );
    }

    /// #505: an iGPU-only machine is a CPU fallback. Its "free MiB" is system RAM.
    #[test]
    fn an_integrated_only_machine_falls_back_to_the_cpu() {
        let devices = [intel_igpu(0, 8430, 8430)];
        let plan = plan(&requests(), &devices, Inventory::Probed, &Overrides::none());
        for placement in plan.placements() {
            assert_eq!(
                placement.effective,
                Target::Cpu,
                "an integrated device cannot satisfy a VRAM fit: {placement:?}"
            );
        }
        assert!(
            plan.placement(ModelKind::Embed)
                .expect("embed")
                .reason
                .contains("shared system RAM"),
            "{:?}",
            plan.placement(ModelKind::Embed)
        );
    }

    /// #505: an operator's explicit GPU override still wins on an iGPU-only machine; the policy
    /// only ranks integrated devices below discrete ones.
    #[test]
    fn an_operator_override_can_use_an_integrated_device() {
        let devices = [intel_igpu(0, 8430, 8430)];
        let overrides = Overrides::none().set(ModelKind::Rerank, Target::Gpu);
        let plan = plan(
            &[ModelKind::Rerank.request()],
            &devices,
            Inventory::Probed,
            &overrides,
        );
        let placement = plan.placement(ModelKind::Rerank).expect("rerank");
        assert_eq!(placement.effective, Target::Gpu);
        assert_eq!(placement.device, Some(0));
        assert!(
            placement.reason.contains("operator override"),
            "{}",
            placement.reason
        );
    }

    /// #505: a discrete CUDA device and an Intel iGPU in one list — the iGPU must never win, even
    /// when it reports far more "free" memory.
    #[test]
    fn a_discrete_cuda_device_wins_over_an_intel_igpu() {
        let devices = [
            intel_igpu(0, 8430, 8430),
            device(1, 4096, 4096, Some((7, 5))),
        ];
        let plan = plan(
            &[ModelKind::Embed.request()],
            &devices,
            Inventory::Probed,
            &Overrides::none(),
        );
        let placement = plan.placement(ModelKind::Embed).expect("embed");
        assert_eq!(placement.effective, Target::Gpu);
        assert_eq!(
            placement.device,
            Some(1),
            "the discrete CUDA device must win over the iGPU: {placement:?}"
        );
    }

    /// The parser keeps the Vulkan iGPU as a device with the name the type rule reads; the plan
    /// then ranks it below the discrete entry. The output carries no `type` field, so the name is
    /// the discriminator (measured: `Vulkan0: Intel(R) UHD Graphics (8430 MiB, 8430 MiB free)`).
    #[test]
    fn a_vulkan_igpu_line_is_parsed_and_ranked_below_the_discrete_card() {
        let text = "\
Available devices:
  Vulkan0: Intel(R) UHD Graphics (8430 MiB, 8430 MiB free)
  Vulkan1: NVIDIA GeForce MX130 (1995 MiB, 1841 MiB free)
";
        let devices = parse_list_devices(text);
        assert_eq!(devices.len(), 2, "{devices:?}");
        assert!(devices[0].is_integrated(), "{:?}", devices[0]);
        assert!(!devices[1].is_integrated(), "{:?}", devices[1]);
        let plan = super::plan(
            &[ModelKind::Rerank.request()],
            &devices,
            Inventory::Probed,
            &Overrides::none(),
        );
        assert_eq!(
            plan.placement(ModelKind::Rerank).and_then(|p| p.device),
            Some(1)
        );
    }

    /// The parser reads the measured llama.cpp shape and attaches the CUDA capability.
    #[test]
    fn list_devices_output_is_parsed_with_memory_and_compute_capability() {
        let text = "\
ggml_cuda_init: found 1 CUDA devices:
  Device 0: NVIDIA GeForce MX130, compute capability 5.0, VMM: yes
Available devices:
  CUDA0: NVIDIA GeForce MX130 (2048 MiB, 1877 MiB free)
";
        let devices = parse_list_devices(text);
        assert_eq!(devices.len(), 1, "{devices:?}");
        assert_eq!(devices[0].index, 0);
        assert_eq!(devices[0].name, "NVIDIA GeForce MX130");
        assert_eq!(devices[0].backend, Backend::Cuda);
        assert_eq!(devices[0].total_mib, 2048);
        assert_eq!(devices[0].free_mib, 1877);
        assert_eq!(devices[0].compute, Some((5, 0)));
    }

    /// A CPU entry is never a GPU candidate, and a device line without memory is not guessed.
    #[test]
    fn cpu_and_shape_incomplete_device_lines_are_skipped() {
        let text = "\
Available devices:
  CPU: AMD Ryzen 7 (16 cores)
  Vulkan0: AMD Radeon without memory figures
";
        assert!(parse_list_devices(text).is_empty());
    }

    /// The probe COMMAND must carry the same backend environment Ollama gives its engine. Without
    /// it, a bare `--list-devices` on the operator's MX130 exits 0 with an EMPTY list (#505
    /// pre-merge catch), which would silently place the judge on the CPU.
    #[test]
    fn the_probe_command_carries_the_cuda_backend_environment() {
        let bin = Path::new("/opt/ollama/llama-server");
        let backend = Path::new("/opt/ollama/cuda_v12");
        let command = list_devices_command(bin, Some(backend));

        let env_value = |key: &str| {
            command.get_envs().find_map(|(name, value)| {
                if name == std::ffi::OsStr::new(key) {
                    value.map(std::ffi::OsStr::to_os_string)
                } else {
                    None
                }
            })
        };
        assert_eq!(
            env_value("GGML_BACKEND_PATH").as_deref(),
            Some(std::ffi::OsStr::new("/opt/ollama/cuda_v12/libggml-cuda.so"))
        );
        let expected = std::env::join_paths([backend, Path::new("/opt/ollama")])
            .expect("join the backend paths");
        assert_eq!(env_value("LD_LIBRARY_PATH"), Some(expected));

        // The bare attempt invents no backend environment.
        let bare = list_devices_command(bin, None);
        assert!(bare.get_envs().all(|(name, _)| {
            name != std::ffi::OsStr::new("LD_LIBRARY_PATH")
                && name != std::ffi::OsStr::new("GGML_BACKEND_PATH")
        }));
    }

    /// The real install layout: one engine with `cuda_v13/` and `cuda_v12/` beside it. `v13` is
    /// tried first and fails to initialise on this compute-5.0 card (backend errors, empty list);
    /// `v12` then names the card. The probe must return the v12 device, in that order.
    #[cfg(unix)]
    #[test]
    fn the_probe_falls_from_cuda_v13_to_cuda_v12_and_names_the_card() {
        let dir = unique_scratch("probe-layout");
        for variant in ["cuda_v13", "cuda_v12"] {
            std::fs::create_dir_all(dir.join(variant)).unwrap();
            std::fs::write(dir.join(variant).join("libggml-cuda.so"), b"stub").unwrap();
        }
        let log = dir.join("probe.log");
        let engine = dir.join("llama-server");
        let body = format!(
            r#"#!/bin/sh
case "$GGML_BACKEND_PATH" in
  *cuda_v13*) echo "cuda_v13" >> '{log}'; echo "load_backend: failed to load cuda_v13"; echo "Available devices:"; exit 0 ;;
  *cuda_v12*) echo "cuda_v12" >> '{log}'; echo "ggml_cuda_init: found 1 CUDA devices:"; echo "  Device 0: NVIDIA GeForce MX130, compute capability 5.0, VMM: yes"; echo "Available devices:"; echo "  CUDA0: NVIDIA GeForce MX130 (1995 MiB, 1578 MiB free)"; exit 0 ;;
  *) echo "bare" >> '{log}'; echo "Available devices:"; exit 0 ;;
esac
"#,
            log = log.display()
        );
        // Install the stand-in the race-free way the other process tests use: stage the file, make
        // it executable, then `mv` it into place.
        let staging = engine.with_extension("tmp-install");
        let status = Command::new("sh")
            .arg("-c")
            .arg("set -e; printf '%s' \"$2\" > \"$1\"; chmod 0755 \"$1\"; mv -f \"$1\" \"$3\"")
            .arg("sh")
            .arg(&staging)
            .arg(&body)
            .arg(&engine)
            .status()
            .expect("install the fake engine");
        assert!(status.success(), "the stand-in installer failed: {status}");

        let devices =
            devices_from(&engine, LIST_DEVICES_TIMEOUT).expect("at least one attempt ran");
        assert_eq!(devices.len(), 1, "{devices:?}");
        assert_eq!(devices[0].backend, Backend::Cuda);
        assert_eq!(devices[0].compute, Some((5, 0)));
        assert_eq!(devices[0].free_mib, 1578);

        let order: Vec<String> = std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect();
        assert_eq!(
            order,
            vec!["cuda_v13".to_string(), "cuda_v12".to_string()],
            "v13 is tried first and v12 wins on compute 5.0"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #890: a probe child that NEVER exits must not hang the caller.
    ///
    /// This is the measured shape on the build host: `llama-server --list-devices` stuck in uninterruptible
    /// `D` state on `rpm_resume`, which never returns and so hung every node attach. The stand-in
    /// engine below prints a device list and then sleeps forever, exactly as a wedged child does.
    /// The probe must give up at the deadline, treat the attempt as failed, and come back
    /// `Unavailable` inside the budget instead of blocking for the child's lifetime.
    #[cfg(unix)]
    #[test]
    fn a_probe_child_that_never_exits_is_bounded_by_the_deadline() {
        let dir = unique_scratch("probe-wedged");
        let engine = dir.join("llama-server");
        // The device list IS printed before the hang, so this also pins the stronger property: a
        // child that has already said everything it is going to say is still not waited on forever.
        //
        // The trap matters: a D-state child does NOT run its signal handler until the kernel
        // syscall returns, so `kill` has no visible effect and a bounded reap is the only thing
        // between the caller and an unbounded wait. A plain shell would die on SIGTERM and `try_wait`
        // would reap it at once, exercising nothing.
        let body = r#"#!/bin/sh
trap '' TERM
echo "Available devices:"
echo "  CUDA0: NVIDIA GeForce MX130 (1995 MiB, 1578 MiB free)"
sleep 600
"#;
        let staging = engine.with_extension("tmp-install");
        let status = Command::new("sh")
            .arg("-c")
            .arg("set -e; printf '%s' \"$2\" > \"$1\"; chmod 0755 \"$1\"; mv -f \"$1\" \"$3\"")
            .arg("sh")
            .arg(&staging)
            .arg(body)
            .arg(&engine)
            .status()
            .expect("install the wedged stand-in engine");
        assert!(status.success(), "the stand-in installer failed: {status}");

        let timeout = Duration::from_millis(300);
        let started = Instant::now();
        let devices = devices_from(&engine, timeout);
        let elapsed = started.elapsed();

        // The whole budget is the deadline plus the bounded reap: nothing may wait for a child that
        // ignores the kill for its own lifetime.
        let budget = timeout + DEVICE_PROBE_REAP_GRACE + Duration::from_secs(2);
        assert!(
            elapsed < budget,
            "the probe waited for the child instead of its deadline + reap grace: {elapsed:?}"
        );
        // The attempt produced no finished status, so it is not a claim about the machine: the
        // caller must read `Unavailable` (engine autodetect) rather than "no GPU".
        assert_eq!(devices, None, "{devices:?}");

        // The STARTUP path: `ensure` -> `probe`. Every attempt of a wedged binary fails, so the
        // inventory must come back `Unavailable` (the engine autodetects; a GPU-less claim would be
        // wrong) and, decisively, must still be bounded - this is the call that hung Jack.
        let started = Instant::now();
        let (found, inventory) = probe_within(std::slice::from_ref(&engine), timeout);
        let startup_elapsed = started.elapsed();
        let startup_budget = (timeout + DEVICE_PROBE_REAP_GRACE) * 3 + Duration::from_secs(2);
        assert!(
            startup_elapsed < startup_budget,
            "startup hung on a wedged probe: {startup_elapsed:?}"
        );
        assert!(found.is_empty(), "{found:?}");
        assert_eq!(inventory, Inventory::Unavailable);

        // Kill the sleeper so the test does not leak it.
        // The sleeper escaped the probe's group, so the probe's kill cannot reach it: take it down by
        // the pid the stand-in recorded. `pkill -f "sleep 600"` would also hit another test's sleeper.
        if let Ok(pid) = std::fs::read_to_string(dir.join("sleeper.pid")) {
            let _ = Command::new("kill").arg(pid.trim()).status();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #914: every member of a process group, from `/proc`. A zombie has already exited and is
    /// counted as gone — the probe kills, it does not reap every grandchild.
    ///
    /// `pid (comm) state ppid pgrp`, and `comm` may hold spaces and parens, so the fields are read
    /// after the LAST `)`.
    #[cfg(target_os = "linux")]
    fn group_members(group: u32) -> Vec<u32> {
        let mut members = Vec::new();
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return members;
        };
        for entry in entries.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                continue;
            };
            let Some((_, rest)) = stat.rsplit_once(')') else {
                continue;
            };
            let mut fields = rest.split_whitespace();
            let Some(state) = fields.next() else { continue };
            let _ppid = fields.next();
            if fields.next().and_then(|f| f.parse::<u32>().ok()) == Some(group)
                && !matches!(state, "Z" | "X")
            {
                members.push(pid);
            }
        }
        members
    }

    /// #914: wait up to two seconds for `group` to have no live member.
    #[cfg(target_os = "linux")]
    fn wait_for_group_gone(group: u32) -> bool {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if group_members(group).is_empty() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        group_members(group).is_empty()
    }

    /// #914: install a stand-in engine from `body`, and return its path. The body records its own
    /// pid in `<engine>.pid` so a test can address its process group (`process_group(0)` makes the
    /// pid the group id).
    #[cfg(target_os = "linux")]
    fn install_probe(dir: &Path, name: &str, body: &str) -> PathBuf {
        let engine = dir.join(name);
        std::fs::write(&engine, body).expect("write the stand-in engine");
        let mut perms = std::fs::metadata(&engine)
            .expect("stat the stand-in engine")
            .permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
        std::fs::set_permissions(&engine, perms).expect("chmod the stand-in engine");
        engine
    }

    /// #874: wait (bounded) for the stand-in to record its pid, then clear the file so the caller
    /// measures its own run rather than this one's.
    #[cfg(target_os = "linux")]
    fn wait_for_the_recorded_pid(dir: &Path) {
        let path = dir.join("engine.pid");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(text) = std::fs::read_to_string(&path) {
                if text.trim().parse::<u32>().is_ok() {
                    let _ = std::fs::remove_file(&path);
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("the stand-in never recorded its pid even with a warm-up run");
    }

    #[cfg(target_os = "linux")]
    fn recorded_group(dir: &Path) -> u32 {
        let path = dir.join("engine.pid");
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Ok(text) = std::fs::read_to_string(&path) {
                if let Ok(pid) = text.trim().parse::<u32>() {
                    return pid;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("the stand-in engine never recorded its pid");
    }

    /// #914: a probe whose child had to be given up on must not leave its process group running.
    ///
    /// This is the shape seen on the build host: the probe times out on a wedged engine, kills the
    /// SHELL, and the shell's own `sleep 600` is reparented to init and lives on — in the incident
    /// it also held an inherited `flock` on the shared build lock. The group is the unit that has to
    /// be killed, not the direct child.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_probe_child_and_its_group_are_gone_after_the_deadline() {
        let dir = unique_scratch("probe-group-deadline");
        let engine = install_probe(
            &dir,
            "llama-server",
            &format!(
                "#!/bin/sh\ntrap '' TERM\necho $$ > {}\necho \"Available devices:\"\n\
                 echo \"  CUDA0: NVIDIA GeForce MX130 (1995 MiB, 1578 MiB free)\"\n\
                 \nsleep 600\n",
                dir.join("engine.pid").display()
            ),
        );
        // #874: prove the stand-in actually runs before the clock starts. `devices_from` begins its
        // deadline the instant it is called, so on a loaded box the probe could give up before the
        // script had been scheduled even once - no pid file, and `recorded_group` panicked "never
        // recorded its pid" on a probe that had done nothing wrong (1 in 6 measured). The warm-up's
        // pid is cleared so `recorded_group` reads the one the measured run writes.
        let _ = devices_from(&engine, Duration::from_secs(5));
        wait_for_the_recorded_pid(&dir);
        let _ = devices_from(&engine, Duration::from_millis(300));

        let group = recorded_group(&dir);
        let left = group_members(group);
        assert!(
            wait_for_group_gone(group),
            "the probe left its process group running: {left:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #914: the SAME must hold on the SUCCESS path, where the child exits by itself.
    ///
    /// A `#!/bin/sh` engine that forks its real work and returns is the ordinary case, and it is the
    /// one the deadline kill never covered: the shell exits cleanly, the probe is happy, and the
    /// orphaned grandchild is left to init. A successful probe must take it down too.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_probe_group_is_gone_after_a_successful_call() {
        let dir = unique_scratch("probe-group-success");
        let engine = install_probe(
            &dir,
            "llama-server",
            &format!(
                "#!/bin/sh\necho $$ > {}\necho \"Available devices:\"\n\
                 echo \"  CUDA0: NVIDIA GeForce MX130 (1995 MiB, 1578 MiB free)\"\n\
                 \n(sleep 600 &)\n",
                dir.join("engine.pid").display()
            ),
        );
        // #874: prove the stand-in actually runs before the clock starts. `devices_from` begins its
        // deadline the instant it is called, so on a loaded box the probe could give up before the
        // script had been scheduled even once - no pid file, and `recorded_group` panicked "never
        // recorded its pid" on a probe that had done nothing wrong (1 in 6 measured). The warm-up's
        // pid is cleared so `recorded_group` reads the one the measured run writes.
        let _ = devices_from(&engine, Duration::from_secs(5));
        wait_for_the_recorded_pid(&dir);
        let devices = devices_from(&engine, Duration::from_secs(5));
        // `as_ref` so the message below can still borrow it: `map` would consume `devices`.
        assert_eq!(
            devices.as_ref().map(|d| d.len()),
            Some(1),
            "the stand-in still reports its device: {devices:?}"
        );

        let group = recorded_group(&dir);
        let left = group_members(group);
        assert!(
            wait_for_group_gone(group),
            "a successful probe left its process group running: {left:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #874: a probe whose output is already printed must not be reported as "no devices".
    ///
    /// The stand-in below does exactly what the test at `placement.rs:2311` stands in for — prints the
    /// list, then leaves a `sleep 600` behind and exits 0. The `setsid` is what makes the failure
    /// deterministic: the sleeper leaves the probe's process group, so `kill(-pgid)` cannot close the
    /// stdout pipe, the bounded read runs to its full deadline against an EMPTY buffer and the
    /// received bytes are discarded with the status. `devices_from` then says `Some([])`, and the
    /// devices assertion fails on a machine that answered correctly.
    ///
    /// The budget is the shipped one (5 s) so this measures the real code path, not a tightened one.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_probe_keeps_the_output_it_already_printed_when_its_pipe_holder_survives_the_kill() {
        const RUNS: usize = 3;
        let dir = unique_scratch("probe-escaped-holder");
        let engine = install_probe(
            &dir,
            "llama-server",
            &format!(
                "#!/bin/sh\necho \"Available devices:\"\n\
                 echo \"  CUDA0: NVIDIA GeForce MX130 (1995 MiB, 1578 MiB free)\"\n\
                 echo $$ > {}\nsetsid sh -c 'echo $$ >> {}; exec sleep 600' &\nexit 0\n",
                dir.join("engine.pid").display(),
                dir.join("sleeper.pid").display(),
            ),
        );
        let mut kept = 0;
        for i in 0..RUNS {
            let devices = devices_from(&engine, Duration::from_secs(5));
            match devices.as_ref().map(|d| d.len()) {
                Some(1) => kept += 1,
                other => eprintln!("iteration {i}: a printed list was thrown away -> {other:?}"),
            }
        }
        // The sleeper escaped the probe's group, so the probe's own kill cannot reach it: take it
        // down by the pid the stand-in recorded ("pkill -f" would also hit another test's sleeper).
        for pid in std::fs::read_to_string(dir.join("sleeper.pid"))
            .unwrap_or_default()
            .lines()
        {
            let _ = Command::new("kill").arg(pid.trim()).status();
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            kept, RUNS,
            "the probe reported no devices although the stand-in had printed them and exited 0: \
             {kept}/{RUNS} kept the list (#874)"
        );
    }

    /// A non-CUDA GPU yields no Ollama CUDA library; autodetect must own that choice.
    #[test]
    fn a_non_cuda_device_does_not_invent_a_cuda_library() {
        let device = GpuDevice {
            index: 0,
            name: "AMD Radeon".to_string(),
            backend: Backend::Vulkan,
            total_mib: 8192,
            free_mib: 8192,
            compute: None,
        };
        let plan = plan(
            &[ModelKind::Judge.request()],
            &[device],
            Inventory::Probed,
            &Overrides::none(),
        );
        assert_eq!(plan.target(ModelKind::Judge), Target::Gpu);
        assert_eq!(plan.judge_library(), None);
    }

    /// #580: a CUDA device whose compute capability the engine did NOT print pins NO library, so
    /// Ollama's own autodetect names the backend.
    ///
    /// This is the measured fleet host AGX Orin shape: `--list-devices` prints
    /// `CUDA0: Orin (62840 MiB, …)` with no `Device 0:` capability block, and the old
    /// `None => pre-Turing` guess pinned `cuda_v12`, which enumerates that card and then aborts
    /// `rc=134` ("the provided PTX was compiled with an unsupported toolchain") on its first
    /// kernel. The backend that works there is the install's own `cuda_jetpack6`, a name Jack's
    /// vocabulary cannot express — so an absent measurement must reach the engine, not be guessed.
    #[test]
    fn a_cuda_device_with_an_unprinted_capability_pins_no_library() {
        let plan = plan(
            &[ModelKind::Judge.request()],
            &[device(0, 62840, 62840, None)],
            Inventory::Probed,
            &Overrides::none(),
        );
        assert_eq!(
            plan.target(ModelKind::Judge),
            Target::Gpu,
            "the fit still places the judge on the device: the VRAM IS measured"
        );
        assert_eq!(
            plan.judge_library(),
            None,
            "#580: an unreadable capability is not a licence to guess a runner name"
        );
    }

    /// #580's other half: a MEASURED capability still pins its line, so the pre-Turing card #505
    /// was written for keeps its bundled `cuda_v12`. The fix must not turn the MX130 into an
    /// autodetect gamble — that card's capability IS printed.
    #[test]
    fn a_cuda_device_with_a_printed_capability_still_pins_its_line() {
        let old = plan(
            &[ModelKind::Judge.request()],
            &[device(0, 2048, 2048, Some((5, 0)))],
            Inventory::Probed,
            &Overrides::none(),
        );
        assert_eq!(old.judge_library(), Some(OLLAMA_GPU_LIBRARY_PRE_TURING));

        let new = plan(
            &[ModelKind::Judge.request()],
            &[device(0, 8192, 8192, Some((8, 9)))],
            Inventory::Probed,
            &Overrides::none(),
        );
        assert_eq!(new.judge_library(), Some(OLLAMA_GPU_LIBRARY_TURING));
    }

    /// #580 deliberately leaves the RERANKER on the pre-Turing guess for an unreadable
    /// capability: its variant only seeds `engine_candidates`, a list the caller walks on a failed
    /// warm probe, and `None` there would demote the install record's own CUDA prebuilt. The
    /// asymmetry is pinned so a later reader cannot "tidy" the two callers into agreement.
    #[test]
    fn the_reranker_keeps_its_guess_where_the_judge_no_longer_does() {
        let unreadable = device(0, 8192, 8192, None);
        let plan = plan(
            &[ModelKind::Rerank.request(), ModelKind::Judge.request()],
            &[unreadable],
            Inventory::Probed,
            &Overrides::none(),
        );
        assert_eq!(
            plan.rerank_cuda_library(),
            Some(OLLAMA_GPU_LIBRARY_PRE_TURING),
            "the reranker's variant is a candidate seed, and #580 measured nothing here"
        );
        assert_eq!(
            plan.judge_library(),
            None,
            "the judge has exactly one runner and no recovery, so it must not guess"
        );
    }

    // --- #581: a placement is only real once a load says where the work landed ---

    /// The report a healthy GPU load prints, as measured on the fleet host (#581).
    const GPU_LOAD: &str = "\
llama_model_load: offloaded 29/29 layers to GPU
llm_load_tensors:      CUDA0 model buffer size =  1564.18 MiB
llama_model_load: model size =  1975.4 MiB
";

    /// A CPU-only load: the model is entirely on the host.
    const CPU_LOAD: &str = "\
llama_model_load: offloaded 0/29 layers to GPU
llm_load_tensors:  CPU_Mapped model buffer size =  1975.40 MiB
";

    #[test]
    fn a_fully_offloaded_report_reads_as_gpu_resident() {
        assert_eq!(
            parse_load_residency(GPU_LOAD),
            Residency::Gpu {
                offloaded: 29,
                layers: 29
            }
        );
    }

    #[test]
    fn a_partially_offloaded_model_is_not_gpu_resident() {
        // The state a `CUDA0 model buffer size` line alone hides: some layers are on the device, so
        // some of the work is not. #581's whole point is that this must not read as resident.
        let report = "\
llama_model_load: offloaded 13/29 layers to GPU
llm_load_tensors:      CUDA0 model buffer size =   900.00 MiB
llm_load_tensors:  CPU_Mapped model buffer size =  1075.40 MiB
";
        assert_eq!(
            parse_load_residency(report),
            Residency::Cpu {
                offloaded: 13,
                layers: 29
            }
        );
    }

    #[test]
    fn a_silent_report_proves_nothing_rather_than_reading_as_cpu() {
        // Deliberately NOT `Cpu`: a truncated report is an absence of evidence, and demoting a
        // healthy placement on a parsing quirk would be the same defect in the other direction.
        assert_eq!(parse_load_residency(""), Residency::Unknown);
        assert_eq!(
            parse_load_residency("llama_model_load: model size = 1975.4 MiB"),
            Residency::Unknown
        );
        // A CUDA buffer with no offload line is real device memory but not proof of residence.
        assert_eq!(
            parse_load_residency("llm_load_tensors: CUDA0 model buffer size = 1564.18 MiB"),
            Residency::Unknown
        );
    }

    #[test]
    fn a_cpu_only_report_reads_as_cpu_resident() {
        assert_eq!(
            parse_load_residency(CPU_LOAD),
            Residency::Cpu {
                offloaded: 0,
                layers: 29
            }
        );
    }

    #[test]
    fn a_gpu_plan_the_engine_satisfies_from_the_host_is_a_mismatch() {
        // The #581 false positive: the load succeeded, so a check that only watches for errors
        // would call this a pass, while the work is on the CPU.
        assert_eq!(
            classify_load(Target::Gpu, CPU_LOAD, true),
            LoadCheck::ResidencyMismatch {
                planned: Target::Gpu,
                observed: Residency::Cpu {
                    offloaded: 0,
                    layers: 29
                },
            }
        );
        // And an unreadable report against a GPU claim is also not a pass.
        assert_eq!(
            classify_load(Target::Gpu, "", true),
            LoadCheck::ResidencyMismatch {
                planned: Target::Gpu,
                observed: Residency::Unknown,
            }
        );
    }

    #[test]
    fn an_abort_is_a_failure_whatever_the_report_says() {
        // `cuda_v12` on this Orin printed a device line and then aborted rc=134; a report written
        // before the crash cannot describe where the model ran, so the exit status wins.
        let check = classify_load(Target::Gpu, GPU_LOAD, false);
        assert!(
            matches!(check, LoadCheck::Failed { .. }),
            "an abort must never read as verified, got {check:?}"
        );
        assert!(check.summary().starts_with("load check: FAILED"));
    }

    #[test]
    fn a_gpu_plan_the_engine_honours_is_verified() {
        let check = classify_load(Target::Gpu, GPU_LOAD, true);
        assert!(check.is_verified());
        assert_eq!(
            check.summary(),
            "load check: verified (gpu-resident)",
            "the pass line names residence, not just success"
        );
    }

    #[test]
    fn an_autodetect_plan_accepts_whatever_the_engine_chose() {
        // `Unverified` is the deliberate "let the engine decide" target (#580 relies on it), so the
        // engine's own choice is consistent with the plan rather than a mismatch.
        assert!(classify_load(Target::Unverified, GPU_LOAD, true).is_verified());
        assert!(classify_load(Target::Unverified, CPU_LOAD, true).is_verified());
        // A CPU plan that the engine put on the device is still a mismatch in the other direction.
        assert!(matches!(
            classify_load(Target::Cpu, GPU_LOAD, true),
            LoadCheck::ResidencyMismatch { .. }
        ));
        assert!(classify_load(Target::Cpu, CPU_LOAD, true).is_verified());
    }

    #[test]
    fn a_check_that_did_not_run_does_not_read_as_a_pass() {
        let check = LoadCheck::NotRun;
        assert!(!check.is_verified());
        assert_eq!(check.summary(), "load check: not run (nothing is claimed)");
    }

    /// #581: the action predicate and the reporting label are deliberately different questions.
    /// Only a MEASURED CPU residency under a GPU plan may make a caller kill an engine; an
    /// `Unknown` observation is an absence of evidence and must not demote a healthy GPU engine.
    #[test]
    fn only_a_measured_cpu_residency_is_actionable_as_a_demotion() {
        let cpu = Residency::Cpu {
            offloaded: 0,
            layers: 29,
        };
        let gpu = Residency::Gpu {
            offloaded: 29,
            layers: 29,
        };
        // The #581 defect: planned GPU, measured on the host.
        let demoted = classify_residency(Target::Gpu, cpu);
        assert!(demoted.is_demoted_to_cpu());
        assert!(!demoted.is_verified());
        // Reported as a mismatch so it is never printed as a pass.
        assert!(
            demoted.summary().contains("MISMATCH"),
            "{}",
            demoted.summary()
        );

        // Planned GPU, engine said nothing readable: a mismatch for REPORTING, but not actionable
        // as a demotion — this is the arm that would otherwise fail a healthy GPU engine.
        let unknown = classify_residency(Target::Gpu, Residency::Unknown);
        assert!(!unknown.is_demoted_to_cpu());
        assert!(!unknown.is_verified());

        // A CPU plan is honoured by a CPU residency, and an honest CPU load is not a defect.
        let intended = classify_residency(Target::Cpu, cpu);
        assert!(intended.is_verified());
        assert!(!intended.is_demoted_to_cpu());

        // A GPU observation under a CPU plan is still a mismatch worth seeing.
        let over = classify_residency(Target::Cpu, gpu);
        assert!(!over.is_verified());
        assert!(!over.is_demoted_to_cpu());
    }

    /// #603: a measured CPU landing must be REPORTABLE even when the plan never claimed the GPU.
    ///
    /// The old reporting test was `is_demoted_to_cpu`, which by construction needs `planned: Gpu`.
    /// The #603 shape is the opposite: the judge falls back to SAGE's stock tag, the stock tag
    /// autodetects the offload, and the engine settles on the CPU while the plan says `Cpu` or
    /// `Unverified`. `classify_residency` calls that `Verified`, so nothing was printed and the
    /// operator was told the judge was healthy.
    #[test]
    fn a_measured_cpu_landing_is_reportable_whatever_the_plan_claimed() {
        let cpu = Residency::Cpu {
            offloaded: 0,
            layers: 29,
        };
        // The #603 arm: an honest CPU plan observed on the CPU is still a CPU judge.
        let intended = classify_residency(Target::Cpu, cpu);
        assert!(
            intended.is_verified(),
            "a CPU plan honouring itself is verified"
        );
        assert!(!intended.is_demoted_to_cpu(), "no GPU claim was made");
        assert!(
            intended.observed_cpu(),
            "#603: still reported as a CPU landing"
        );

        // The unprobeable-inventory arm: the engine autodetected onto the CPU.
        let autodetected = classify_residency(Target::Unverified, cpu);
        assert!(autodetected.is_verified());
        assert!(autodetected.observed_cpu());

        // A GPU plan measured on the host is BOTH a mismatch and a CPU landing.
        let demoted = classify_residency(Target::Gpu, cpu);
        assert!(demoted.is_demoted_to_cpu());
        assert!(demoted.observed_cpu());

        // Neither predicate may read an unreadable report as a CPU verdict: absence of evidence is
        // not proof of CPU residence, and reporting it as one would cry wolf on a healthy engine.
        for planned in [Target::Gpu, Target::Cpu, Target::Unverified] {
            let unknown = classify_residency(planned, Residency::Unknown);
            assert!(
                !unknown.observed_cpu(),
                "{planned:?}: an unreadable report is not a CPU landing"
            );
        }

        // A GPU landing is never a CPU landing.
        let gpu = Residency::Gpu {
            offloaded: 29,
            layers: 29,
        };
        for planned in [Target::Gpu, Target::Cpu, Target::Unverified] {
            assert!(!classify_residency(planned, gpu).observed_cpu());
        }
    }
}
