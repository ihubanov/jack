//! # jack-sandbox — the sandbox seam
//!
//! This crate owns Jack's process-confinement contract: the [`Sandbox`] interface a tool
//! runtime applies to every spawned child process, the [`SandboxSpec`] that describes what a
//! given process may touch, and the [`Availability`] a backend reports for the host. The
//! native Linux backend (namespaces + Landlock + seccomp) ships behind this trait under the
//! `linux-sandbox` feature (issue #44); macOS and Windows backends can be added later without
//! touching the call sites.
//!
//! ## What is (and is not) here
//!
//! The seam plus one pass-through [`NoopSandbox`] (the default/fallback — it confines
//! nothing) and the native [`LinuxSandbox`], feature-gated so the default `cargo build
//! --workspace` stays dependency-light. A **default** build therefore applies no confinement;
//! enable `linux-sandbox` for Landlock + seccomp (`linux.rs`).
//!
//! ## Where policy lives
//!
//! The sandbox does **not** decide what a process may do. That is policy, owned by
//! `jack-perm`; the runtime turns a permission decision into a [`SandboxSpec`] and hands it
//! here. So `jack-sandbox` depends on neither `jack-perm` nor `jack-core` — it is a leaf
//! that only *enforces* what it is told.
//!
//! ## Clean-room note
//!
//! This contract is Jack's own design (the sandbox trait is a seam, precisely so the backend
//! stays swappable). It reproduces no specific behavior, so it carries no fixture. The
//! confinement *behavior* a backend must produce is captured against the running CLI — see
//! `docs/provenance.md`.

#![deny(missing_docs)]

use std::path::PathBuf;
use std::process::Command;

use serde::{Deserialize, Serialize};

/// What a confined process is permitted to touch.
///
/// A spec is *policy data*: produced by the permission layer's decision and handed to the
/// sandbox, which does not derive it. Roots are expected to be absolute and canonicalised by
/// the caller.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxSpec {
    /// Filesystem roots the process may read from.
    pub allow_read: Vec<PathBuf>,
    /// Filesystem roots the process may write to.
    pub allow_write: Vec<PathBuf>,
    /// Whether the process may open network sockets. Defaults to no network.
    ///
    /// This bit alone is a **kernel-plane** switch: `false` denies `socket`/`socketpair`
    /// outright, `true` adds no filter arm at all. Host-level policy is [`Self::allow_hosts`],
    /// and the combination is reported by [`Self::reach`] rather than left to be inferred.
    pub allow_network: bool,
    /// Hosts a tool may reach when [`Self::allow_network`] is `true` (#355).
    ///
    /// **The empty list is not "deny all" — it is "no host policy", i.e. today's behaviour.**
    /// A non-empty list expresses intent to narrow egress to those hosts (exact, or a
    /// dot-anchored subdomain) at the **client plane**: the process that makes the request would
    /// refuse a host it was not granted.
    ///
    /// **Nothing shipped sets this list, and no client consults it yet** (#355). It is policy
    /// data plus a predicate ([`Reach::permits_host`]) waiting for a caller; until one is wired,
    /// a non-empty list changes no behaviour. The `Bash` tool leaves it empty and asks for
    /// `allow_network: false`, which denies sockets at the kernel.
    ///
    /// It is deliberately **not** a kernel-level host filter. seccomp matches syscalls and their
    /// scalar arguments, never hostnames, so a confined child that opens its own socket is bound
    /// by nothing here. [`Self::reach`] says so in the report instead of letting the type imply a
    /// guarantee the kernel cannot make.
    #[serde(default)]
    pub allow_hosts: Vec<String>,
}

/// What a [`SandboxSpec`] actually lets a confined process reach — the honest reading (#355).
///
/// Derived from the spec rather than assumed from `allow_network`, because one bool cannot express
/// the three cases that exist in reality: no sockets at all, sockets with no host policy, and
/// sockets a client-plane caller would narrow to named hosts while the kernel still permits a raw
/// one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reach", rename_all = "snake_case")]
pub enum Reach {
    /// No sockets: the kernel denies them (seccomp).
    None,
    /// Sockets open with **no host policy** — unconstrained, as before #355.
    Unconstrained,
    /// Sockets open, and a **client-plane** caller that consults [`Reach::permits_host`] would
    /// refuse hosts outside `hosts`.
    ///
    /// The kernel plane is unchanged: a child that opens its own socket reaches anywhere. That
    /// residue is stated by [`Reach::residue`] and belongs in any report of this mode. No caller
    /// is wired yet (#355), so this mode describes policy data rather than enforced egress, and
    /// nothing shipped sets `allow_hosts`.
    HostsOnly {
        /// The hosts a client-plane caller would be allowed to reach.
        hosts: Vec<String>,
    },
}

