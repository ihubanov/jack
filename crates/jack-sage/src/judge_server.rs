//! The **memory gate** (#436 S3), route (a): SAGE's OWN local judge, driven through SAGE's
//! **managed Ollama**.
//!
//! # Who owns the judge
//!
//! Nobody on Jack's side. SAGE builds the gate itself from
//! `SAGE_LOCAL_JUDGE_MODEL=sage-memory-judge:v16` at node boot (`cmd/sage-gui/local_judge.go`);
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
//!   `memory_gate.enabled`, see [`gate_report`]) rather than from a model probe or an assumption.
//!
//! The gate's decision behaviour is SAGE's own: accept, hold for review, or reject. There is no
//! intervening shim: a held memory is surfaced by the review/recall path; a rejected one is
//! rejected. The gate is **on by default** now that Jack's tasks live in a local store (so no
//! task reaches the judge) and lifecycle observations are filtered before write; an operator can
//! still disable it per device with `JACK_SAGE_MEMORY_GATE=off`.

use serde_json::Value;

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
pub const JUDGE_MODEL: &str = "sage-memory-judge:v16";

/// The env name SAGE reads to build the local judge. Setting it is what turns the gate on; SAGE's
/// managed Ollama is the backend, so no URL is configured.
pub const LOCAL_JUDGE_MODEL_ENV: &str = "SAGE_LOCAL_JUDGE_MODEL";

/// SAGE's reported state of its managed Ollama (`GET` on the status route).
pub const EMBEDDINGS_STATUS_PATH: &str = "/v1/dashboard/embeddings/status";

/// The route that streams the pinned managed-Ollama runtime download (`done: 0` terminates).
pub const OLLAMA_INSTALL_PATH: &str = "/v1/dashboard/embeddings/install-ollama";

/// The route that spawns or adopts `ollama serve` on 127.0.0.1:11434 and persists the managed
/// choice so node boot re-adopts it.
pub const OLLAMA_START_PATH: &str = "/v1/dashboard/embeddings/start-ollama";

/// The node's own health report; `memory_gate.enabled` is the witness [`gate_report`] reads.
pub const HEALTH_PATH: &str = "/v1/dashboard/health";

/// The loopback address SAGE's **managed Ollama** listens on. SAGE owns the runtime; Jack only
/// asks whether anything is there.
pub const OLLAMA_ADDR: &str = "127.0.0.1:11434";

/// How long [`managed_runtime_present_at`] waits for the accept. A loopback connect either lands
/// immediately or the endpoint is not there; the bound only keeps a wedged host from stalling
/// node start.
const PRESENCE_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(250);

/// Whether SAGE's managed judge runtime is **actually present** on this device (#448).
///
/// [`gate_enabled`] is a switch, not evidence: it defaults ON everywhere, including a bundled
/// darwin node that ships no judge and a fresh device where SAGE has not installed Ollama yet.
/// The judge lives in the one managed Ollama on loopback ([`OLLAMA_ADDR`]), so a listener there
/// is the only thing this process can measure before the node starts. Absence is the honest
/// answer for "no judge can run here", and the caller then leaves the shipped GPU order alone
/// instead of claiming a yield (#448: the darwin bundle has no judge, yet the embedder logged
/// "gpu: yielded to the managed memory judge" — job 155484).
#[must_use]
pub fn managed_runtime_present() -> bool {
    managed_runtime_present_at(OLLAMA_ADDR)
}

/// [`managed_runtime_present`] against an explicit address, so the probe is a test rather than an
/// assumption about the host.
#[must_use]
pub fn managed_runtime_present_at(addr: &str) -> bool {
    use std::net::{SocketAddr, TcpStream};
    addr.parse::<SocketAddr>()
        .ok()
        .is_some_and(|sock| TcpStream::connect_timeout(&sock, PRESENCE_PROBE_TIMEOUT).is_ok())
}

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
/// The three arms are deliberately distinct: `Off` is the node saying "no gate", while `Absent`
/// is a node whose report carries no `memory_gate` block at all (an older build). Treating those
/// as one would turn a build that cannot answer into a claim that the gate is off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateReport {
    /// `memory_gate.enabled` is `true`.
    On,
    /// `memory_gate.enabled` is `false`.
    Off,
    /// The body carries no readable `memory_gate.enabled` value.
    Absent,
}

/// Parse the node's `memory_gate` block. Pure, so the report's shape is a unit test rather than an
/// assumption about a live node.
#[must_use]
pub fn gate_report(body: &Value) -> GateReport {
    match body
        .get("memory_gate")
        .and_then(|gate| gate.get("enabled"))
        .and_then(Value::as_bool)
    {
        Some(true) => GateReport::On,
        Some(false) => GateReport::Off,
        None => GateReport::Absent,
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// #448: presence is a MEASUREMENT, not the switch. A bound listener on the Ollama address is
    /// "present"; a port with nothing behind it is "absent". The darwin bundle answered absent
    /// while the gate defaulted on, which is exactly the case the old code misread as a yield.
    #[test]
    fn the_managed_runtime_is_present_only_when_something_answers_on_the_ollama_port() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind a loopback port");
        let addr = listener.local_addr().expect("listener address").to_string();
        assert!(
            managed_runtime_present_at(&addr),
            "a bound listener at {addr} is a present runtime"
        );
        drop(listener);
        assert!(
            !managed_runtime_present_at(&addr),
            "after the listener closes, {addr} must read as absent"
        );
        assert!(
            !managed_runtime_present_at("not-an-address"),
            "an unparseable address is absent, never a panic"
        );
    }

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

    /// The model string is SAGE's own tag, not a label Jack can drift.
    #[test]
    fn the_local_judge_model_is_sages_pinned_tag() {
        assert_eq!(JUDGE_MODEL, "sage-memory-judge:v16");
        assert_eq!(LOCAL_JUDGE_MODEL_ENV, "SAGE_LOCAL_JUDGE_MODEL");
    }
}
