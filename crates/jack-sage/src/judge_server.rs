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

use std::time::Duration;

use serde_json::Value;
use std::path::Path;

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

/// The directory, under the SAGE home, SAGE installs its managed Ollama runtime into.
const MANAGED_ENGINE_DIR: &str = "ollama";

/// The model store SAGE serves the managed runtime from (`OLLAMA_MODELS`).
const MANAGED_MODEL_DIR: &str = "ollama-models";

/// The managed runtime's engine binary name inside [`MANAGED_ENGINE_DIR`]`/bin`.
const MANAGED_ENGINE_BIN: &str = "ollama";

/// How deep the model-manifest scan walks. SAGE/Ollama lay a manifest out as
/// `manifests/<registry>/<namespace>/<name>/<tag>`; five levels covers that with headroom.
const MANIFEST_SCAN_DEPTH: usize = 8;

/// Whether SAGE's managed judge is **installed** under the SAGE home this device uses (#448).
///
/// [`gate_enabled`] is a switch, not evidence: it defaults ON everywhere, including a bundled
/// darwin node that ships no judge and a fresh device where SAGE has not installed Ollama yet.
/// The honest measurement is the node's own on-disk record — the managed engine binary and the
/// pinned judge model — both persisted under `<SAGE_HOME>` *before any node starts*. A live
/// listener on `127.0.0.1:11434` cannot be that signal: on a fresh start the embedder is chosen
/// before Jack's node starts SAGE's Ollama, so the probe always saw nothing and the embedder kept
/// the card even with the judge installed (the operator's 2026-11-03 laptop retest of
/// `c7ac5723`). Reading the home also keeps the answer per device: tests get their own scratch
/// home instead of whatever the CI host happens to listen on.
///
/// Both halves are required: an engine with no judge model can never serve the gate, and a model
/// with no engine cannot run.
#[must_use]
pub fn managed_judge_installed(home: &Path) -> bool {
    managed_engine_installed(home) && judge_model_installed(home)
}

/// The managed runtime's engine binary is present under `home`.
fn managed_engine_installed(home: &Path) -> bool {
    let bin = home.join(MANAGED_ENGINE_DIR).join("bin");
    bin.join(MANAGED_ENGINE_BIN).is_file()
        || bin.join(format!("{MANAGED_ENGINE_BIN}.exe")).is_file()
}

/// SAGE's pinned judge model ([`JUDGE_MODEL`]) is present in the managed model store.
fn judge_model_installed(home: &Path) -> bool {
    let Some((name, tag)) = JUDGE_MODEL.split_once(':') else {
        return false;
    };
    let manifests = home.join(MANAGED_MODEL_DIR).join("manifests");
    manifest_named(&manifests, &Path::new(name).join(tag), 0)
}

/// A bounded walk for a manifest file whose path ends with `suffix` (`<name>/<tag>`).
///
/// The registry/namespace prefix is SAGE's and may change between builds, so only the pinned
/// model's own tail is fixed.
fn manifest_named(dir: &Path, suffix: &Path, depth: usize) -> bool {
    if depth > MANIFEST_SCAN_DEPTH {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if manifest_named(&path, suffix, depth + 1) {
                return true;
            }
        } else if path.ends_with(suffix) {
            return true;
        }
    }
    false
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

/// Ask the managed judge to answer one token. This is the same OpenAI-compatible route SAGE's own
/// `hunch.LocalClient` asks, so a success means the model that will judge writes actually loaded
/// and produced a choice; a non-2xx, a body with no choice, or a transport error is UNAVAILABLE.
///
/// The call is bounded by `timeout`; a judge that cannot answer within the caller's budget is
/// reported unavailable (the safe direction — the gate holds rather than accepts).
#[must_use]
pub fn probe_judge(base_url: &str, model: &str, timeout: Duration) -> JudgeHealth {
    let base = base_url.trim().trim_end_matches('/');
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
                    JudgeHealth::Ready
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
        Err(err) => JudgeHealth::Unavailable(err),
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
                runtime: Some(format!("judge unavailable: {reason}")),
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    static NEXT_DIR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    /// A private SAGE home for one test — never the host's own home, never a shared path.
    fn scratch(tag: &str) -> std::path::PathBuf {
        let n = NEXT_DIR.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("jack-judge-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create scratch home");
        dir
    }

    fn write_file(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create a scratch dir");
        }
        std::fs::write(path, b"stub").expect("write a scratch file");
    }

    /// #448: the judge is measured from the SAGE home, not from a host-global listener. A home
    /// with the managed engine but no judge model cannot run the gate; a home with neither is the
    /// darwin/fresh-device shape the gate's default-on switch must not turn into a yield claim.
    #[test]
    fn the_managed_judge_is_installed_only_when_the_engine_and_its_model_are_under_the_home() {
        let home = scratch("judge-installed");
        assert!(
            !managed_judge_installed(&home),
            "an empty home has no managed judge"
        );

        write_file(&home.join(MANAGED_ENGINE_DIR).join("bin").join("ollama"));
        assert!(
            !managed_judge_installed(&home),
            "an engine with no judge model can never serve the gate"
        );

        let (name, tag) = JUDGE_MODEL
            .split_once(':')
            .expect("JUDGE_MODEL names a tag");
        let manifest = home
            .join(MANAGED_MODEL_DIR)
            .join("manifests")
            .join("test-registry")
            .join("library")
            .join(name)
            .join(tag);
        write_file(&manifest);
        assert!(
            managed_judge_installed(&home),
            "the engine and the pinned judge model are both installed"
        );

        let stale = manifest.with_file_name("v15");
        std::fs::rename(&manifest, &stale).expect("rename the manifest to an older tag");
        assert!(
            !managed_judge_installed(&home),
            "a different tag is a different model, not the pinned judge"
        );
        let _ = std::fs::remove_dir_all(&home);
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

    /// A JSON HTTP response with the body's own `Content-Length`.
    fn http_response(status: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        )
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
}