impl SandboxSpec {
    /// What this spec actually permits on the network (#355).
    #[must_use]
    pub fn reach(&self) -> Reach {
        if !self.allow_network {
            Reach::None
        } else if self.allow_hosts.is_empty() {
            Reach::Unconstrained
        } else {
            Reach::HostsOnly {
                hosts: self.allow_hosts.clone(),
            }
        }
    }
}

impl Reach {
    /// What this mode does **not** enforce — the honest half of [`Self::report`].
    ///
    /// Not boilerplate: without it `HostsOnly` would read as a network sandbox, when the kernel
    /// still lets the child dial any address it can resolve.
    #[must_use]
    pub fn residue(&self) -> &'static str {
        match self {
            Reach::None => "no residue: the kernel denies `socket`/`socketpair`",
            Reach::Unconstrained => {
                "no host policy: every address the process can reach is reachable"
            }
            Reach::HostsOnly { .. } => {
                "the kernel plane does NOT filter hosts, so a child that opens its own socket \
                 reaches any address"
            }
        }
    }

    /// Whether a **client-plane** caller may dial `host` under this reach (#355).
    ///
    /// This is the only point at which a host allow-list would be enforced: seccomp matches
    /// syscalls and their scalar arguments, never hostnames, so a process that honours this
    /// predicate is narrowed and one that ignores it is not. **No caller consults it yet**
    /// (#355) — it is the predicate a future client must use, not a guarantee in force.
    /// `None` denies by construction, `Unconstrained` keeps today's behaviour, and `HostsOnly`
    /// allows an exact host or a dot-anchored subdomain — the same rule as the egress guard's
    /// [`egress::is_denylisted`].
    #[must_use]
    pub fn permits_host(&self, host: &str) -> bool {
        match self {
            Reach::None => false,
            Reach::Unconstrained => true,
            Reach::HostsOnly { hosts } => {
                let host = host.trim_matches('.').to_ascii_lowercase();
                hosts.iter().any(|allowed| {
                    let allowed = allowed.trim_matches('.').to_ascii_lowercase();
                    host == allowed || host.ends_with(&format!(".{allowed}"))
                })
            }
        }
    }

    /// One line for a tool result, naming what is enforced **and what is not**.
    #[must_use]
    pub fn report(&self) -> String {
        match self {
            Reach::None => "reach=none (kernel denies sockets)".into(),
            Reach::Unconstrained => {
                "reach=unconstrained (network on, no host policy — as before #355)".into()
            }
            Reach::HostsOnly { hosts } => format!(
                "reach=hosts-only (client-plane allow-list [{}]; no caller consults \
                 `permits_host` yet, so nothing is narrowed today; residue: {})",
                hosts.join(","),
                self.residue()
            ),
        }
    }
}

/// Whether a sandbox backend can enforce confinement on this host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "availability", rename_all = "snake_case")]
pub enum Availability {
    /// The backend can confine processes here.
    Available,
    /// The backend cannot confine processes here, with the reason.
    Unsupported {
        /// Why confinement is unavailable (e.g. a non-Linux host, a missing kernel feature).
        reason: String,
    },
}

impl Availability {
    /// Whether confinement is available.
    #[must_use]
    pub fn is_available(&self) -> bool {
        matches!(self, Availability::Available)
    }
}

/// One confinement mechanism's state on this host, at runtime (issue #48).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Mechanism {
    /// The mechanism engages here.
    Active {
        /// Optional runtime detail — e.g. the Landlock ABI level actually enforced.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    /// The mechanism does **not** engage here, with the exact reason.
    Inactive {
        /// Why it is inactive (e.g. a blocked syscall, a missing kernel feature).
        reason: String,
    },
}

impl Mechanism {
    /// An active mechanism that names how it engages (e.g. the Landlock ABI level).
    #[must_use]
    pub fn active(detail: Option<String>) -> Self {
        Mechanism::Active { detail }
    }

    /// Whether this mechanism engages.
    #[must_use]
    pub fn is_active(&self) -> bool {
        matches!(self, Mechanism::Active { .. })
    }

    /// The reason this mechanism is inactive, if it is.
    #[must_use]
    pub fn reason(&self) -> Option<&str> {
        match self {
            Mechanism::Inactive { reason } => Some(reason),
            Mechanism::Active { .. } => None,
        }
    }

    /// The runtime detail for an active mechanism (e.g. the achieved Landlock ABI), if any.
    #[must_use]
    pub fn detail(&self) -> Option<&str> {
        match self {
            Mechanism::Active { detail } => detail.as_deref(),
            Mechanism::Inactive { .. } => None,
        }
    }
}

/// Which confinement mechanisms are **actually active** on this host, at runtime.
///
/// The layers are independent: **namespaces** (mount/user), **Landlock** (filesystem), and
/// **seccomp** (network/spawn). A sandbox that silently runs with a layer missing is the
/// dangerous case, so [`Sandbox::mechanisms`] reports each one's real state rather than
/// assuming all three.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mechanisms {
    /// User/mount namespace confinement.
    pub namespaces: Mechanism,
    /// Landlock filesystem confinement.
    pub landlock: Mechanism,
    /// seccomp-BPF syscall confinement.
    pub seccomp: Mechanism,
}

impl Mechanisms {
    /// Every mechanism reported inactive with `reason` (the "confines nothing" report).
    #[must_use]
    pub fn none(reason: &str) -> Self {
        let inactive = || Mechanism::Inactive {
            reason: reason.to_string(),
        };
        Self {
            namespaces: inactive(),
            landlock: inactive(),
            seccomp: inactive(),
        }
    }

    /// Whether all three mechanisms engage.
    #[must_use]
    pub fn all_active(&self) -> bool {
        self.namespaces.is_active() && self.landlock.is_active() && self.seccomp.is_active()
    }

    /// The names of the mechanisms that engage.
    #[must_use]
    pub fn active(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.namespaces.is_active() {
            out.push("namespaces");
        }
        if self.landlock.is_active() {
            out.push("landlock");
        }
        if self.seccomp.is_active() {
            out.push("seccomp");
        }
        out
    }

    /// The names + reasons of the mechanisms that do **not** engage.
    #[must_use]
    pub fn missing(&self) -> Vec<(&'static str, &str)> {
        let mut out = Vec::new();
        for (name, m) in [
            ("namespaces", &self.namespaces),
            ("landlock", &self.landlock),
            ("seccomp", &self.seccomp),
        ] {
            if let Some(reason) = m.reason() {
                out.push((name, reason));
            }
        }
        out
    }
}

/// A failure applying confinement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxError {
    /// Human-readable failure message.
    pub message: String,
}

impl SandboxError {
    /// A sandbox error carrying the given message.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for SandboxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SandboxError {}

/// The contract every sandbox backend implements.
///
/// The trait is deliberately synchronous: confinement is applied to a
/// [`std::process::Command`] *before* the process is spawned (via `pre_exec` on Linux), so it
/// belongs on the builder, not in an async body. Implementations are held as
/// `Arc<dyn Sandbox>` and reached through `&self`, so they must be `Send + Sync`.
pub trait Sandbox: Send + Sync {
    /// The backend's stable name, e.g. `"linux-landlock"` or `"noop"`.
    fn name(&self) -> &str;

    /// Whether this backend can actually confine on the current host.
    fn availability(&self) -> Availability;

    /// Apply confinement to a process builder per the spec.
    ///
    /// Mutates `cmd` in place (e.g. installing a `pre_exec` hook) so the eventual child runs
    /// confined. A backend reporting [`Availability::Unsupported`] must return a
    /// [`SandboxError`] rather than let a caller believe the process was confined.
    fn apply(&self, cmd: &mut Command, spec: &SandboxSpec) -> Result<(), SandboxError>;

    /// Which confinement mechanisms are **actually active** on this host, at runtime.
    ///
    /// The default reports all three inactive (a backend that confines nothing). A backend
    /// must override this to state the truth: a missing layer is the dangerous case, so a
    /// caller must be able to see exactly which mechanisms engage rather than assume all three
    /// (issue #48).
    fn mechanisms(&self) -> Mechanisms {
        Mechanisms::none("backend does not report active mechanisms")
    }
}

/// A pass-through backend that applies no confinement.
///
/// It is the explicit fallback on hosts with no confinement backend (and the backend a
/// default build uses), while the native Linux backend sits behind `linux-sandbox`. It
/// reports [`Availability::Unsupported`] — it does not confine — even though its `apply`
/// succeeds, so a caller that *requires* confinement can refuse to run.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopSandbox;

/// The reason a backend that confines nothing reports on THIS host.
///
/// The generic sentence is right on Linux-without-the-feature, but on macOS it understates the
/// gap: the host HAS a confinement primitive (Seatbelt) and **Jack implements no backend for
/// it**, so a reader must be able to tell "unconfined because our code has no backend" from
/// "unconfined because the OS offers nothing" (#357 S3). Windows is in the same position
/// (#365): AppContainer, restricted tokens and job objects all exist, and Jack implements none
/// of them — the Linux backend is not target-gated onto it wholesale. This is the honest report
/// for that step; a backend is a separate change, and nothing in the product spawn path
/// consumes [`Sandbox`] today, so this text is the whole of Jack's macOS/Windows posture.
fn confines_nothing_reason() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "macOS: Jack has no Seatbelt backend, so every child process runs with NO OS sandbox \
         (the client-level egress denylist still applies)"
    }
    #[cfg(windows)]
    {
        "Windows: Jack has no AppContainer/job-object backend, so every child process runs with \
         NO OS sandbox (the client-level egress denylist still applies)"
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        "no confinement backend on this host"
    }
}

impl Sandbox for NoopSandbox {
    fn name(&self) -> &str {
        "noop"
    }

    fn availability(&self) -> Availability {
        Availability::Unsupported {
            reason: confines_nothing_reason().into(),
        }
    }

    fn apply(&self, _cmd: &mut Command, _spec: &SandboxSpec) -> Result<(), SandboxError> {
        Ok(())
    }
}

/// The native Linux confinement backend (issue #44; the M1 spike #21 is its origin), behind
/// `feature = "linux-sandbox"`. See the module docs for scope.
#[cfg(all(target_os = "linux", feature = "linux-sandbox"))]
mod linux;
#[cfg(all(target_os = "linux", feature = "linux-sandbox"))]
pub use linux::{namespaces_supported, LinuxSandbox};

/// The client-level **egress guard** (issue #95) — a denylist refusal applied below any tool.
/// Unlike the process sandbox above, this is not confinement; it decides whether an outbound
/// HTTP URL may be attempted and builds the observed refusal message.
pub mod egress;
pub use egress::{
    check, check_allowing, check_with_override, host_of, is_denylisted, refusal_long,
    refusal_preconnect, Egress, DENYLIST, OVERRIDE_ENV, PURPOSE_AXIOS_GET, PURPOSE_INFERENCE,
    TAG_API_PRECONNECT,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn noop_reports_unsupported_but_applies_cleanly() {
        let sb = NoopSandbox;
        assert_eq!(sb.name(), "noop");
        assert!(!sb.availability().is_available());
        let mut cmd = Command::new("true");
        assert!(sb.apply(&mut cmd, &SandboxSpec::default()).is_ok());
    }

    #[test]
    fn spec_defaults_to_no_network_and_no_roots() {
        let spec = SandboxSpec::default();
        assert!(!spec.allow_network);
        assert!(spec.allow_read.is_empty() && spec.allow_write.is_empty());
        assert!(spec.allow_hosts.is_empty());
    }

    /// #355 option B: the three cases one bool cannot express. Note that an **empty** list with
    /// network on is `Unconstrained` — today's behaviour, not deny-all — which is the decision that
    /// keeps every existing caller working.
    #[test]
    fn reach_names_the_three_cases_a_bool_cannot() {
        let none = SandboxSpec {
            allow_network: false,
            ..SandboxSpec::default()
        };
        assert_eq!(none.reach(), Reach::None);

        // Network on, empty list: NOT deny-all, and NOT filtered.
        let unconstrained = SandboxSpec {
            allow_network: true,
            allow_hosts: Vec::new(),
            ..SandboxSpec::default()
        };
        assert_eq!(unconstrained.reach(), Reach::Unconstrained);

        let hosts_only = SandboxSpec {
            allow_network: true,
            allow_hosts: vec!["api.example.com".into()],
            ..SandboxSpec::default()
        };
        assert_eq!(
            hosts_only.reach(),
            Reach::HostsOnly {
                hosts: vec!["api.example.com".into()]
            }
        );
    }

    /// The client plane is the ONLY place a host list could bite, so its predicate is the
    /// mechanism — and it must not over- or under-match, or the caller that eventually wires it
    /// inherits the bug.
    #[test]
    fn permits_host_is_exact_or_dot_anchored_subdomain() {
        let spec = SandboxSpec {
            allow_network: true,
            allow_hosts: vec!["Example.COM".into()],
            ..SandboxSpec::default()
        };
        let reach = spec.reach();
        // Case-insensitive, exact, and a real subdomain.
        assert!(reach.permits_host("example.com"));
        assert!(reach.permits_host("api.example.com"));
        assert!(reach.permits_host("API.Example.Com"));
        // A lookalike suffix is a DIFFERENT host: the dot anchor is what stops it.
        assert!(!reach.permits_host("notexample.com"));
        assert!(!reach.permits_host("example.com.evil.test"));
        assert!(!reach.permits_host("other.test"));

        // No sockets at all denies every host by construction.
        assert!(!Reach::None.permits_host("example.com"));
        // No policy = today's behaviour: everything the process can reach is reachable.
        assert!(Reach::Unconstrained.permits_host("anything.at.all"));
    }

    /// The output must carry the residue, or `HostsOnly` reads as a guarantee the kernel does not
    /// make. This asserts the words, because that is the delivery mechanism.
    #[test]
    fn every_reach_reports_what_it_does_not_enforce() {
        for reach in [
            Reach::None,
            Reach::Unconstrained,
            Reach::HostsOnly {
                hosts: vec!["api.example.com".into()],
            },
        ] {
            let report = reach.report();
            assert!(
                report.starts_with("reach="),
                "the report must lead with the mode: {report}"
            );
            assert!(
                !reach.residue().is_empty(),
                "every mode must state its residue: {report}"
            );
        }

        let hosts_only = Reach::HostsOnly {
            hosts: vec!["api.example.com".into()],
        };
        let report = hosts_only.report();
        assert!(
            report.contains("api.example.com"),
            "the report must name the granted hosts: {report}"
        );
        // The honest half: the kernel does not filter hosts.
        assert!(
            report.contains("kernel plane does NOT filter hosts"),
            "the report must state the raw-socket residue: {report}"
        );
    }

    #[test]
    fn availability_and_spec_roundtrip_as_data() {
        let unavailable = Availability::Unsupported {
            reason: "non-linux".into(),
        };
        let json = serde_json::to_value(&unavailable).unwrap();
        assert_eq!(json["availability"], "unsupported");
        assert_eq!(json["reason"], "non-linux");

        let spec = SandboxSpec {
            allow_read: vec![PathBuf::from("/workspace")],
            allow_write: vec![PathBuf::from("/workspace/target")],
            allow_network: false,
            allow_hosts: Vec::new(),
        };
        let back: SandboxSpec =
            serde_json::from_str(&serde_json::to_string(&spec).unwrap()).unwrap();
        assert_eq!(back, spec);
    }

    /// #357 S3: on macOS the report must say WHICH of the two gaps this is. The host has
    /// Seatbelt; Jack has no backend for it — and the egress denylist is the one thing that still
    /// applies. A generic "no confinement backend on this host" would let a reader believe the
    /// platform offers nothing, which is false.
    #[cfg(target_os = "macos")]
    #[test]
    fn darwin_report_names_seatbelt_and_the_surviving_egress_guard() {
        let sb = NoopSandbox;
        match sb.availability() {
            Availability::Unsupported { reason } => {
                assert!(
                    reason.contains("Seatbelt"),
                    "the macOS reason must name the missing backend: {reason}"
                );
                assert!(
                    reason.contains("egress"),
                    "the macOS reason must name the guard that still applies: {reason}"
                );
            }
            Availability::Available => panic!("macOS must never report OS confinement available"),
        }
        assert!(
            !sb.mechanisms().all_active(),
            "a backend that confines nothing must not report active mechanisms"
        );
    }

    /// #365: Windows is the macOS case again — the OS HAS confinement primitives (AppContainer,
    /// job objects) and Jack implements none of them, so the generic sentence would be a false
    /// statement about the platform.
    #[cfg(windows)]
    #[test]
    fn windows_report_names_the_missing_backend_and_the_egress_guard() {
        let Availability::Unsupported { reason } = NoopSandbox.availability() else {
            panic!("NoopSandbox must report Unsupported");
        };
        assert!(
            reason.starts_with("Windows:"),
            "the Windows reason must name the host it describes: {reason}"
        );
        assert!(
            reason.contains("AppContainer"),
            "the Windows reason must name the missing backend: {reason}"
        );
        assert!(
            reason.contains("egress"),
            "the Windows reason must name the guard that still applies: {reason}"
        );
    }

    /// The Linux arm keeps the generic sentence byte for byte (#357 S3 scoped the change to the
    /// hosts that have a primitive Jack does not use; #365 added Windows to that set).
    #[cfg(not(any(target_os = "macos", windows)))]
    #[test]
    fn report_outside_macos_stays_generic() {
        let Availability::Unsupported { reason } = NoopSandbox.availability() else {
            panic!("NoopSandbox must report Unsupported");
        };
        assert_eq!(reason, "no confinement backend on this host");
    }

    #[test]
    fn sandbox_trait_is_object_safe() {
        let sb: Arc<dyn Sandbox> = Arc::new(NoopSandbox);
        assert_eq!(sb.name(), "noop");
        assert!(!sb.availability().is_available());
    }
}
